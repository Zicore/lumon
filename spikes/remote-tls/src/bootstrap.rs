//! Invite a new computer.
//!
//! The hub generates a 256-bit token and stores only its SHA-256 hash and expiry.
//! The invitation also contains the hub pin (variant B) or CA (variant A).
//! Send it to the runner over an already trusted channel such as SSH.
//! The runner verifies the hub during the TLS handshake before sending the token.
//! Redeeming the token and admitting the device form one single-use operation.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use ring::rand::SecureRandom;

/// Proposed invitation lifetime.
pub const VALIDITY: Duration = Duration::from_secs(10 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Token(pub [u8; 32]);

impl Token {
    pub fn random() -> Self {
        let mut bytes = [0u8; 32];
        ring::rand::SystemRandom::new()
            .fill(&mut bytes)
            .expect("random bytes");
        Self(bytes)
    }

    fn verifier(&self) -> [u8; 32] {
        let digest = ring::digest::digest(&ring::digest::SHA256, &self.0);
        let mut bytes = [0u8; 32];
        bytes.copy_from_slice(digest.as_ref());
        bytes
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    Unknown,
    Expired,
}

/// Pending invitations store only hashes and expiry times.
#[derive(Default)]
pub struct Invitations {
    open: Mutex<HashMap<[u8; 32], Instant>>,
}

impl Invitations {
    pub fn create(&self, now: Instant) -> Token {
        let token = Token::random();
        self.open
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(token.verifier(), now + VALIDITY);
        token
    }

    /// Consume the token on the first attempt, even if it has expired or admission fails.
    /// Run admission after removal and outside the lock so a failure cannot affect other
    /// invitations.
    pub fn redeem<T>(
        &self,
        token: &Token,
        now: Instant,
        admit: impl FnOnce() -> T,
    ) -> Result<T, Refused> {
        // Look up the hash to avoid exposing the token itself.
        let until = self
            .open
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&token.verifier());
        match until {
            None => Err(Refused::Unknown),
            Some(until) if now > until => Err(Refused::Expired),
            Some(_) => Ok(admit()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_works_once_and_only_in_time() {
        let invitations = Invitations::default();
        let now = Instant::now();
        let token = invitations.create(now);
        assert_eq!(invitations.redeem(&token, now, || 7), Ok(7));
        assert_eq!(invitations.redeem(&token, now, || 7), Err(Refused::Unknown));
        let late = invitations.create(now);
        assert_eq!(
            invitations.redeem(&late, now + VALIDITY + Duration::from_secs(1), || ()),
            Err(Refused::Expired)
        );
        // Even an expired token has now been consumed.
        assert_eq!(invitations.redeem(&late, now, || ()), Err(Refused::Unknown));
        assert_eq!(
            invitations.redeem(&Token::random(), now, || ()),
            Err(Refused::Unknown)
        );
    }
}
