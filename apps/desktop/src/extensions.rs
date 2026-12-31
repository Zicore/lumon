//! Discover and manage extensions and track their machines as data sources.
//!
//! Users enable extensions individually and the app remembers each choice. Only exact packages
//! shipped with this release may run (`MON_TRUSTED_PLUGINS`, set by `cargo xtask build`). Reject
//! all directories claiming the same ID. Each reported machine has its own source and snapshot,
//! applied like a local capture. A reboot or new baseline replaces the entire snapshot.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::Instant;

use mon_collect::catalog::{Catalog, Platform};
use mon_model::{BootId, Capabilities, SourceId, SourceInfo};
use mon_plugin::host::{Event, Plugin, State};
use mon_plugin::manifest::{self, Capability, Manifest};
use mon_plugin::package::{self, Package};
use mon_plugin::protocol::{
    AgentReport, AgentWatch, HistoryAnswer, RemoteRequest, RemoteState, SourceDescription,
};

/// Maximum wait for the final part of a history response.
const HISTORY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
/// Maximum decoded response size the app accepts.
const HISTORY_BYTES: usize = 64 * 1024 * 1024;

/// Remote history query and the parts received so far.
#[derive(Debug)]
pub struct HistoryRequest {
    pub source: SourceId,
    pub id: u64,
    pub overview: bool,
    pub from_ms: u64,
    pub answers: Vec<HistoryAnswer>,
    /// Final part received, deadline reached or size limit exceeded.
    pub done: bool,
    /// Notes from the runner or app, such as missing or truncated recordings.
    pub notes: Vec<String>,
    bytes: usize,
    started: Instant,
}
use mon_runtime::Shared;

/// Per-frame limit on extension message processing to keep the UI responsive.
pub const WORK_PER_FRAME: std::time::Duration = std::time::Duration::from_millis(8);

/// Machine reported by an extension.
pub struct Feed {
    pub id: SourceId,
    boot: u64,
    platform: Platform,
    pub shared: Arc<RwLock<Shared>>,
    catalog: Catalog,
    ticks: u64,
    /// Reason the machine currently supplies no data.
    pub offline: Option<String>,
}

pub struct Entry {
    pub dir: PathBuf,
    /// Manifest or the reason it could not be read.
    pub manifest: Result<Manifest, String>,
    /// Only for packages shipped with this release.
    pub plugin: Option<Plugin>,
    /// Reason a readable package cannot start.
    pub refused: Option<String>,
    pub feeds: HashMap<u32, Feed>,
    /// Latest reported connection state, only for `network.listen`.
    pub remote: Option<RemoteState>,
    /// What the local agents are working on, only for `agents.sessions`. The texts stay in memory
    /// here. They never reach recordings, reports or other computers.
    pub agents: Option<AgentReport>,
    /// Agents the running extension was told to follow.
    watched: Option<AgentWatch>,
}

impl Entry {
    pub fn enabled(&self) -> bool {
        self.plugin.as_ref().is_some_and(Plugin::enabled)
    }

    fn can(&self, capability: Capability) -> bool {
        self.manifest
            .as_ref()
            .is_ok_and(|manifest| manifest.capabilities.contains(&capability))
    }
}

/// Updates the app takes from a poll.
#[derive(Debug, PartialEq)]
pub enum Change {
    /// New machine or updated description, for example after a reboot.
    Source(SourceInfo),
    /// Discard the previous snapshot, for example after a new baseline.
    Reset(SourceId),
}

/// Release packages fingerprinted by `cargo xtask build`. Direct Cargo builds lack this list and
/// cannot start extensions.
pub fn release_packages() -> HashMap<String, Package> {
    package::parse_trusted(option_env!("MON_TRUSTED_PLUGINS").unwrap_or_default())
}

/// Check whether the package may start and explain any rejection.
fn admit(
    dir: &std::path::Path,
    manifest: &Manifest,
    release: &HashMap<String, Package>,
    doubled: &HashSet<String>,
) -> Result<Package, String> {
    if doubled.contains(&manifest.id) {
        return Err("its id is used by more than one folder; none of them starts".to_string());
    }
    let Some(expected) = release.get(&manifest.id) else {
        return Err("not part of this release; not started".to_string());
    };
    match Package::measure(dir, manifest) {
        Ok(found) if found == *expected => Ok(*expected),
        Ok(_) => Err("differs from this release; not started".to_string()),
        Err(error) => Err(error.to_string()),
    }
}

#[derive(Default)]
pub struct Extensions {
    pub entries: Vec<Entry>,
    /// Settings path. Without one, changes last only for this run.
    choice_file: Option<PathBuf>,
    /// Extension and device awaiting revocation confirmation.
    pub confirm_revoke: Option<(usize, u32)>,
    /// Current or completed history query. A new query replaces it.
    history: Option<HistoryRequest>,
    next_history: u64,
}

/// Stable source ID for an extension's machine across app launches.
pub fn source_id(extension: &str, index: u32) -> SourceId {
    // FNV-1a with the high bit reserved to distinguish extensions from local and demo sources.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in extension.bytes().chain(index.to_le_bytes()) {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    SourceId(hash | (1 << 63))
}

/// Derive capabilities from reported names. Missing capabilities indicate unmeasured values.
fn capabilities(names: &[String]) -> Capabilities {
    let has = |name: &str| names.iter().any(|known| known == name);
    Capabilities {
        response_time: has("response_time"),
        gpu: has("gpu"),
        sensors: has("sensors"),
        net_per_process: has("net_per_process"),
        private_working_set: has("private_working_set"),
        storage_scan: has("storage_scan"),
        // Never read local recording files for a remote machine.
        recordings: false,
    }
}

fn source_info(id: SourceId, source: &SourceDescription) -> SourceInfo {
    SourceInfo {
        id,
        name: source.name.clone(),
        os: source.os.clone(),
        boot: BootId(source.boot),
        capabilities: capabilities(&source.capabilities),
        cpu_name: source.cpu_name.clone(),
        gpu_names: source.gpu_names.clone(),
    }
}

impl Extensions {
    /// Discover extensions in `plugins` beside the app. Enable previously selected packages that
    /// match this release.
    pub fn discover(
        root: PathBuf,
        choice_file: PathBuf,
        release: &HashMap<String, Package>,
        now: Instant,
    ) -> Self {
        let chosen: HashSet<String> = std::fs::read_to_string(&choice_file)
            .unwrap_or_default()
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_string)
            .collect();
        let found = manifest::discover(&root);
        let mut seen = HashSet::new();
        let doubled: HashSet<String> = found
            .iter()
            .filter_map(|found| found.manifest.as_ref().ok())
            .filter(|manifest| !seen.insert(manifest.id.clone()))
            .map(|manifest| manifest.id.clone())
            .collect();
        let mut extensions = Self {
            entries: found
                .into_iter()
                .map(|found| {
                    let admitted = found
                        .manifest
                        .as_ref()
                        .ok()
                        .map(|manifest| admit(&found.dir, manifest, release, &doubled));
                    let (plugin, refused) = match (admitted, &found.manifest) {
                        (Some(Ok(package)), Ok(manifest)) => {
                            let mut plugin =
                                Plugin::new(manifest.clone(), found.dir.clone(), package);
                            if let Some(data) = choice_file.parent() {
                                plugin.set_data_dir(&data.join("extensions").join(&manifest.id));
                            }
                            (Some(plugin), None)
                        }
                        (Some(Err(reason)), _) => (None, Some(reason)),
                        _ => (None, None),
                    };
                    Entry {
                        plugin,
                        refused,
                        dir: found.dir,
                        manifest: found.manifest,
                        feeds: HashMap::new(),
                        remote: None,
                        agents: None,
                        watched: None,
                    }
                })
                .collect(),
            choice_file: Some(choice_file),
            confirm_revoke: None,
            history: None,
            next_history: 0,
        };
        for entry in &mut extensions.entries {
            let wanted = entry
                .manifest
                .as_ref()
                .is_ok_and(|manifest| chosen.contains(&manifest.id));
            if let (true, Some(plugin)) = (wanted, &mut entry.plugin) {
                plugin.enable(now);
            }
        }
        extensions
    }

    pub fn set_enabled(&mut self, index: usize, enabled: bool, now: Instant) {
        let Some(entry) = self.entries.get_mut(index) else {
            return;
        };
        let Some(plugin) = &mut entry.plugin else {
            return;
        };
        entry.remote = None;
        entry.agents = None;
        if enabled {
            plugin.enable(now);
        } else {
            let id = plugin.manifest.id.clone();
            for event in plugin.disable() {
                handle(&id, &mut entry.feeds, event);
            }
        }
        self.save();
    }

    fn save(&self) {
        let Some(file) = &self.choice_file else {
            return;
        };
        // Keep selections for enabled and blocked extensions so a future compatible package can use
        // them.
        let previous = std::fs::read_to_string(file).unwrap_or_default();
        let mut chosen: Vec<&str> = self
            .entries
            .iter()
            .filter(|entry| entry.enabled())
            .filter_map(|entry| Some(entry.manifest.as_ref().ok()?.id.as_str()))
            .collect();
        for id in previous.lines().map(str::trim) {
            let managed = self.entries.iter().any(|entry| {
                entry.plugin.is_some()
                    && entry
                        .manifest
                        .as_ref()
                        .is_ok_and(|manifest| manifest.id == id)
            });
            if !id.is_empty() && !managed && !chosen.contains(&id) {
                chosen.push(id);
            }
        }
        let _ = std::fs::write(file, chosen.join("\n"));
    }

    /// Poll extensions without blocking. Spend about [`WORK_PER_FRAME`] per frame, allowing
    /// each extension at least one message. Leave the rest in the host's bounded queue.
    pub fn poll(&mut self, now: Instant) -> Vec<Change> {
        let started = Instant::now();
        let mut changes = Vec::new();
        for entry in &mut self.entries {
            let Some(plugin) = &mut entry.plugin else {
                continue;
            };
            let id = plugin.manifest.id.clone();
            let mut first = true;
            loop {
                let events = plugin.poll_some(now, if first { 1 } else { 4 });
                let took = !events.is_empty();
                for event in events {
                    match event {
                        Event::Remote(state) => entry.remote = Some(state),
                        Event::Agents(report) => entry.agents = Some(report),
                        Event::History(answer) => {
                            let source = source_id(&id, answer.source);
                            receive_history(&mut self.history, source, answer);
                        }
                        Event::Offline { source, ref reason } => {
                            // An open query to this machine can no longer receive a response.
                            if let Some(request) = &mut self.history
                                && !request.done
                                && request.source == source_id(&id, source)
                            {
                                request.done = true;
                                request.notes.push("offline".to_string());
                                request.notes.push(reason.clone());
                            }
                            changes.extend(handle(&id, &mut entry.feeds, event));
                        }
                        event => changes.extend(handle(&id, &mut entry.feeds, event)),
                    }
                }
                first = false;
                if !took || started.elapsed() >= WORK_PER_FRAME {
                    break;
                }
            }
            if plugin.state() != &State::Running {
                // After a restart the extension knows nothing, and its last report grows stale.
                entry.watched = None;
                entry.agents = None;
            }
        }
        changes
    }

    /// Enabled extension that follows agent sessions.
    pub fn agents(&self) -> Option<&Entry> {
        self.entries
            .iter()
            .find(|entry| entry.enabled() && entry.can(Capability::AgentSessions))
    }

    /// Whether a running extension follows agent sessions.
    pub fn follows_agents(&self) -> bool {
        self.agents()
            .and_then(|entry| entry.plugin.as_ref())
            .is_some_and(|plugin| plugin.state() == &State::Running)
    }

    /// Tells the extension which agents run, if that changed.
    pub fn watch_agents(&mut self, watch: AgentWatch) {
        let Some(entry) = self
            .entries
            .iter_mut()
            .find(|entry| entry.enabled() && entry.can(Capability::AgentSessions))
        else {
            return;
        };
        if entry.watched.as_ref() != Some(&watch)
            && let Some(plugin) = &mut entry.plugin
            && plugin.watch_agents(watch.clone()).is_ok()
        {
            entry.watched = Some(watch);
        }
    }

    pub fn feeds(&self) -> impl Iterator<Item = &Feed> {
        self.entries.iter().flat_map(|entry| entry.feeds.values())
    }

    /// Return the reason if the machine currently supplies no data.
    pub fn offline(&self, id: SourceId) -> Option<&str> {
        self.feeds()
            .find(|feed| feed.id == id)
            .and_then(|feed| feed.offline.as_deref())
    }

    /// Simulate extension events for app tests without starting a process.
    #[cfg(test)]
    pub fn inject(&mut self, extension: &str, events: Vec<Event>) -> Vec<Change> {
        if !self
            .entries
            .iter()
            .any(|entry| entry.dir.as_os_str() == extension)
        {
            self.entries.push(Entry {
                dir: PathBuf::from(extension),
                manifest: Err("test".to_string()),
                plugin: None,
                refused: None,
                feeds: HashMap::new(),
                remote: None,
                agents: None,
                watched: None,
            });
        }
        let entry = self
            .entries
            .iter_mut()
            .find(|entry| entry.dir.as_os_str() == extension)
            .unwrap();
        events
            .into_iter()
            .flat_map(|event| handle(extension, &mut entry.feeds, event))
            .collect()
    }

    /// Send a request to an extension that accepts connections.
    pub fn request(&mut self, index: usize, request: RemoteRequest) -> Result<(), String> {
        self.entries
            .get_mut(index)
            .and_then(|entry| entry.plugin.as_mut())
            .ok_or("no such extension")?
            .request(request)
    }

    /// Find the extension and device behind a source that accepts connections.
    fn device_of(&self, source: SourceId) -> Option<(usize, u32)> {
        self.entries.iter().enumerate().find_map(|(index, entry)| {
            if !entry.can(Capability::NetworkListen) {
                return None;
            }
            entry
                .feeds
                .iter()
                .find(|(_, feed)| feed.id == source)
                .map(|(device, _)| (index, *device))
        })
    }

    /// Can this source supply history directly from its machine?
    pub fn can_query_history(&self, source: SourceId) -> bool {
        self.device_of(source).is_some_and(|(index, _)| {
            self.entries[index]
                .plugin
                .as_ref()
                .is_some_and(|plugin| plugin.state() == &mon_plugin::host::State::Running)
        })
    }

    /// Query a remote machine's recording, replacing any active query.
    pub fn request_history(
        &mut self,
        source: SourceId,
        from_ms: u64,
        to_ms: u64,
        overview: bool,
        now: Instant,
    ) -> Result<(), String> {
        let (index, device) = self.device_of(source).ok_or("no remote computer")?;
        self.next_history += 1;
        let id = self.next_history;
        self.entries[index]
            .plugin
            .as_mut()
            .ok_or("extension not running")?
            .request(RemoteRequest::History {
                device,
                id,
                from_ms,
                to_ms,
                overview,
            })?;
        self.history = Some(HistoryRequest {
            source,
            id,
            overview,
            from_ms,
            answers: Vec::new(),
            done: false,
            notes: Vec::new(),
            bytes: 0,
            started: now,
        });
        Ok(())
    }

    /// Whether a query is active for this source.
    pub fn history_pending(&self, source: SourceId) -> bool {
        self.history
            .as_ref()
            .is_some_and(|request| request.source == source && !request.done)
    }

    /// Take a completed response for this source. Leave other sources' responses until a new query
    /// replaces them.
    pub fn take_history(&mut self, source: SourceId, now: Instant) -> Option<HistoryRequest> {
        if let Some(request) = &mut self.history
            && !request.done
            && now.saturating_duration_since(request.started) > HISTORY_TIMEOUT
        {
            request.done = true;
            request
                .notes
                .push("no answer from the computer".to_string());
        }
        if self
            .history
            .as_ref()
            .is_some_and(|request| request.done && request.source == source)
        {
            return self.history.take();
        }
        None
    }

    pub fn any_running(&self) -> bool {
        self.entries.iter().any(Entry::enabled)
    }

    /// Are any messages waiting between reading and polling?
    pub fn backlog(&self) -> bool {
        self.entries
            .iter()
            .filter_map(|entry| entry.plugin.as_ref())
            .any(Plugin::backlog)
    }
}

#[cfg(test)]
impl HistoryRequest {
    /// Completed response as returned by `take_history`.
    pub fn answered(
        source: SourceId,
        overview: bool,
        from_ms: u64,
        answers: Vec<HistoryAnswer>,
        notes: Vec<String>,
    ) -> Self {
        Self {
            source,
            id: 1,
            overview,
            from_ms,
            answers,
            done: true,
            notes,
            bytes: 0,
            started: Instant::now(),
        }
    }
}

/// Accept a history part only if its query ID and machine match the active query. Discard late or
/// unrelated parts.
fn receive_history(history: &mut Option<HistoryRequest>, source: SourceId, answer: HistoryAnswer) {
    let Some(request) = history else {
        return;
    };
    if request.done || request.id != answer.id || request.source != source {
        return;
    }
    if !answer.note.is_empty() {
        request.notes.push(answer.note.clone());
    }
    let last = answer.last;
    let bytes =
        mon_plugin::protocol::footprint(&mon_plugin::protocol::FromPlugin::History(answer.clone()));
    if request.bytes + bytes > HISTORY_BYTES {
        request.done = true;
        request.notes.push("answer too large".to_string());
        return;
    }
    request.bytes += bytes;
    request.answers.push(answer);
    request.done = last;
}

/// Apply an extension event to its machines.
fn handle(extension: &str, feeds: &mut HashMap<u32, Feed>, event: Event) -> Vec<Change> {
    match event {
        Event::Source(source) => {
            let id = source_id(extension, source.index);
            let platform = Platform::from_name(&source.platform);
            let fresh = || Feed {
                id,
                boot: source.boot,
                platform,
                shared: Arc::default(),
                catalog: Catalog::for_platform(platform),
                ticks: 0,
                offline: None,
            };
            let feed = feeds.entry(source.index).or_insert_with(fresh);
            if feed.boot != source.boot || feed.platform != platform {
                // A reboot invalidates previous processes, names and history.
                *feed = fresh();
            }
            feed.offline = None;
            vec![Change::Source(source_info(id, &source))]
        }
        Event::Update {
            source,
            baseline,
            update,
        } => {
            let Some(feed) = feeds.get_mut(&source) else {
                return Vec::new();
            };
            let mut changes = Vec::new();
            if baseline {
                // A baseline replaces all data, including metadata for matching keys.
                feed.shared = Arc::default();
                feed.catalog = Catalog::for_platform(feed.platform);
                feed.ticks = 0;
                changes.push(Change::Reset(feed.id));
            }
            feed.offline = None;
            feed.ticks += 1;
            mon_runtime::apply_source(
                &feed.shared,
                &mut feed.catalog,
                update,
                baseline,
                feed.ticks,
            );
            changes
        }
        Event::Offline { source, reason } => {
            if let Some(feed) = feeds.get_mut(&source) {
                feed.offline = Some(reason);
            }
            Vec::new()
        }
        // `Extensions::poll` handles these extension-wide events.
        Event::Remote(_) | Event::History(_) | Event::Agents(_) => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use mon_ipc::wire::Update;
    use mon_model::{Frame, ProcKey, ProcMeta, ProcUsage};
    use mon_plugin::protocol::FromPlugin;

    use super::*;

    fn description(boot: u64) -> SourceDescription {
        SourceDescription {
            index: 0,
            name: "server".to_string(),
            os: "Ubuntu".to_string(),
            boot,
            capabilities: vec!["recordings".to_string(), "unknown".to_string()],
            platform: "linux".to_string(),
            cpu_name: Some("Server CPU".to_string()),
            gpu_names: vec!["Server GPU".to_string()],
        }
    }

    fn update(name: &str, time_ms: u64) -> Update {
        let key = ProcKey {
            pid: 812,
            start_time: 1,
        };
        Update {
            metas: vec![ProcMeta {
                key,
                parent: None,
                parent_pid: 0,
                name: name.to_string(),
                session: 0,
                command: None,
                directory: None,
                inherited: Default::default(),
            }],
            frames: vec![Frame {
                time_ms,
                ..Frame::default()
            }],
            live: vec![key],
            usage: vec![(key, ProcUsage::default())],
            ..Update::default()
        }
    }

    #[test]
    fn a_new_boot_and_a_new_baseline_replace_the_previous_state() {
        let key = ProcKey {
            pid: 812,
            start_time: 1,
        };
        let mut feeds = HashMap::new();
        handle("demo", &mut feeds, Event::Source(description(7)));
        let changes = handle(
            "demo",
            &mut feeds,
            Event::Update {
                source: 0,
                baseline: true,
                update: update("old-process", 1000),
            },
        );
        assert_eq!(changes, vec![Change::Reset(source_id("demo", 0))]);
        // Repeating a report for the same boot preserves all data.
        handle("demo", &mut feeds, Event::Source(description(7)));
        assert_eq!(feeds[&0].shared.read().unwrap().history.len(), 1);
        // New boot with a reused PID and start time.
        handle("demo", &mut feeds, Event::Source(description(8)));
        assert!(feeds[&0].shared.read().unwrap().history.is_empty());
        assert!(!feeds[&0].catalog.contains(&key));
        handle(
            "demo",
            &mut feeds,
            Event::Update {
                source: 0,
                baseline: true,
                update: update("new-process", 2000),
            },
        );
        let state = feeds[&0].shared.read().unwrap();
        assert_eq!(state.catalog.get(&key).unwrap().name, "new-process");
        drop(state);
        // A new baseline within the same boot replaces names, as on reconnection.
        handle(
            "demo",
            &mut feeds,
            Event::Update {
                source: 0,
                baseline: true,
                update: update("renamed", 3000),
            },
        );
        let state = feeds[&0].shared.read().unwrap();
        assert_eq!(state.catalog.get(&key).unwrap().name, "renamed");
        assert_eq!(state.history.len(), 1);
    }

    #[test]
    fn duplicate_or_deeply_chained_processes_cost_only_their_number() {
        let key = |pid| ProcKey { pid, start_time: 1 };
        let chain = |count: u32| -> Vec<ProcMeta> {
            (1..=count)
                .map(|pid| ProcMeta {
                    key: key(pid),
                    parent: (pid > 1).then(|| key(pid - 1)),
                    parent_pid: pid - 1,
                    name: "worker.exe".to_string(),
                    session: 1,
                    command: None,
                    directory: None,
                    inherited: Default::default(),
                })
                .collect()
        };
        let mut feeds = HashMap::new();
        handle("demo", &mut feeds, Event::Source(description(7)));
        // Even if every key is duplicated, which the host rejects, tree construction stays linear.
        let twice = FromPlugin::Update {
            source: 0,
            baseline: true,
            update: Update {
                metas: chain(12),
                live: (1..=12).flat_map(|pid| [key(pid), key(pid)]).collect(),
                ..Update::default()
            },
        };
        assert!(mon_plugin::protocol::check(&twice).is_err());
        let FromPlugin::Update { update, .. } = twice else {
            unreachable!()
        };
        handle(
            "demo",
            &mut feeds,
            Event::Update {
                source: 0,
                baseline: true,
                update,
            },
        );
        let members = |feeds: &HashMap<u32, Feed>| -> usize {
            feeds[&0]
                .shared
                .read()
                .unwrap()
                .tree
                .iter()
                .map(|node| node.members.len())
                .sum()
        };
        assert_eq!(members(&feeds), 12);
        // A chain spanning the maximum process count must stay within stack and time limits.
        let count = mon_plugin::protocol::MAX_PROCESSES as u32;
        let started = Instant::now();
        handle(
            "demo",
            &mut feeds,
            Event::Update {
                source: 0,
                baseline: true,
                update: Update {
                    metas: chain(count),
                    live: (1..=count).map(key).collect(),
                    frames: vec![Frame {
                        time_ms: 1000,
                        ..Frame::default()
                    }],
                    ..Update::default()
                },
            },
        );
        assert_eq!(members(&feeds), count as usize);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
    }

    /// Exercise the same deep chain through the app's data and layout code in all three views. Run
    /// in a separate process to expose stack overflow as a test failure.
    #[test]
    fn a_deep_chain_is_safe_in_every_process_view() {
        const CHILD: &str = "MON_TEST_DEEP_CHAIN_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "extensions::tests::a_deep_chain_is_safe_in_every_process_view",
                ])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{:?}\n{}",
                output.status.code(),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        let key = |pid| ProcKey { pid, start_time: 1 };
        let count = mon_plugin::protocol::MAX_PROCESSES as u32;
        let update = Update {
            metas: (1..=count)
                .map(|pid| ProcMeta {
                    key: key(pid),
                    parent: (pid > 1).then(|| key(pid - 1)),
                    parent_pid: pid - 1,
                    name: "worker.exe".to_string(),
                    session: 1,
                    command: None,
                    directory: None,
                    inherited: Default::default(),
                })
                .collect(),
            live: (1..=count).map(key).collect(),
            frames: vec![Frame {
                time_ms: 1000,
                ..Frame::default()
            }],
            ..Update::default()
        };
        let mut feeds = HashMap::new();
        handle("demo", &mut feeds, Event::Source(description(7)));
        handle(
            "demo",
            &mut feeds,
            Event::Update {
                source: 0,
                baseline: true,
                update,
            },
        );
        let mut data = crate::data::Data::default();
        data.sync(&feeds[&0].shared);
        for view in [
            crate::data::ProcessView::Grouped,
            crate::data::ProcessView::Tree,
            crate::data::ProcessView::Single,
        ] {
            data.prepare_view(None, view);
            let members: usize = data
                .view_nodes(None, view)
                .iter()
                .map(|node| node.members.len())
                .sum();
            assert_eq!(members, count as usize, "{view:?}: alle Nachkommen gezählt");
        }
    }

    /// Apply Linux grouping rules to live and historical Linux data regardless of the Windows
    /// host's sessions.
    #[test]
    fn a_linux_computer_is_grouped_by_its_own_platform_live_and_in_history() {
        let key = |pid| ProcKey {
            pid,
            start_time: u64::from(pid),
        };
        let meta = |pid, parent: Option<u32>, name: &str| ProcMeta {
            key: key(pid),
            parent: parent.map(key),
            parent_pid: parent.unwrap_or(0),
            name: name.to_string(),
            session: 0,
            command: None,
            directory: None,
            inherited: Default::default(),
        };
        let busy = vec![(
            key(901),
            ProcUsage {
                cpu_percent: 30.0,
                ..ProcUsage::default()
            },
        )];
        let frame = |time_ms| Frame {
            time_ms,
            usage: busy.clone(),
            ..Frame::default()
        };
        let mut feeds = HashMap::new();
        handle("remote", &mut feeds, Event::Source(description(7)));
        handle(
            "remote",
            &mut feeds,
            Event::Update {
                source: 0,
                baseline: true,
                update: Update {
                    metas: vec![
                        meta(1, None, "systemd"),
                        meta(900, Some(1), "postgres"),
                        meta(901, Some(900), "postgres"),
                    ],
                    frames: vec![frame(1000), frame(2000)],
                    live: vec![key(1), key(900), key(901)],
                    usage: busy.clone(),
                    ..Update::default()
                },
            },
        );
        let mut data = crate::data::Data::default();
        data.sync(&feeds[&0].shared);
        let program = |nodes: &[mon_collect::tree::Node]| {
            nodes
                .iter()
                .find(|node| node.members.contains(&key(901)))
                .map(|node| (node.kind, node.label.clone()))
        };
        let expected = Some((
            mon_collect::tree::NodeKind::Application,
            "postgres".to_string(),
        ));
        assert_eq!(program(data.active_tree(None)), expected, "live");
        data.prepare_cursor(Some(1000));
        assert_eq!(program(data.active_tree(Some(1000))), expected, "Verlauf");
    }

    /// Exclude late and unrelated parts from the active query.
    #[test]
    fn only_the_current_query_of_the_same_computer_takes_answers() {
        let server = source_id("remote", 3);
        let other = source_id("remote", 4);
        let now = Instant::now();
        let mut history = Some(HistoryRequest {
            source: server,
            id: 2,
            overview: false,
            from_ms: 0,
            answers: Vec::new(),
            done: false,
            notes: Vec::new(),
            bytes: 0,
            started: now,
        });
        let part = |id, last| HistoryAnswer {
            source: 3,
            id,
            last,
            frames: vec![Frame {
                time_ms: 1000,
                ..Frame::default()
            }],
            ..HistoryAnswer::default()
        };
        // Discard the response to previous query 1.
        receive_history(&mut history, server, part(1, true));
        // Discard a matching query ID from another machine.
        receive_history(&mut history, other, part(2, true));
        assert!(history.as_ref().unwrap().answers.is_empty());
        receive_history(&mut history, server, part(2, false));
        receive_history(&mut history, server, part(2, true));
        let request = history.as_ref().unwrap();
        assert_eq!(request.answers.len(), 2);
        assert!(request.done);
        // Accept nothing after completion.
        receive_history(&mut history, server, part(2, true));
        assert_eq!(history.as_ref().unwrap().answers.len(), 2);
    }

    fn folder(root: &std::path::Path, name: &str, id: &str) {
        std::fs::create_dir_all(root.join(name)).unwrap();
        std::fs::write(
            root.join(name).join(manifest::FILE),
            format!(
                "id={id}\nversion=0.1.0\ncontract={}\nplatform={}\nentry=demo.exe\ncapabilities=source.telemetry\n",
                mon_plugin::protocol::CONTRACT_MAJOR,
                manifest::this_platform()
            ),
        )
        .unwrap();
        std::fs::write(root.join(name).join("demo.exe"), name).unwrap();
    }

    fn measured(root: &std::path::Path, name: &str) -> Package {
        let text = std::fs::read_to_string(root.join(name).join(manifest::FILE)).unwrap();
        Package::measure(&root.join(name), &Manifest::parse(&text).unwrap()).unwrap()
    }

    #[test]
    fn only_packages_of_this_release_with_a_unique_id_may_start() {
        let root = std::env::temp_dir().join(format!("mon-extensions-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        folder(&root, "first", "demo");
        folder(&root, "second", "demo");
        folder(&root, "known", "known");
        folder(&root, "stranger", "stranger");
        folder(&root, "changed", "changed");
        let mut release = HashMap::new();
        release.insert("demo".to_string(), measured(&root, "first"));
        release.insert("known".to_string(), measured(&root, "known"));
        release.insert("changed".to_string(), measured(&root, "changed"));
        std::fs::write(root.join("changed").join("demo.exe"), "other program").unwrap();
        let choice = root.join("chosen.txt");
        std::fs::write(&choice, "demo\nstranger").unwrap();
        let mut extensions =
            Extensions::discover(root.clone(), choice.clone(), &release, Instant::now());
        let refused = |extensions: &Extensions, name: &str| {
            extensions
                .entries
                .iter()
                .find(|entry| entry.dir.ends_with(name))
                .unwrap()
                .refused
                .clone()
        };
        assert_eq!(
            extensions
                .entries
                .iter()
                .filter(|entry| entry.enabled())
                .count(),
            0,
            "doppelte ID und fremdes Paket starten nicht, trotz gespeicherter Wahl"
        );
        assert!(
            refused(&extensions, "first")
                .unwrap()
                .contains("more than one folder")
        );
        assert!(
            refused(&extensions, "second")
                .unwrap()
                .contains("more than one folder")
        );
        assert!(
            refused(&extensions, "stranger")
                .unwrap()
                .contains("not part of this release")
        );
        assert!(refused(&extensions, "changed").unwrap().contains("differs"));
        assert_eq!(refused(&extensions, "known"), None);
        // Unrelated changes preserve selections for blocked packages.
        let known = extensions
            .entries
            .iter()
            .position(|entry| entry.dir.ends_with("known"))
            .unwrap();
        extensions.set_enabled(known, false, Instant::now());
        let saved = std::fs::read_to_string(&choice).unwrap();
        assert!(
            saved.contains("demo") && saved.contains("stranger"),
            "{saved}"
        );
        drop(extensions);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_reported_computer_gets_a_stable_source_of_its_own() {
        let id = source_id("demo", 0);
        assert_eq!(id, source_id("demo", 0));
        assert_ne!(id, source_id("demo", 1));
        assert_ne!(id, source_id("other", 0));
        assert!(!id.is_local());
        let mut feeds = HashMap::new();
        let changes = handle("demo", &mut feeds, Event::Source(description(7)));
        let [Change::Source(info)] = changes.as_slice() else {
            panic!("{changes:?}");
        };
        assert_eq!(info.id, id);
        assert_eq!(info.boot, BootId(7));
        assert_eq!(info.cpu_name.as_deref(), Some("Server CPU"));
        assert_eq!(info.gpu_name(0), Some("Server GPU"));
        assert!(
            !info.capabilities.recordings && !info.capabilities.response_time,
            "nur, was gemessen wird; Aufzeichnungen nie aus lokalen Dateien"
        );
    }

    #[test]
    fn updates_reach_the_shared_state_and_offline_is_kept() {
        let mut feeds = HashMap::new();
        handle("demo", &mut feeds, Event::Source(description(7)));
        let key = ProcKey {
            pid: 812,
            start_time: 1,
        };
        let update = Update {
            seq: 0,
            metas: vec![ProcMeta {
                key,
                parent: None,
                parent_pid: 1,
                name: "postgres".to_string(),
                session: 0,
                command: None,
                directory: None,
                inherited: Default::default(),
            }],
            frames: vec![Frame {
                time_ms: 1000,
                ..Frame::default()
            }],
            live: vec![key],
            usage: vec![(key, ProcUsage::default())],
            ..Update::default()
        };
        handle(
            "demo",
            &mut feeds,
            Event::Update {
                source: 0,
                baseline: true,
                update,
            },
        );
        let state = feeds[&0].shared.read().unwrap();
        assert_eq!(state.history.len(), 1);
        assert!(state.catalog.contains(&key));
        assert!(state.tcp.is_empty(), "keine Ports dieses Rechners");
        drop(state);
        handle(
            "demo",
            &mut feeds,
            Event::Offline {
                source: 0,
                reason: "ended".to_string(),
            },
        );
        assert_eq!(feeds[&0].offline.as_deref(), Some("ended"));
        // Ignore unknown sources.
        handle(
            "demo",
            &mut feeds,
            Event::Offline {
                source: 5,
                reason: "x".to_string(),
            },
        );
        assert_eq!(feeds.len(), 1);
    }
}
