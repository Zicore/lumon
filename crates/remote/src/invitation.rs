//! Invitations to pair a new computer.
//!
//! The hub generates a 256-bit token and stores only its SHA-256 digest and expiration time. The
//! invitation also includes the hub's port and pin. Transfer this secret to the runner over an
//! already trusted channel (SSH). The runner sends the token only after the handshake verifies
//! the hub's pin. Each token allows one attempt, even if it fails.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use ring::rand::SecureRandom;

use crate::identity::{Pin, hex, parse_hex32};

/// Invitation lifetime.
pub const VALIDITY: Duration = Duration::from_secs(10 * 60);
/// Maximum simultaneous pending invitations.
const MAX_OPEN: usize = 8;
/// Text format identifier.
const PREFIX: &str = "mon-invite-1";

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Token(pub [u8; 32]);

impl std::fmt::Debug for Token {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Keep secrets out of logs.
        formatter.write_str("Token(…)")
    }
}

impl Token {
    pub fn random() -> Result<Self, String> {
        let mut bytes = [0u8; 32];
        ring::rand::SystemRandom::new()
            .fill(&mut bytes)
            .map_err(|_| "no random numbers".to_string())?;
        Ok(Self(bytes))
    }

    fn verifier(&self) -> [u8; 32] {
        let digest = ring::digest::digest(&ring::digest::SHA256, &self.0);
        let mut bytes = [0u8; 32];
        bytes.copy_from_slice(digest.as_ref());
        bytes
    }
}

/// The owner transfers `mon-invite-1:<port>:<pin>:<token>` to the runner. The pairing script
/// supplies the hub address reachable from the runner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invitation {
    pub port: u16,
    pub hub: Pin,
    pub token: Token,
}

impl Invitation {
    pub fn to_text(&self) -> String {
        format!(
            "{PREFIX}:{}:{}:{}",
            self.port,
            self.hub.to_hex(),
            hex(&self.token.0)
        )
    }

    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.trim().split(':');
        if parts.next()? != PREFIX {
            return None;
        }
        let port = parts.next()?.parse().ok()?;
        let hub = Pin::parse_hex(parts.next()?)?;
        let token = Token(parse_hex32(parts.next()?)?);
        parts.next().is_none().then_some(Self { port, hub, token })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    Unknown,
    Expired,
}

/// The hub stores only the digest and expiration time for each pending invitation. It never keeps
/// the token.
#[derive(Default)]
pub struct Invitations {
    open: Mutex<HashMap<[u8; 32], Instant>>,
}

impl Invitations {
    pub fn create(&self, now: Instant) -> Result<Token, String> {
        let token = Token::random()?;
        let mut open = self
            .open
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        open.retain(|_, until| *until >= now);
        if open.len() >= MAX_OPEN {
            return Err(format!("{MAX_OPEN} invitations are already open"));
        }
        open.insert(token.verifier(), now + VALIDITY);
        Ok(token)
    }

    /// Consumes the token even if it expired or admission later fails. Admission runs after
    /// removal, outside the lock.
    pub fn redeem<T>(
        &self,
        token: &Token,
        now: Instant,
        admit: impl FnOnce() -> T,
    ) -> Result<T, Refused> {
        // Look up the digest to avoid revealing the token itself.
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

    /// Discards all pending invitations, for example when the owner cancels pairing.
    pub fn clear(&self) {
        self.open
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_works_once_and_only_in_time() {
        let invitations = Invitations::default();
        let now = Instant::now();
        let token = invitations.create(now).unwrap();
        assert_eq!(invitations.redeem(&token, now, || 7), Ok(7));
        assert_eq!(invitations.redeem(&token, now, || 7), Err(Refused::Unknown));
        let late = invitations.create(now).unwrap();
        assert_eq!(
            invitations.redeem(&late, now + VALIDITY + Duration::from_secs(1), || ()),
            Err(Refused::Expired)
        );
        assert_eq!(invitations.redeem(&late, now, || ()), Err(Refused::Unknown));
        for _ in 0..MAX_OPEN {
            invitations.create(now).unwrap();
        }
        assert!(invitations.create(now).is_err(), "begrenzte Zahl");
        invitations.clear();
        assert!(invitations.create(now).is_ok());
        assert_eq!(format!("{token:?}"), "Token(…)");
    }

    #[test]
    fn the_invitation_text_round_trips_and_rejects_garbage() {
        let invitation = Invitation {
            port: 47811,
            hub: Pin([7; 32]),
            token: Token([9; 32]),
        };
        let text = invitation.to_text();
        assert!(text.starts_with("mon-invite-1:47811:"));
        assert_eq!(Invitation::parse(&format!(" {text}\n")), Some(invitation));
        assert_eq!(Invitation::parse("mon-invite-1:47811:00"), None);
        assert_eq!(Invitation::parse(&text.replace("mon-invite-1", "x")), None);
        assert_eq!(Invitation::parse(&format!("{text}:extra")), None);
    }
}
