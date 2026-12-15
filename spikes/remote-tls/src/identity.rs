//! Keys, certificates and pins.

use rcgen::{CertificateParams, KeyPair};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

/// SHA-256 hash of SubjectPublicKeyInfo. Reissuing the certificate leaves the pin
/// unchanged as long as the public key stays the same.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Pin(pub [u8; 32]);

impl Pin {
    pub fn of_spki(spki: &[u8]) -> Self {
        let digest = ring::digest::digest(&ring::digest::SHA256, spki);
        let mut bytes = [0u8; 32];
        bytes.copy_from_slice(digest.as_ref());
        Self(bytes)
    }

    /// Extract the public key pin, or return None for an unreadable certificate.
    pub fn of_cert(cert: &CertificateDer<'_>) -> Option<Self> {
        let parsed = webpki::EndEntityCert::try_from(cert).ok()?;
        Some(Self::of_spki(parsed.subject_public_key_info().as_ref()))
    }

    /// Hex encoding for display and invitations.
    pub fn to_hex(&self) -> String {
        self.0.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    /// Short form for visual comparison only. Verification requires the full pin.
    pub fn short(&self) -> String {
        self.to_hex()[..16].to_string()
    }
}

/// A key pair with a self-signed certificate.
pub struct Identity {
    pub key: KeyPair,
    pub cert: CertificateDer<'static>,
}

impl Identity {
    /// Generate an ECDSA P-256 key pair and a self-signed certificate for the given names.
    pub fn self_signed(names: &[&str]) -> Self {
        let key = KeyPair::generate().expect("key generation");
        let params = CertificateParams::new(
            names
                .iter()
                .map(|name| name.to_string())
                .collect::<Vec<_>>(),
        )
        .expect("certificate names");
        let cert = params.self_signed(&key).expect("self-signed certificate");
        Self {
            cert: cert.der().clone(),
            key,
        }
    }

    pub fn pin(&self) -> Pin {
        Pin::of_spki(&self.key.public_key_der())
    }

    pub fn private_key(&self) -> PrivateKeyDer<'static> {
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.key.serialize_der()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pin_of_a_certificate_is_the_pin_of_its_key() {
        let identity = Identity::self_signed(&["localhost"]);
        assert_eq!(Pin::of_cert(&identity.cert), Some(identity.pin()));
        let other = Identity::self_signed(&["localhost"]);
        assert_ne!(identity.pin(), other.pin());
        assert_eq!(identity.pin().to_hex().len(), 64);
    }
}
