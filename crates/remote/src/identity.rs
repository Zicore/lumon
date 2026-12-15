//! Keys, certificates and pins.
//!
//! Each endpoint has its own ECDSA P-256 key and creates a fresh self-signed certificate from it
//! at startup. Authentication uses a SHA-256 pin of the public key. Certificate names and
//! validity dates are ignored.

use std::path::Path;

use rcgen::{CertificateParams, KeyPair};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

use crate::keystore;

/// SHA-256 digest of the public key (SubjectPublicKeyInfo).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Pin(pub [u8; 32]);

impl Pin {
    pub fn of_spki(spki: &[u8]) -> Self {
        let digest = ring::digest::digest(&ring::digest::SHA256, spki);
        let mut bytes = [0u8; 32];
        bytes.copy_from_slice(digest.as_ref());
        Self(bytes)
    }

    /// Pin for the key in a certificate, or `None` for an unreadable certificate.
    pub fn of_cert(cert: &CertificateDer<'_>) -> Option<Self> {
        let parsed = webpki::EndEntityCert::try_from(cert).ok()?;
        Some(Self::of_spki(parsed.subject_public_key_info().as_ref()))
    }

    pub fn to_hex(&self) -> String {
        hex(&self.0)
    }

    pub fn parse_hex(text: &str) -> Option<Self> {
        Some(Self(parse_hex32(text)?))
    }

    /// Short fingerprint in groups of four for visual comparison on both screens. Authentication
    /// still requires the full pin.
    pub fn short(&self) -> String {
        let hex = self.to_hex();
        hex.as_bytes()[..16]
            .chunks(4)
            .map(|chunk| String::from_utf8_lossy(chunk).into_owned())
            .collect::<Vec<_>>()
            .join("-")
    }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Decodes 64 hexadecimal digits into 32 bytes.
pub fn parse_hex32(text: &str) -> Option<[u8; 32]> {
    let text = text.trim();
    if text.len() != 64 || !text.is_ascii() {
        return None;
    }
    let mut bytes = [0u8; 32];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(bytes)
}

/// A key with a self-signed certificate.
pub struct Identity {
    key: KeyPair,
    pub cert: CertificateDer<'static>,
}

impl Identity {
    /// Generates a new key.
    pub fn generate() -> Result<Self, String> {
        Self::from_key(KeyPair::generate().map_err(|error| error.to_string())?)
    }

    fn from_key(key: KeyPair) -> Result<Self, String> {
        let params =
            CertificateParams::new(vec!["mon".to_string()]).map_err(|error| error.to_string())?;
        let cert = params
            .self_signed(&key)
            .map_err(|error| error.to_string())?;
        Ok(Self {
            cert: cert.der().clone(),
            key,
        })
    }

    /// Loads the key from `file` or creates one. Storage is bound to the Windows user or
    /// restricted to the file owner on other platforms.
    pub fn load_or_create(file: &Path) -> Result<Self, String> {
        match keystore::load(file) {
            Ok(Some(der)) => KeyPair::try_from(der.as_slice())
                .map_err(|error| format!("{}: {error}", file.display()))
                .and_then(Self::from_key),
            Ok(None) => {
                let identity = Self::generate()?;
                keystore::store(file, &identity.key.serialize_der())
                    .map_err(|error| format!("{}: {error}", file.display()))?;
                Ok(identity)
            }
            Err(error) => Err(format!("{}: {error}", file.display())),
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
    fn the_pin_belongs_to_the_key_and_survives_a_new_certificate() {
        let dir = std::env::temp_dir().join(format!("mon-identity-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("device.key");
        let first = Identity::load_or_create(&file).unwrap();
        assert_eq!(Pin::of_cert(&first.cert), Some(first.pin()));
        let again = Identity::load_or_create(&file).unwrap();
        assert_eq!(again.pin(), first.pin(), "gleicher Schlüssel nach Neustart");
        assert_ne!(Identity::generate().unwrap().pin(), first.pin());
        let pin = first.pin();
        assert_eq!(Pin::parse_hex(&pin.to_hex()), Some(pin));
        assert_eq!(pin.short().len(), 19);
        assert_eq!(Pin::parse_hex("zz"), None);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
