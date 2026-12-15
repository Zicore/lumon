//! Runs capture, recording and diagnostics in the background.
//!
//! Interfaces only read data. A frozen window cannot stall capture, and a slow disk cannot block
//! the UI or capture.
//!
//! On Windows, one process owns capture on each host. It records and publishes every tick. Other
//! processes follow the stream or wait to take over (ADR 0005, R1). On Linux the app captures
//! directly and holds a lock to prevent a second instance.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as platform;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as platform;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mon_collect::catalog::Catalog;
use mon_collect::tree::{Node, build_tree};
use mon_collect::{Mode, data_dir};
use mon_diagnose::{Report, analyze};
use mon_ipc::Names;
use mon_ipc::wire::{CaptureMode, Update};
use mon_model::{Frame, ProcKey, ProcMeta, ProcUsage};
use mon_recorder::Recorder;

const TICK: Duration = Duration::from_secs(1);
/// Seconds of history kept in memory. Older data stays on disk.
const HISTORY_SECONDS: usize = 3600;
/// Bound the diagnostic lookback by the longest analysis window.
const ANALYSIS_WINDOW_MS: u64 = 130_000;
/// Enough history for diagnostics when no one is viewing the timeline.
pub const ANALYSIS_SECONDS: usize = 140;
const PORT_REFRESH_TICKS: u64 = 5;
const CATALOG_CLEANUP_TICKS: u64 = 60;
const RECORDER_QUEUE: usize = 32;

/// Where the UI gets its readings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Role {
    #[default]
    Starting,
    /// This process captures and publishes data.
    Capturing,
    /// This process reads another collector's stream.
    Following { pid: u32, other_session: bool },
    /// No current readings available.
    Waiting(Wait),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait {
    /// Another process owns capture. Its stream is still disconnected.
    Connecting,
    /// Another user owns capture.
    OtherUser,
    /// The owner runs a different version and has retained capture.
    OtherVersion,
    /// Waiting to take over capture from another process.
    Standby,
    /// The owner is still running but has stopped sending ticks. Displayed values are stale.
    Stalled,
}

/// Runtime state shared with the UI.
#[derive(Default)]
pub struct Shared {
    /// Recent frames for diagnostics. The UI maintains its own longer history.
    pub history: Vec<Frame>,
    /// Loaded recording and metadata, retrieved once by the UI.
    pub backlog: Vec<Frame>,
    pub backlog_metas: Vec<ProcMeta>,
    pub backlog_ready: bool,
    pub catalog: Catalog,
    pub live: Vec<ProcKey>,
    pub live_usage: HashMap<ProcKey, ProcUsage>,
    pub tree: Vec<Node>,
    pub report: Report,
    pub tcp: HashMap<u32, mon_model::TcpUse>,
    pub mode: Option<Mode>,
    pub elevated: bool,
    /// Reason capture stopped or data is missing.
    pub error: Option<String>,
    pub recorder_error: Option<String>,
    /// Duration of the last tick, shown as capture overhead.
    pub tick_ms: f32,
    pub role: Role,
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

/// Local recording directory. Linux uses a separate directory per boot because process start times
/// are relative to boot and the same PID and start time can recur after a restart.
pub fn recordings_dir() -> PathBuf {
    let dir = data_dir().join("recordings");
    #[cfg(target_os = "linux")]
    let dir = dir.join(boot_folder(
        &std::fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap_or_default(),
        &std::fs::read_to_string("/proc/stat").unwrap_or_default(),
    ));
    dir
}

/// Names the directory after the kernel boot ID, falling back to the boot time.
#[cfg(any(target_os = "linux", test))]
fn boot_folder(boot_id: &str, stat: &str) -> String {
    let id: String = boot_id
        .trim()
        .chars()
        .filter(|character| character.is_ascii_hexdigit() || *character == '-')
        .collect();
    if !id.is_empty() {
        return format!("boot-{id}");
    }
    stat.lines()
        .find_map(|line| line.strip_prefix("btime "))
        .and_then(|value| value.trim().parse::<u64>().ok())
        .map_or_else(
            || "boot-unknown".to_string(),
            |time| format!("btime-{time}"),
        )
}

pub struct Options {
    /// Whether to record to disk.
    pub record: bool,
    /// Load existing recordings so history remains available across restarts.
    pub load_history: bool,
    /// Seconds to retain in memory. Recording alone requires only the diagnostic window.
    pub keep_seconds: usize,
    /// Called after each tick, e.g. to wake the UI.
    pub on_update: Option<Box<dyn Fn() + Send>>,
    /// Follow another owner's stream when enabled. Otherwise wait to take over capture.
    pub follow: bool,
    /// Let an elevated app take over from an owner running in basic mode.
    pub prefer_capture: bool,
    pub names: Names,
}

impl Options {
    /// Test configuration with separate names and no disk reads or writes for recordings.
    pub fn quiet(names: Names) -> Self {
        Self {
            record: false,
            load_history: false,
            keep_seconds: ANALYSIS_SECONDS,
            on_update: None,
            follow: true,
            prefer_capture: false,
            names,
        }
    }
}

pub struct Engine {
    pub shared: Arc<RwLock<Shared>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Engine {
    pub fn start(options: Options) -> Self {
        let shared = Arc::new(RwLock::new(Shared::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let shared = Arc::clone(&shared);
            let stop = Arc::clone(&stop);
            std::thread::Builder::new()
                .name("erfassung".to_string())
                .spawn(move || platform::run(&shared, &stop, options))
                .expect("Thread starten")
        };
        Self {
            shared,
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Writes frames on a dedicated thread. `flush` signals another process's request to flush the
/// buffer.
fn start_recorder_thread(
    shared: &Arc<RwLock<Shared>>,
    flush: impl Fn() -> bool + Send + 'static,
) -> Option<(SyncSender<Frame>, JoinHandle<()>)> {
    // Linux uses one directory per boot with a shared storage budget.
    #[cfg(target_os = "linux")]
    let opened = Recorder::with_shared_budget(
        recordings_dir(),
        mon_recorder::DEFAULT_RETENTION_MS,
        mon_recorder::DEFAULT_MAX_BYTES,
    );
    #[cfg(not(target_os = "linux"))]
    let opened = Recorder::open(recordings_dir());
    let mut recorder = match opened {
        Ok(recorder) => recorder,
        Err(error) => {
            if let Ok(mut state) = shared.write() {
                state.recorder_error = Some(error.to_string());
            }
            return None;
        }
    };
    let (sender, receiver) = sync_channel::<Frame>(RECORDER_QUEUE);
    let shared = Arc::clone(shared);
    let thread = std::thread::spawn(move || {
        while let Ok(frame) = receiver.recv() {
            let result = recorder
                .record(&frame, |key| shared.read().ok()?.catalog.get(key).cloned())
                .and_then(|()| if flush() { recorder.flush() } else { Ok(()) });
            if let Err(error) = result
                && let Ok(mut state) = shared.write()
            {
                state.recorder_error = Some(error.to_string());
            }
        }
    });
    Some((sender, thread))
}

/// Loads the last hour of recordings to restore history after a restart.
fn load_backlog(shared: &Arc<RwLock<Shared>>, keep_seconds: usize) {
    let now = now_ms();
    let recording = mon_recorder::load(
        &recordings_dir(),
        now.saturating_sub(HISTORY_SECONDS as u64 * 1000),
        now,
    );
    if let Ok(mut state) = shared.write() {
        for meta in recording.metas.values() {
            state.catalog.insert(meta.clone());
        }
        state.backlog_metas = recording.metas.into_values().collect();
        let tail = recording.frames.len().saturating_sub(keep_seconds);
        state.history = recording.frames[tail..].to_vec();
        state.backlog = recording.frames;
    }
}

fn set_role(shared: &Arc<RwLock<Shared>>, role: Role) {
    if let Ok(mut state) = shared.write()
        && state.role != role
    {
        state.role = role;
    }
}

fn from_wire(mode: CaptureMode) -> Mode {
    match mode {
        CaptureMode::Basic => Mode::Basic,
        CaptureMode::Full => Mode::Full,
        CaptureMode::FullFailed(reason) => Mode::FullFailed(reason),
    }
}

/// Appends new frames and trims history to the required window.
fn push_history(state: &mut Shared, frames: Vec<Frame>, keep_seconds: usize) {
    state.history.extend(frames);
    if state.history.len() > keep_seconds + (keep_seconds / 12).max(10) {
        let excess = state.history.len() - keep_seconds;
        state.history.drain(..excess);
    }
}

fn analyze_recent(state: &mut Shared, catalog: &Catalog) {
    let now = now_ms();
    let start = state
        .history
        .partition_point(|item| item.time_ms + ANALYSIS_WINDOW_MS < now);
    state.report = analyze(&state.history[start..], catalog);
}

/// Apply a remote snapshot, e.g. from a plugin, like a local tick. Exclude local ports because they
/// belong to this host.
pub fn apply_source(
    shared: &Arc<RwLock<Shared>>,
    catalog: &mut Catalog,
    update: Update,
    baseline: bool,
    ticks: u64,
) {
    apply_update(
        shared,
        catalog,
        update,
        baseline,
        ANALYSIS_SECONDS,
        None,
        ticks,
    );
}

fn apply_update(
    shared: &Arc<RwLock<Shared>>,
    catalog: &mut Catalog,
    update: Update,
    baseline: bool,
    keep_seconds: usize,
    ports: Option<HashMap<u32, mon_model::TcpUse>>,
    ticks: u64,
) {
    for meta in update.metas {
        if !catalog.contains(&meta.key) {
            catalog.insert(meta);
        }
    }
    let usage: HashMap<ProcKey, ProcUsage> = update.usage.into_iter().collect();
    let tree = build_tree(&update.live, catalog, &usage);
    let Ok(mut state) = shared.write() else {
        return;
    };
    if baseline {
        // On reconnect, replace previous state with the owner's current snapshot.
        state.history.clear();
    }
    let newest = state.history.last().map_or(0, |frame| frame.time_ms);
    let frames: Vec<Frame> = update
        .frames
        .into_iter()
        .filter(|frame| frame.time_ms > newest)
        .collect();
    push_history(&mut state, frames, keep_seconds);
    analyze_recent(&mut state, catalog);
    state.tree = tree;
    state.live = update.live;
    state.live_usage = usage;
    if let Some(tcp) = ports {
        state.tcp = tcp;
    }
    sync_catalog(&mut state.catalog, catalog);
    if ticks.is_multiple_of(CATALOG_CLEANUP_TICKS) {
        cleanup_catalog(&mut state, catalog);
    }
    state.mode = update.status.mode.map(from_wire);
    state.elevated = update.status.elevated;
    state.error = update.status.error;
    state.recorder_error = update.status.recorder_error;
    state.tick_ms = update.status.tick_ms;
}

fn sync_catalog(target: &mut Catalog, source: &Catalog) {
    target.set_platform(source.platform());
    if target.len() == source.len() {
        return;
    }
    for meta in source.iter() {
        if !target.contains(&meta.key) {
            target.insert(meta.clone());
        }
    }
}

/// Keep live processes, those appearing in history and their ancestors.
fn cleanup_catalog(state: &mut Shared, source: &mut Catalog) {
    let mut keep: HashSet<ProcKey> = state.live.iter().copied().collect();
    for frame in &state.history {
        keep.extend(frame.usage.iter().map(|(key, _)| *key));
        keep.extend(frame.churn.iter().filter_map(|group| group.parent));
    }
    let mut pending: Vec<ProcKey> = keep.iter().copied().collect();
    while let Some(key) = pending.pop() {
        if let Some(parent) = state.catalog.get(&key).and_then(|meta| meta.parent)
            && keep.insert(parent)
        {
            pending.push(parent);
        }
    }
    state.catalog.retain(|key| keep.contains(key));
    source.retain(|key| keep.contains(key));
}

#[cfg(test)]
mod boot_tests {
    use super::boot_folder;

    #[test]
    fn each_boot_gets_its_own_folder_and_nothing_escapes_it() {
        assert_eq!(
            boot_folder("6f1e9c2a-1b2c-4d5e-8f90-123456789abc\n", ""),
            "boot-6f1e9c2a-1b2c-4d5e-8f90-123456789abc"
        );
        assert_ne!(
            boot_folder("6f1e9c2a-0000\n", ""),
            boot_folder("6f1e9c2a-0001\n", "")
        );
        assert_eq!(boot_folder("../..", ""), "boot-unknown");
        assert_eq!(
            boot_folder("", "cpu 1 2 3\nbtime 1700000000\n"),
            "btime-1700000000"
        );
    }
}
