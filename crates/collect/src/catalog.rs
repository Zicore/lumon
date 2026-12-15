//! Process metadata retained after exit.

use std::collections::HashMap;

use mon_model::{ProcKey, ProcMeta, ProcSample};

/// Identify known agents by executable name and command line.
const AGENT_NAMES: &[&str] = &[
    "claude",
    "codex",
    "cursor-agent",
    "aider",
    "gemini",
    "copilot",
    "opencode",
    "amp",
];

/// Windows system processes and service hosts.
const SYSTEM_ROOTS: &[&str] = &[
    "system",
    "registry",
    "smss.exe",
    "csrss.exe",
    "wininit.exe",
    "winlogon.exe",
    "services.exe",
    "lsass.exe",
    "svchost.exe",
    "leerlauf",
    "memory compression",
    "secure system",
    "fontdrvhost.exe",
    "dwm.exe",
];

/// Linux system processes by short name (`comm`, up to 15 characters). Application services such as
/// databases, containers and web servers appear as separate programs.
const LINUX_SYSTEM: &[&str] = &[
    "init",
    "kthreadd",
    "(sd-pam)",
    "dbus-daemon",
    "dbus-broker",
    "dbus-broker-lau",
    "polkitd",
    "udevd",
    "agetty",
    "login",
    "cron",
    "crond",
    "atd",
    "rsyslogd",
    "chronyd",
    "chronyd-starter",
    "sshd",
    "sshd-session",
    "snapd",
    "multipathd",
    "irqbalance",
    "thermald",
    "networkd-dispat",
    "unattended-upgr",
    "packagekitd",
    "modemmanager",
    "networkmanager",
    "wpa_supplicant",
    "avahi-daemon",
    "accounts-daemon",
    "udisksd",
    "upowerd",
    "fwupd",
    "rtkit-daemon",
    "cupsd",
    "auditd",
    "acpid",
    "iscsid",
    "rpcbind",
    "nscd",
    "sssd",
];

/// Linux shells whose children can start separate program trees.
const LINUX_SHELLS: &[&str] = &[
    "bash",
    "sh",
    "dash",
    "zsh",
    "fish",
    "ksh",
    "tmux: server",
    "screen",
];

/// Processes whose children are independent user programs.
const SHELLS: &[&str] = &[
    "explorer.exe",
    "userinit.exe",
    "sihost.exe",
    "runtimebroker.exe",
];

/// Returns the agent name if this process is a known agent.
pub fn agent_name(name: &str, command: Option<&str>) -> Option<&'static str> {
    let stem = name
        .to_ascii_lowercase()
        .trim_end_matches(".exe")
        .to_string();
    if let Some(agent) = AGENT_NAMES.iter().find(|agent| stem == **agent) {
        return Some(agent);
    }
    // Many agents run as `node .../claude-code/cli.js`.
    if matches!(
        stem.as_str(),
        "node" | "python" | "python3" | "bun" | "deno"
    ) {
        let command = command?.to_ascii_lowercase();
        let script = command.split_whitespace().nth(1).unwrap_or_default();
        return AGENT_NAMES
            .iter()
            .find(|agent| {
                script.contains(&format!("/{agent}"))
                    || script.contains(&format!("\\{agent}"))
                    || script.starts_with(*agent)
            })
            .copied();
    }
    None
}

pub fn is_system_process(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    SYSTEM_ROOTS.contains(&name.as_str())
}

pub fn is_shell(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    SHELLS.contains(&name.as_str())
}

/// Linux kernel threads (children of `kthreadd`), init and system services.
fn is_linux_system(meta: &ProcMeta) -> bool {
    let name = meta.name.to_ascii_lowercase();
    meta.key.pid <= 2
        || meta.parent_pid == 2
        || name.starts_with("systemd")
        || LINUX_SYSTEM.contains(&name.as_str())
}

fn is_linux_shell(name: &str) -> bool {
    LINUX_SHELLS.contains(&name.to_ascii_lowercase().as_str())
}

/// The source OS determines how the catalog assigns processes to the system or to programs. Each OS
/// has its own rules.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Platform {
    /// Count session 0 services and known system processes as part of Windows.
    #[default]
    Windows,
    /// Count kernel threads, init and system services regardless of session.
    Linux,
    /// The source omitted its OS. Use only rules that work without session information.
    Unknown,
}

impl Platform {
    /// Platform name used on the wire and in the plugin API.
    pub fn name(self) -> &'static str {
        match self {
            Self::Windows => "windows",
            Self::Linux => "linux",
            Self::Unknown => "",
        }
    }

    pub fn from_name(name: &str) -> Self {
        match name {
            "windows" => Self::Windows,
            "linux" => Self::Linux,
            _ => Self::Unknown,
        }
    }
}

/// Display name without the executable extension.
pub fn display_name(name: &str) -> &str {
    name.strip_suffix(".exe")
        .or_else(|| name.strip_suffix(".EXE"))
        .unwrap_or(name)
}

#[derive(Default)]
pub struct Catalog {
    metas: HashMap<ProcKey, ProcMeta>,
    by_pid: HashMap<u32, ProcKey>,
    platform: Platform,
}

impl Catalog {
    pub fn for_platform(platform: Platform) -> Self {
        Self {
            platform,
            ..Self::default()
        }
    }

    pub fn platform(&self) -> Platform {
        self.platform
    }

    pub fn set_platform(&mut self, platform: Platform) {
        self.platform = platform;
    }

    /// Does the source OS classify this process as a system process?
    pub fn is_system(&self, meta: &ProcMeta) -> bool {
        match self.platform {
            Platform::Windows => is_system_process(&meta.name) || meta.session == 0,
            Platform::Linux | Platform::Unknown => is_linux_system(meta),
        }
    }

    /// Do this shell's children count as separate programs? On Linux, follow the chain of shells
    /// back to the launcher. A program or agent owns the entire subtree. A system launcher (e.g.
    /// at login) or an unknown launcher leaves the shell's children independent.
    pub fn is_shell(&self, meta: &ProcMeta) -> bool {
        match self.platform {
            Platform::Windows => is_shell(&meta.name),
            Platform::Linux | Platform::Unknown => {
                is_linux_shell(&meta.name) && !self.shell_in_program(meta)
            }
        }
    }

    /// Does the first non-shell ancestor on Linux belong to an application?
    fn shell_in_program(&self, meta: &ProcMeta) -> bool {
        let mut current = meta;
        for _ in 0..64 {
            let Some(parent) = current.parent.and_then(|parent| self.get(&parent)) else {
                return false;
            };
            if is_linux_system(parent) {
                return false;
            }
            if !is_linux_shell(&parent.name) {
                return true;
            }
            current = parent;
        }
        false
    }

    /// Does this process's own usage count toward the system total? Linux includes shells as in the
    /// tree. Windows tracks Explorer separately so its usage remains visible.
    pub fn is_system_owner(&self, meta: &ProcMeta) -> bool {
        self.is_system(meta) || (self.platform != Platform::Windows && self.is_shell(meta))
    }

    /// Do children count as separate programs? This applies to shells and to system processes that
    /// start services and login sessions.
    pub fn starts_programs(&self, meta: &ProcMeta) -> bool {
        match self.platform {
            Platform::Windows => is_shell(&meta.name) || is_system_process(&meta.name),
            Platform::Linux | Platform::Unknown => self.is_shell(meta) || is_linux_system(meta),
        }
    }

    pub fn get(&self, key: &ProcKey) -> Option<&ProcMeta> {
        self.metas.get(key)
    }

    pub fn set_directory(&mut self, key: &ProcKey, directory: String) {
        if let Some(meta) = self.metas.get_mut(key) {
            meta.directory = Some(directory);
        }
    }

    pub fn insert(&mut self, meta: ProcMeta) {
        self.by_pid.insert(meta.key.pid, meta.key);
        self.metas.insert(meta.key, meta);
    }

    pub fn iter(&self) -> impl Iterator<Item = &ProcMeta> {
        self.metas.values()
    }

    pub fn contains(&self, key: &ProcKey) -> bool {
        self.metas.contains_key(key)
    }

    pub fn len(&self) -> usize {
        self.metas.len()
    }

    pub fn is_empty(&self) -> bool {
        self.metas.is_empty()
    }

    /// Live process with this PID, if it predates the child.
    pub fn parent_of(&self, parent_pid: u32, child_start: u64) -> Option<ProcKey> {
        let key = self.by_pid.get(&parent_pid)?;
        (key.start_time <= child_start).then_some(*key)
    }

    /// Registers new processes and calls `read_command` only on first sight.
    pub fn observe(
        &mut self,
        samples: &[ProcSample],
        mut read_command: impl FnMut(u32) -> Option<String>,
    ) -> Vec<ProcKey> {
        let mut added = Vec::new();
        // Register all PIDs first so this pass can also resolve parents.
        for sample in samples {
            self.by_pid.insert(sample.key.pid, sample.key);
        }
        for sample in samples {
            if let Some(known) = self.metas.get_mut(&sample.key) {
                // A kernel event may lack a name if the start arrived before the details.
                if known.name.is_empty() {
                    known.name.clone_from(&sample.name);
                    known.session = sample.session;
                }
                continue;
            }
            let parent = self
                .parent_of(sample.parent_pid, sample.key.start_time)
                .filter(|parent| *parent != sample.key);
            let command = read_command(sample.key.pid).map(|line| crate::redact::redact(&line));
            self.metas.insert(
                sample.key,
                ProcMeta {
                    key: sample.key,
                    parent,
                    parent_pid: sample.parent_pid,
                    name: sample.name.clone(),
                    session: sample.session,
                    command,
                    directory: None,
                },
            );
            added.push(sample.key);
        }
        added
    }

    /// Fills in the process name once available.
    pub fn set_name_if_missing(&mut self, key: &ProcKey, name: &str) {
        if let Some(meta) = self.metas.get_mut(key)
            && meta.name.is_empty()
        {
            meta.name = name.to_string();
        }
    }

    /// Removes exited processes no longer needed for history.
    pub fn retain(&mut self, mut keep: impl FnMut(&ProcKey) -> bool) {
        self.metas.retain(|key, _| keep(key));
        self.by_pid.retain(|_, key| keep(key));
    }
}

#[cfg(test)]
mod tests {
    use super::{Catalog, agent_name, display_name};
    use mon_model::{ProcKey, ProcSample};

    fn sample(pid: u32, parent: u32, start: u64, name: &str) -> ProcSample {
        ProcSample {
            key: ProcKey {
                pid,
                start_time: start,
            },
            parent_pid: parent,
            name: name.to_string(),
            session: 1,
            threads: 1,
            ready_threads: 0,
            cycles: 0,
            cpu_time_100ns: 0,
            private_bytes: 0,
            working_set: 0,
            working_set_private: 0,
            read_bytes: 0,
            write_bytes: 0,
            hard_faults: 0,
            handles: 0,
        }
    }

    #[test]
    fn recognizes_agents_by_name_and_script() {
        assert_eq!(agent_name("claude.exe", None), Some("claude"));
        assert_eq!(agent_name("Codex.EXE", None), Some("codex"));
        assert_eq!(
            agent_name(
                "node.exe",
                Some(r#"node C:\Tools\npm\node_modules\@anthropic-ai\claude-code\cli.js"#)
            ),
            Some("claude")
        );
        assert_eq!(
            agent_name("node.exe", Some(r"node C:\tools\claude\cli.js")),
            Some("claude")
        );
        assert_eq!(agent_name("node.exe", Some("node server.js")), None);
        assert_eq!(agent_name("firefox.exe", None), None);
        assert_eq!(agent_name("node.exe", None), None);
    }

    #[test]
    fn links_parents_within_the_same_batch() {
        let mut catalog = Catalog::default();
        catalog.observe(
            &[
                sample(20, 10, 200, "child.exe"),
                sample(10, 1, 100, "parent.exe"),
            ],
            |_| None,
        );
        let child = catalog
            .get(&ProcKey {
                pid: 20,
                start_time: 200,
            })
            .expect("Kind");
        assert_eq!(child.parent.map(|parent| parent.pid), Some(10));
    }

    #[test]
    fn does_not_link_a_younger_process_with_a_reused_pid() {
        let mut catalog = Catalog::default();
        // PID 10 was reused after the child started, ruling it out as the parent.
        catalog.observe(
            &[
                sample(20, 10, 200, "child.exe"),
                sample(10, 1, 900, "fremd.exe"),
            ],
            |_| None,
        );
        let child = catalog
            .get(&ProcKey {
                pid: 20,
                start_time: 200,
            })
            .expect("Kind");
        assert_eq!(child.parent, None);
        assert_eq!(child.parent_pid, 10);
    }

    #[test]
    fn redacts_commands_and_reads_each_process_once() {
        let mut catalog = Catalog::default();
        let mut reads = 0;
        let batch = [sample(10, 1, 100, "tool.exe")];
        for _ in 0..3 {
            catalog.observe(&batch, |_| {
                reads += 1;
                Some("tool --token=geheim".to_string())
            });
        }
        assert_eq!(reads, 1);
        let meta = catalog
            .get(&ProcKey {
                pid: 10,
                start_time: 100,
            })
            .expect("Meta");
        assert_eq!(meta.command.as_deref(), Some("tool --token=[entfernt]"));
    }

    #[test]
    fn fills_names_that_kernel_events_could_not_provide() {
        let mut catalog = Catalog::default();
        let key = ProcKey {
            pid: 10,
            start_time: 100,
        };
        catalog.insert(mon_model::ProcMeta {
            key,
            parent: None,
            parent_pid: 1,
            name: String::new(),
            session: 1,
            command: None,
            directory: None,
        });
        catalog.observe(&[sample(10, 1, 100, "tool.exe")], |_| None);
        assert_eq!(catalog.get(&key).expect("Meta").name, "tool.exe");
        catalog.set_name_if_missing(&key, "anders.exe");
        assert_eq!(catalog.get(&key).expect("Meta").name, "tool.exe");
    }

    #[test]
    fn display_name_strips_extension() {
        assert_eq!(display_name("node.exe"), "node");
        assert_eq!(display_name("System"), "System");
    }
}
