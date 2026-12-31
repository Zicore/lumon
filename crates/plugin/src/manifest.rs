//! An extension's directory contains `manifest.txt` with one `key=value` pair per line.
//!
//! ```text
//! id=demo
//! name=Demo computer
//! version=0.1.0
//! contract=2
//! platform=windows-x86_64
//! entry=mon-plugin-demo.exe
//! capabilities=source.telemetry
//! ```
//!
//! The entry point must be a plain filename in the same directory. Unknown capabilities and
//! platform mismatches keep the extension disabled and produce an explanation.

use std::path::{Path, PathBuf};

use crate::protocol::CONTRACT_MAJOR;

pub const FILE: &str = "manifest.txt";

/// Capabilities an extension can request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Capability {
    /// Provides telemetry from computers.
    SourceTelemetry,
    /// Answers history queries.
    SourceHistory,
    /// Accepts incoming network connections.
    NetworkListen,
    /// Reads the local session files of coding agents and reports what they work on.
    AgentSessions,
}

impl Capability {
    fn parse(text: &str) -> Option<Self> {
        match text {
            "source.telemetry" => Some(Self::SourceTelemetry),
            "source.history" => Some(Self::SourceHistory),
            "network.listen" => Some(Self::NetworkListen),
            "agents.sessions" => Some(Self::AgentSessions),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::SourceTelemetry => "source.telemetry",
            Self::SourceHistory => "source.history",
            Self::NetworkListen => "network.listen",
            Self::AgentSessions => "agents.sessions",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    pub id: String,
    pub name: String,
    pub version: String,
    pub contract: u16,
    pub platform: String,
    pub entry: String,
    pub capabilities: Vec<Capability>,
}

/// Platform identifier for this build in manifest format.
pub fn this_platform() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

impl Manifest {
    pub fn parse(text: &str) -> Result<Self, String> {
        let value = |name: &str| -> Result<&str, String> {
            text.lines()
                .find_map(|line| line.strip_prefix(name)?.strip_prefix('='))
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or(format!("{name} missing"))
        };
        let id = value("id")?;
        if id.len() > 32
            || !id
                .chars()
                .all(|char| char.is_ascii_lowercase() || char.is_ascii_digit() || char == '-')
        {
            return Err(format!(
                "id {id}: only a-z, 0-9 and -, at most 32 characters"
            ));
        }
        let entry = value("entry")?;
        // Require a plain filename in the extension directory. Reject path separators from both
        // systems even when one is a legal filename character here.
        if Path::new(entry).file_name().and_then(|name| name.to_str()) != Some(entry)
            || entry.starts_with('.')
            || entry.contains(['/', '\\', ':'])
        {
            return Err(format!("entry {entry}: only a file name"));
        }
        let contract = value("contract")?
            .parse()
            .map_err(|_| "contract: not a number".to_string())?;
        let mut capabilities = Vec::new();
        for name in value("capabilities")?.split(',').map(str::trim) {
            let capability = Capability::parse(name).ok_or(format!("unknown capability {name}"))?;
            if !capabilities.contains(&capability) {
                capabilities.push(capability);
            }
        }
        Ok(Self {
            id: id.to_string(),
            name: value("name").unwrap_or(id).to_string(),
            version: value("version")?.to_string(),
            contract,
            platform: value("platform")?.to_string(),
            entry: entry.to_string(),
            capabilities,
        })
    }

    /// Why the extension cannot run on this system, if applicable.
    pub fn incompatibility(&self) -> Option<String> {
        if self.platform != this_platform() {
            return Some(format!(
                "built for {}, this computer is {}",
                self.platform,
                this_platform()
            ));
        }
        if self.contract != CONTRACT_MAJOR {
            return Some(format!(
                "contract version {}, this app supports {CONTRACT_MAJOR}",
                self.contract
            ));
        }
        None
    }
}

/// A discovered extension's directory and either its manifest or the error that prevented reading
/// it.
#[derive(Clone, Debug)]
pub struct Found {
    pub dir: PathBuf,
    pub manifest: Result<Manifest, String>,
}

impl Found {
    pub fn entry(&self) -> Option<PathBuf> {
        Some(self.dir.join(&self.manifest.as_ref().ok()?.entry))
    }
}

/// Finds extensions in subdirectories of `root` that contain a manifest. Installing an extension
/// leaves it disabled until explicitly enabled.
pub fn discover(root: &Path) -> Vec<Found> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut found: Vec<Found> = entries
        .flatten()
        .filter(|entry| entry.path().join(FILE).is_file())
        .map(|entry| {
            let dir = entry.path();
            let manifest = std::fs::read_to_string(dir.join(FILE))
                .map_err(|error| error.to_string())
                .and_then(|text| Manifest::parse(&text));
            Found { dir, manifest }
        })
        .collect();
    found.sort_by(|left, right| left.dir.cmp(&right.dir));
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(entry: &str, capabilities: &str) -> String {
        format!(
            "id=demo\nname=Demo computer\nversion=0.1.0\ncontract={CONTRACT_MAJOR}\nplatform={}\nentry={entry}\ncapabilities={capabilities}\n",
            this_platform()
        )
    }

    #[test]
    fn a_valid_manifest_is_read() {
        let manifest =
            Manifest::parse(&text("demo.exe", "source.telemetry, source.history")).unwrap();
        assert_eq!(manifest.id, "demo");
        assert_eq!(manifest.name, "Demo computer");
        assert_eq!(
            manifest.capabilities,
            vec![Capability::SourceTelemetry, Capability::SourceHistory]
        );
        assert_eq!(manifest.incompatibility(), None);
    }

    #[test]
    fn paths_unknown_capabilities_and_foreign_platforms_are_refused() {
        for entry in [
            "../evil.exe",
            "sub/demo.exe",
            r"C:\Windows\cmd.exe",
            ".hidden",
        ] {
            assert!(
                Manifest::parse(&text(entry, "source.telemetry")).is_err(),
                "{entry}"
            );
        }
        assert!(Manifest::parse(&text("demo.exe", "shell.run")).is_err());
        assert!(
            Manifest::parse(&text("demo.exe", "source.telemetry").replace("id=demo", "id=Demo!"))
                .is_err()
        );
        let mut foreign = Manifest::parse(&text("demo.exe", "source.telemetry")).unwrap();
        foreign.platform = "linux-aarch64".to_string();
        assert!(foreign.incompatibility().is_some());
        foreign.platform = this_platform();
        foreign.contract = CONTRACT_MAJOR + 1;
        assert!(
            foreign
                .incompatibility()
                .unwrap()
                .contains("contract version")
        );
    }

    /// The bundled manifests copied by the build must match this contract.
    #[test]
    fn shipped_manifests_match_this_contract() {
        let plugins = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins");
        let mut checked = 0;
        for dir in std::fs::read_dir(&plugins).unwrap() {
            for file in std::fs::read_dir(dir.unwrap().path()).unwrap() {
                let path = file.unwrap().path();
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                if !(name.starts_with("manifest") && name.ends_with(".txt")) {
                    continue;
                }
                let manifest = Manifest::parse(&std::fs::read_to_string(&path).unwrap())
                    .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
                assert_eq!(manifest.contract, CONTRACT_MAJOR, "{}", path.display());
                checked += 1;
            }
        }
        assert!(checked >= 6, "{checked} manifests");
    }

    #[test]
    fn discovery_lists_directories_with_a_manifest() {
        let root = std::env::temp_dir().join(format!("mon-plugins-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("demo")).unwrap();
        std::fs::create_dir_all(root.join("broken")).unwrap();
        std::fs::create_dir_all(root.join("empty")).unwrap();
        std::fs::write(
            root.join("demo").join(FILE),
            text("demo.exe", "source.telemetry"),
        )
        .unwrap();
        std::fs::write(root.join("broken").join(FILE), "id=broken\n").unwrap();
        let found = discover(&root);
        assert_eq!(found.len(), 2);
        assert!(found[0].manifest.is_err(), "broken, mit Grund");
        assert_eq!(found[1].entry(), Some(root.join("demo").join("demo.exe")));
        std::fs::remove_dir_all(root).unwrap();
    }
}
