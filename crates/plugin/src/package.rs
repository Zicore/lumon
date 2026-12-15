//! Provenance of bundled extensions (ADR 0005 §1).
//!
//! `cargo xtask build` hashes each bundled extension's manifest and executable and embeds the
//! SHA-256 digests in the app (`MON_TRUSTED_PLUGINS`). Only exact matches for this release can
//! run. Added or modified packages stay disabled even if they claim a known ID. Independent
//! updates would still require signatures.

use std::collections::HashMap;
use std::io::{self, Read};
use std::path::Path;

use sha2::{Digest as _, Sha256};

use crate::manifest::{FILE, Manifest};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Digest(pub [u8; 32]);

impl Digest {
    pub fn of(bytes: &[u8]) -> Self {
        Self(Sha256::digest(bytes).into())
    }

    pub fn of_reader(mut reader: impl Read) -> io::Result<Self> {
        let mut hasher = Sha256::new();
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            let read = reader.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
        }
        Ok(Self(hasher.finalize().into()))
    }

    pub fn to_hex(&self) -> String {
        self.0.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    pub fn parse_hex(text: &str) -> Option<Self> {
        if text.len() != 64 || !text.is_ascii() {
            return None;
        }
        let mut bytes = [0u8; 32];
        for (index, byte) in bytes.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).ok()?;
        }
        Some(Self(bytes))
    }
}

/// SHA-256 digests of the package manifest and executable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Package {
    pub manifest: Digest,
    pub entry: Digest,
}

impl Package {
    /// Computes the digests of a package in its directory.
    pub fn measure(dir: &Path, manifest: &Manifest) -> io::Result<Self> {
        Ok(Self {
            manifest: Digest::of(&std::fs::read(dir.join(FILE))?),
            entry: Digest::of_reader(std::fs::File::open(dir.join(&manifest.entry))?)?,
        })
    }
}

/// Release list of `id:manifest:executable` entries separated by `;`, with SHA-256 digests in
/// hex. Skip unreadable entries. A duplicate ID invalidates both entries.
pub fn parse_trusted(text: &str) -> HashMap<String, Package> {
    let mut trusted = HashMap::new();
    let mut doubled = Vec::new();
    for item in text
        .split(';')
        .map(str::trim)
        .filter(|item| !item.is_empty())
    {
        let mut parts = item.split(':');
        let (Some(id), Some(manifest), Some(entry), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let (Some(manifest), Some(entry)) = (Digest::parse_hex(manifest), Digest::parse_hex(entry))
        else {
            continue;
        };
        if trusted
            .insert(id.to_string(), Package { manifest, entry })
            .is_some()
        {
            doubled.push(id.to_string());
        }
    }
    for id in doubled {
        trusted.remove(&id);
    }
    trusted
}

/// Inverse of [`parse_trusted`]. `xtask` writes the same format.
pub fn format_trusted(entries: &[(&str, Package)]) -> String {
    entries
        .iter()
        .map(|(id, package)| {
            format!(
                "{id}:{}:{}",
                package.manifest.to_hex(),
                package.entry.to_hex()
            )
        })
        .collect::<Vec<_>>()
        .join(";")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_release_list_round_trips_and_refuses_doubles_and_garbage() {
        let one = Package {
            manifest: Digest::of(b"manifest"),
            entry: Digest::of(b"program"),
        };
        let two = Package {
            manifest: Digest::of(b"other"),
            entry: Digest::of(b"program"),
        };
        let text = format_trusted(&[("demo", one), ("remote", two)]);
        let trusted = parse_trusted(&text);
        assert_eq!(trusted.len(), 2);
        assert_eq!(trusted["demo"], one);
        assert_eq!(
            Digest::parse_hex(&one.entry.to_hex()),
            Some(one.entry),
            "Hex hin und zurück"
        );
        let doubled = format!("{text};{}", format_trusted(&[("demo", two)]));
        assert!(!parse_trusted(&doubled).contains_key("demo"));
        assert!(parse_trusted(&doubled).contains_key("remote"));
        assert!(parse_trusted("demo:xyz:abc;;:").is_empty());
        assert!(parse_trusted("").is_empty());
        // Use a known digest to keep hashing consistent between xtask and the app.
        assert_eq!(
            Digest::of(b"abc").to_hex(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(Digest::of_reader(&b"abc"[..]).unwrap(), Digest::of(b"abc"));
    }
}
