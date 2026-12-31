//! Process metadata retained after exit.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use mon_model::{AgentSession, Inherited, ProcKey, ProcMeta, ProcSample};

use crate::origins::{Origin, Origins};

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
pub(crate) fn is_linux_system(meta: &ProcMeta) -> bool {
    let name = meta.name.to_ascii_lowercase();
    meta.key.pid <= 2
        || meta.parent_pid == 2
        || name.starts_with("systemd")
        || LINUX_SYSTEM.contains(&name.as_str())
}

pub(crate) fn is_linux_shell(name: &str) -> bool {
    LINUX_SHELLS.contains(&name.to_ascii_lowercase().as_str())
}

/// The source OS determines how the catalog assigns processes to the system or to programs. Each OS
/// has its own rules.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Platform {
    /// Count known system processes and session 0 services as part of Windows, except for what an
    /// agent started there.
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
    /// Derived from `metas` on first use after a change.
    origins: OnceLock<Origins>,
}

/// One step up the start chain of a process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Starter {
    pub key: ProcKey,
    /// The agent whose session the process below belongs to, not its parent. The programs in
    /// between are unknown.
    pub by_session: bool,
}

/// Properties read once when a process first appears.
#[derive(Clone, Debug, Default)]
pub struct Details {
    pub command: Option<String>,
    pub inherited: Inherited,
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
        if self.platform != platform {
            self.platform = platform;
            self.origins.take();
        }
    }

    fn origins(&self) -> &Origins {
        self.origins
            .get_or_init(|| Origins::compute(&self.metas, self.platform))
    }

    pub(crate) fn origin(&self, key: &ProcKey) -> Option<&Origin> {
        self.origins().get(key)
    }

    /// The process that started this one. If the parent is unknown, this is the agent whose
    /// session the process belongs to. Either may have exited.
    pub fn starter(&self, key: &ProcKey) -> Option<ProcKey> {
        self.origin(key)?.starter
    }

    /// Everything that led to this process, nearest first. Every view shows this same chain.
    pub fn start_chain(&self, key: &ProcKey) -> impl Iterator<Item = Starter> {
        let mut current = *key;
        std::iter::from_fn(move || {
            let starter = self.starter(&current)?;
            let parent = self.get(&current)?.parent;
            current = starter;
            Some(Starter {
                key: starter,
                by_session: parent != Some(starter),
            })
        })
    }

    /// Agent session this process belongs to. For an agent, the session it runs.
    pub fn agent_session(&self, key: &ProcKey) -> Option<&AgentSession> {
        self.origins().session_of(key, &self.metas)
    }

    /// Earliest known process of a session whose agent process is unknown.
    pub(crate) fn first_of_session(&self, session: &AgentSession) -> Option<ProcKey> {
        self.origins().first_of(session)
    }

    /// Processes that prove which agent session `key` belongs to. Keep and record their metadata
    /// and ancestors along with it.
    pub fn evidence(&self, key: &ProcKey) -> Vec<ProcKey> {
        self.origins().evidence(key).collect()
    }

    /// Adds everything that started the given processes.
    pub fn with_starters(&self, mut keys: HashSet<ProcKey>) -> HashSet<ProcKey> {
        let mut pending: Vec<ProcKey> = keys.iter().copied().collect();
        while let Some(key) = pending.pop() {
            if let Some(starter) = self.starter(&key)
                && keys.insert(starter)
            {
                pending.push(starter);
            }
        }
        keys
    }

    /// Adds all processes needed to tell where the given ones came from.
    pub fn with_evidence(&self, mut keys: HashSet<ProcKey>) -> HashSet<ProcKey> {
        let mut pending: Vec<ProcKey> = keys.iter().copied().collect();
        while let Some(key) = pending.pop() {
            let parent = self.get(&key).and_then(|meta| meta.parent);
            for needed in parent
                .into_iter()
                .chain(self.starter(&key))
                .chain(self.origins().evidence(&key))
            {
                if keys.insert(needed) {
                    pending.push(needed);
                }
            }
        }
        keys
    }

    /// Does the source OS classify this process as a system process? An agent and everything it
    /// started belong to the agent, even in the session of the Windows services.
    pub fn is_system(&self, meta: &ProcMeta) -> bool {
        match self.platform {
            Platform::Windows => {
                is_system_process(&meta.name)
                    || (meta.session == 0
                        && self.origin(&meta.key).is_none_or(|origin| {
                            origin.agent.is_none() && origin.session.is_none()
                        }))
            }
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
                is_linux_shell(&meta.name)
                    && self.origin(&meta.key).is_none_or(|origin| origin.launches)
            }
        }
    }

    /// Does this process's own usage count toward the system total? Linux includes shells as in the
    /// tree. Windows tracks Explorer separately so its usage remains visible.
    pub fn is_system_owner(&self, meta: &ProcMeta) -> bool {
        self.is_system(meta) || (self.platform != Platform::Windows && self.is_shell(meta))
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
        self.origins.take();
    }

    /// Adds what another catalog knows and fills gaps in known processes. An earlier capture may
    /// have seen a parent that ended before this one began, and names can arrive late.
    pub fn merge(&mut self, meta: &ProcMeta) {
        let Some(known) = self.metas.get_mut(&meta.key) else {
            self.by_pid.entry(meta.key.pid).or_insert(meta.key);
            self.metas.insert(meta.key, meta.clone());
            self.origins.take();
            return;
        };
        let mut changed = false;
        if known.parent.is_none() && meta.parent.is_some() {
            known.parent = meta.parent;
            changed = true;
        }
        if known.name.is_empty() && !meta.name.is_empty() {
            known.name.clone_from(&meta.name);
            known.session = meta.session;
            changed = true;
        }
        if known.command.is_none() && meta.command.is_some() {
            known.command.clone_from(&meta.command);
            changed = true;
        }
        if known.directory.is_none() {
            known.directory.clone_from(&meta.directory);
        }
        if changed {
            self.origins.take();
        }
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

    /// Registers new processes and calls `read` only on first sight.
    pub fn observe(
        &mut self,
        samples: &[ProcSample],
        mut read: impl FnMut(ProcKey) -> Details,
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
                    self.origins.take();
                }
                continue;
            }
            let parent = self
                .parent_of(sample.parent_pid, sample.key.start_time)
                .filter(|parent| *parent != sample.key);
            let details = read(sample.key);
            self.metas.insert(
                sample.key,
                ProcMeta {
                    key: sample.key,
                    parent,
                    parent_pid: sample.parent_pid,
                    name: sample.name.clone(),
                    session: sample.session,
                    command: details.command.map(|line| crate::redact::redact(&line)),
                    directory: None,
                    inherited: details.inherited,
                },
            );
            added.push(sample.key);
        }
        if !added.is_empty() {
            self.origins.take();
        }
        added
    }

    /// Links a process to a parent found after both were registered.
    pub fn set_parent(&mut self, key: &ProcKey, parent: ProcKey) {
        if let Some(meta) = self.metas.get_mut(key)
            && meta.parent.is_none()
            && parent != *key
        {
            meta.parent = Some(parent);
            self.origins.take();
        }
    }

    /// Fills in the process name once available.
    pub fn set_name_if_missing(&mut self, key: &ProcKey, name: &str) {
        if let Some(meta) = self.metas.get_mut(key)
            && meta.name.is_empty()
        {
            meta.name = name.to_string();
            self.origins.take();
        }
    }

    /// Removes exited processes no longer needed for history.
    pub fn retain(&mut self, mut keep: impl FnMut(&ProcKey) -> bool) {
        let before = self.metas.len();
        self.metas.retain(|key, _| keep(key));
        self.by_pid.retain(|_, key| keep(key));
        if self.metas.len() != before {
            self.origins.take();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Catalog, Details, agent_name, display_name};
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
            |_| Details::default(),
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
            |_| Details::default(),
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
                Details {
                    command: Some("tool --token=geheim".to_string()),
                    ..Details::default()
                }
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
            inherited: Default::default(),
        });
        catalog.observe(&[sample(10, 1, 100, "tool.exe")], |_| Details::default());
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
