//! Extension host.
//!
//! The host starts only packages that exactly match this release ([`crate::package`]).
//!
//! - On Windows, start the process suspended. Assign it to a Job Object with `KILL_ON_JOB_CLOSE`,
//!   a memory limit and a one-process limit before resuming it. When the app exits or crashes,
//!   Windows closes the job handle and terminates the extension.
//! - On Linux, give the child its own process group, a parent death signal (`PR_SET_PDEATHSIG`),
//!   a writable memory limit (`RLIMIT_DATA`) and a seccomp filter that permits new threads but
//!   blocks new processes. Execute the verified file through its open descriptor without
//!   reopening the path.
//!
//! The host refuses to start extensions if its privileges are elevated or unknown (ADR 0005 §1).
//!
//! The UI never waits for the extension. Dedicated threads handle reads and writes. Shutdown
//! proceeds asynchronously with a deadline. At [`QUEUE_BYTES`] of pending data, the host pauses
//! reads and the extension waits for space.

use std::collections::HashSet;
use std::fs::File;
use std::io::BufReader;
use std::path::PathBuf;
use std::process::{Child, Stdio};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, TrySendError, channel, sync_channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
#[path = "host_linux.rs"]
mod os;
#[cfg(windows)]
#[path = "host_windows.rs"]
mod os;
pub use os::is_elevated;

use crate::manifest::{Capability, FILE, Manifest};
use crate::package::{Digest, Package};
use crate::protocol::{
    self, AgentReport, AgentWatch, CONTRACT_MAJOR, CONTRACT_MINOR, DATA_DIR, FromPlugin,
    MAX_SOURCES, RemoteRequest, RemoteState, SourceDescription, ToPlugin,
};

/// Committed memory limit for the extension, independent of resident size (ADR 0005 §4).
pub const COMMIT_LIMIT: usize = 128 * 1024 * 1024;
/// Maximum decoded size of messages awaiting processing per extension.
pub const QUEUE_BYTES: usize = 16 * 1024 * 1024;
/// Maximum messages per poll. The next poll handles the rest.
pub const PER_POLL: usize = 16;
const HELLO_DEADLINE: Duration = Duration::from_secs(5);
const HEALTH_EVERY: Duration = Duration::from_secs(5);
const HEALTH_DEADLINE: Duration = Duration::from_secs(3);
const SHUTDOWN_GRACE: Duration = Duration::from_secs(2);
/// Maximum messages queued for writing to the extension.
const OUTBOX: usize = 8;
/// Delays before the first three restarts. After that the extension stays off.
const BACKOFF: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(5),
    Duration::from_secs(30),
];
/// Only crashes within this window count.
const CRASH_WINDOW: Duration = Duration::from_secs(10 * 60);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Off,
    Starting,
    Running,
    /// Disabled. Allow a graceful exit until the deadline, then terminate the process.
    Stopping {
        until: Instant,
    },
    /// Crashed. Restart after the delay.
    Restarting {
        at: Instant,
        reason: String,
    },
    /// Stays off until explicitly enabled again.
    Failed(String),
}

/// Events the app receives from a poll.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Source(SourceDescription),
    Update {
        source: u32,
        baseline: bool,
        update: mon_ipc::wire::Update,
    },
    Offline {
        source: u32,
        reason: String,
    },
    /// Connection state for an extension with `network.listen`.
    Remote(RemoteState),
    /// Part of a history response for a computer reported by the extension.
    History(crate::protocol::HistoryAnswer),
    /// What the watched agents are working on, from an extension with `agents.sessions`.
    Agents(AgentReport),
}

/// Memory used by messages awaiting processing. The reader thread waits for space.
#[derive(Default)]
struct Budget {
    state: Mutex<(usize, bool)>,
    freed: Condvar,
}

impl Budget {
    /// Waits for space. A single message always fits in an empty queue. Returns `false` if the
    /// host has stopped reading.
    fn reserve(&self, bytes: usize) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        loop {
            let (used, closed) = *state;
            if closed {
                return false;
            }
            if used == 0 || used + bytes <= QUEUE_BYTES {
                state.0 += bytes;
                return true;
            }
            state = self
                .freed
                .wait(state)
                .unwrap_or_else(|error| error.into_inner());
        }
    }

    fn release(&self, bytes: usize) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.0 = state.0.saturating_sub(bytes);
        self.freed.notify_all();
    }

    fn used(&self) -> usize {
        self.state.lock().map_or(0, |state| state.0)
    }

    fn close(&self) {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .1 = true;
        self.freed.notify_all();
    }
}

type Incoming = Result<(FromPlugin, usize), String>;

struct Running {
    child: Child,
    contained: os::Contained,
    outbox: SyncSender<ToPlugin>,
    messages: Receiver<Incoming>,
    budget: Arc<Budget>,
    started: Instant,
    greeted: bool,
    health_due: Instant,
    health_waiting: Option<(u64, Instant)>,
    sources: HashSet<u32>,
    /// All sources reported during this run, including those now offline.
    known: HashSet<u32>,
}

pub struct Plugin {
    pub manifest: Manifest,
    pub dir: PathBuf,
    /// Expected package contents for this release.
    package: Package,
    state: State,
    running: Option<Running>,
    crashes: Vec<Instant>,
    health_id: u64,
    env: Vec<(String, String)>,
}

impl Plugin {
    /// `package` comes from the release list. Only an exact match can start.
    pub fn new(manifest: Manifest, dir: PathBuf, package: Package) -> Self {
        Self {
            manifest,
            dir,
            package,
            state: State::Off,
            running: None,
            crashes: Vec::new(),
            health_id: 0,
            env: Vec::new(),
        }
    }

    /// Sets [`DATA_DIR`] to the extension's own directory for keys and settings.
    pub fn set_data_dir(&mut self, dir: &std::path::Path) {
        self.env.retain(|(key, _)| key != DATA_DIR);
        self.env
            .push((DATA_DIR.to_string(), dir.to_string_lossy().into_owned()));
    }

    /// Queues a request without waiting. Fails if the extension lacks `network.listen` or is not
    /// running.
    pub fn request(&mut self, request: RemoteRequest) -> Result<(), String> {
        if !self.can(Capability::NetworkListen) {
            return Err("this extension accepts no connections".to_string());
        }
        self.queue(ToPlugin::Remote(request))
    }

    /// Queues the list of agents to follow without waiting. Fails if the extension lacks
    /// `agents.sessions` or is not running.
    pub fn watch_agents(&mut self, watch: AgentWatch) -> Result<(), String> {
        if !self.can(Capability::AgentSessions) {
            return Err("this extension reads no agent sessions".to_string());
        }
        self.queue(ToPlugin::Agents(watch))
    }

    pub fn can(&self, capability: Capability) -> bool {
        self.manifest.capabilities.contains(&capability)
    }

    fn queue(&self, message: ToPlugin) -> Result<(), String> {
        let running = self.running.as_ref().ok_or("not running")?;
        running
            .outbox
            .try_send(message)
            .map_err(|_| "the extension is busy".to_string())
    }

    /// Test-only environment settings for the extension, e.g. to simulate failures.
    #[doc(hidden)]
    pub fn set_env(&mut self, key: &str, value: &str) {
        self.env.push((key.to_string(), value.to_string()));
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    /// Whether the extension should be running, including during a restart.
    pub fn enabled(&self) -> bool {
        !matches!(self.state, State::Off | State::Stopping { .. })
    }

    /// PID of the running extension for resource monitoring.
    pub fn pid(&self) -> Option<u32> {
        self.running.as_ref().map(|running| running.child.id())
    }

    /// Whether messages are waiting. Poll again soon if so.
    pub fn backlog(&self) -> bool {
        self.running
            .as_ref()
            .is_some_and(|running| running.budget.used() > 0)
    }

    /// Memory used by messages awaiting processing.
    pub fn queued_bytes(&self) -> usize {
        self.running
            .as_ref()
            .map_or(0, |running| running.budget.used())
    }

    /// Starts immediately, even after earlier failures or during shutdown.
    pub fn enable(&mut self, now: Instant) {
        self.crashes.clear();
        if matches!(self.state, State::Stopping { .. }) {
            self.kill("turned off");
        }
        if self.running.is_none() {
            self.start(now);
        }
    }

    fn start(&mut self, now: Instant) {
        match self.spawn(now) {
            Ok(running) => {
                self.running = Some(running);
                self.state = State::Starting;
            }
            Err(reason) => self.state = State::Failed(reason),
        }
    }

    /// Checks the manifest and executable against the release. Keeps the verified executable open
    /// and protected against modification or replacement until the process starts.
    fn verified_entry(&self) -> Result<File, String> {
        let changed = || "package differs from this release; not started".to_string();
        let text =
            std::fs::read(self.dir.join(FILE)).map_err(|error| format!("manifest: {error}"))?;
        if Digest::of(&text) != self.package.manifest
            || Manifest::parse(&String::from_utf8_lossy(&text)).as_ref() != Ok(&self.manifest)
        {
            return Err(changed());
        }
        let entry = os::open_entry(&self.dir.join(&self.manifest.entry))
            .map_err(|error| format!("program: {error}"))?;
        if Digest::of_reader(&entry).map_err(|error| format!("program: {error}"))?
            != self.package.entry
        {
            return Err(changed());
        }
        Ok(entry)
    }

    fn spawn(&self, now: Instant) -> Result<Running, String> {
        if let Some(reason) = self.manifest.incompatibility() {
            return Err(reason);
        }
        if let Some((_, dir)) = self.env.iter().find(|(key, _)| key == DATA_DIR) {
            std::fs::create_dir_all(dir).map_err(|error| format!("{dir}: {error}"))?;
        }
        match is_elevated() {
            Ok(false) => {}
            Ok(true) => {
                return Err(os::ELEVATED.to_string());
            }
            Err(error) => {
                return Err(format!(
                    "administrator rights could not be checked ({error}); not started"
                ));
            }
        }
        let entry = self.verified_entry()?;
        let mut command = os::command(&self.dir.join(&self.manifest.entry), &entry)?;
        command
            .current_dir(&self.dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for (key, value) in &self.env {
            command.env(key, value);
        }
        let spawned = os::spawn(command);
        drop(entry);
        let mut child = spawned.map_err(|error| format!("start: {error}"))?;
        let contained = match os::contain(&child) {
            Ok(contained) => contained,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
        };
        let mut stdin = child.stdin.take().ok_or("no input pipe")?;
        let stdout = child.stdout.take().ok_or("no output pipe")?;
        let budget = Arc::new(Budget::default());
        let (sender, messages) = channel();
        let reader_budget = Arc::clone(&budget);
        std::thread::Builder::new()
            .name(format!("plugin-{}", self.manifest.id))
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                loop {
                    let message = protocol::read::<FromPlugin>(&mut reader)
                        .map_err(|error| {
                            if error.kind() == std::io::ErrorKind::UnexpectedEof {
                                "ended".to_string()
                            } else {
                                format!("invalid message: {error}")
                            }
                        })
                        .and_then(|message| {
                            protocol::check(&message)
                                .map(|()| message)
                                .map_err(|error| format!("invalid message: {error}"))
                        });
                    let incoming = match message {
                        Ok(message) => {
                            let bytes = protocol::footprint(&message);
                            if !reader_budget.reserve(bytes) {
                                break;
                            }
                            Ok((message, bytes))
                        }
                        Err(reason) => Err(reason),
                    };
                    let stop = incoming.is_err();
                    if sender.send(incoming).is_err() || stop {
                        break;
                    }
                }
            })
            .map_err(|error| format!("reader: {error}"))?;
        let (outbox, pending) = sync_channel::<ToPlugin>(OUTBOX);
        std::thread::Builder::new()
            .name(format!("plugin-{}-out", self.manifest.id))
            .spawn(move || {
                for message in pending {
                    if protocol::write(&mut stdin, &message).is_err() {
                        break;
                    }
                }
            })
            .map_err(|error| format!("writer: {error}"))?;
        outbox
            .try_send(ToPlugin::Hello {
                major: CONTRACT_MAJOR,
                minor: CONTRACT_MINOR,
            })
            .map_err(|error| format!("handshake: {error}"))?;
        Ok(Running {
            child,
            contained,
            outbox,
            messages,
            budget,
            started: now,
            greeted: false,
            health_due: now + HEALTH_EVERY,
            health_waiting: None,
            sources: HashSet::new(),
            known: HashSet::new(),
        })
    }

    /// Processes up to [`PER_POLL`] messages, checks deadlines and restarts the extension after
    /// the delay. Never blocks.
    pub fn poll(&mut self, now: Instant) -> Vec<Event> {
        self.poll_some(now, PER_POLL)
    }

    /// Like [`Plugin::poll`], with a caller-specified budget of `limit` messages.
    pub fn poll_some(&mut self, now: Instant, limit: usize) -> Vec<Event> {
        let mut events = Vec::new();
        match &self.state {
            State::Restarting { at, .. } if now >= *at => self.start(now),
            State::Stopping { until } => {
                let until = *until;
                let ended = self
                    .running
                    .as_mut()
                    .is_none_or(|running| matches!(running.child.try_wait(), Ok(Some(_))));
                if ended || now >= until {
                    self.kill("turned off");
                    self.state = State::Off;
                }
                return events;
            }
            _ => {}
        }
        let Some(running) = &mut self.running else {
            return events;
        };
        let mut failure = None;
        for _ in 0..limit.min(PER_POLL) {
            match running.messages.try_recv() {
                Ok(Ok((message, bytes))) => {
                    running.budget.release(bytes);
                    if let Err(reason) = accept(running, &self.manifest, message, &mut events) {
                        failure = Some(reason);
                        break;
                    }
                }
                Ok(Err(reason)) => {
                    failure = Some(reason);
                    break;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    failure = Some("ended".to_string());
                    break;
                }
            }
        }
        if failure.is_none() {
            if running.greeted {
                self.state = State::Running;
            } else if now.duration_since(running.started) > HELLO_DEADLINE {
                failure = Some("no handshake".to_string());
            }
        }
        if failure.is_none() && running.greeted {
            match running.health_waiting {
                Some((_, sent)) if now.duration_since(sent) > HEALTH_DEADLINE => {
                    failure = Some("not responding".to_string());
                }
                None if now >= running.health_due => {
                    self.health_id += 1;
                    let id = self.health_id;
                    match running.outbox.try_send(ToPlugin::Health { id }) {
                        Ok(()) => running.health_waiting = Some((id, now)),
                        // The extension has stopped reading messages from the host.
                        Err(TrySendError::Full(_)) => failure = Some("not responding".to_string()),
                        Err(TrySendError::Disconnected(_)) => failure = Some("ended".to_string()),
                    }
                }
                _ => {}
            }
        }
        if failure.is_none()
            && let Ok(Some(status)) = running.child.try_wait()
        {
            failure = Some(format!("ended with {status}"));
        }
        if let Some(reason) = failure {
            events.extend(self.crashed(now, reason));
        }
        events
    }

    fn crashed(&mut self, now: Instant, reason: String) -> Vec<Event> {
        let events = self.kill(&reason);
        self.crashes
            .retain(|at| now.duration_since(*at) < CRASH_WINDOW);
        self.crashes.push(now);
        self.state = match BACKOFF.get(self.crashes.len() - 1) {
            Some(wait) => State::Restarting {
                at: now + *wait,
                reason,
            },
            None => State::Failed(format!(
                "{reason}; gave up after {} restarts",
                BACKOFF.len()
            )),
        };
        events
    }

    /// Terminates the process without waiting and marks its sources offline.
    fn kill(&mut self, reason: &str) -> Vec<Event> {
        let Some(running) = self.running.take() else {
            return Vec::new();
        };
        running.budget.close();
        os::end(running.contained, running.child);
        running
            .sources
            .iter()
            .map(|source| Event::Offline {
                source: *source,
                reason: reason.to_string(),
            })
            .collect()
    }

    /// Requests shutdown and returns immediately. Sources go offline at once. If the extension
    /// misses the deadline, a later poll terminates it.
    pub fn disable(&mut self) -> Vec<Event> {
        let Some(running) = &mut self.running else {
            self.state = State::Off;
            return Vec::new();
        };
        if matches!(self.state, State::Stopping { .. }) {
            return Vec::new();
        }
        let _ = running.outbox.try_send(ToPlugin::Shutdown);
        let events = running
            .sources
            .drain()
            .map(|source| Event::Offline {
                source,
                reason: "turned off".to_string(),
            })
            .collect();
        self.state = State::Stopping {
            until: Instant::now() + SHUTDOWN_GRACE,
        };
        events
    }
}

impl Drop for Plugin {
    fn drop(&mut self) {
        // On app exit, wait briefly for the extension to exit to avoid leaving it running.
        if let Some(running) = self.running.take() {
            running.budget.close();
            os::end_and_wait(running.contained, running.child, Duration::from_secs(1));
        }
    }
}

/// Validates a message. A protocol violation terminates the extension.
fn accept(
    running: &mut Running,
    manifest: &Manifest,
    message: FromPlugin,
    events: &mut Vec<Event>,
) -> Result<(), String> {
    let telemetry = || {
        if manifest.capabilities.contains(&Capability::SourceTelemetry) {
            Ok(())
        } else {
            Err("reports computers without the capability source.telemetry".to_string())
        }
    };
    match message {
        FromPlugin::Hello { major, id, .. } => {
            if running.greeted {
                return Err("second handshake".to_string());
            }
            if major != CONTRACT_MAJOR {
                return Err(format!(
                    "contract version {major}, this app supports {CONTRACT_MAJOR}"
                ));
            }
            if id != manifest.id {
                return Err(format!("reports id {id}, manifest says {}", manifest.id));
            }
            running.greeted = true;
        }
        _ if !running.greeted => return Err("message before handshake".to_string()),
        FromPlugin::Source(source) => {
            telemetry()?;
            if !running.sources.contains(&source.index)
                && running.sources.len() >= MAX_SOURCES as usize
            {
                return Err(format!("more than {MAX_SOURCES} computers"));
            }
            running.sources.insert(source.index);
            running.known.insert(source.index);
            events.push(Event::Source(source));
        }
        FromPlugin::Update {
            source,
            baseline,
            update,
        } => {
            telemetry()?;
            if !running.sources.contains(&source) {
                return Err(format!("update for unknown source {source}"));
            }
            events.push(Event::Update {
                source,
                baseline,
                update,
            });
        }
        FromPlugin::Offline { source, reason } => {
            telemetry()?;
            if running.sources.remove(&source) {
                events.push(Event::Offline { source, reason });
            }
        }
        FromPlugin::History(answer) => {
            telemetry()?;
            if !manifest.capabilities.contains(&Capability::NetworkListen) {
                return Err("reports history without the capability network.listen".to_string());
            }
            // An offline computer can still receive a final response. Reject only sources never
            // reported.
            if !running.known.contains(&answer.source) {
                return Err(format!("history for unknown source {}", answer.source));
            }
            events.push(Event::History(answer));
        }
        FromPlugin::Remote(state) => {
            if !manifest.capabilities.contains(&Capability::NetworkListen) {
                return Err("reports connections without the capability network.listen".to_string());
            }
            events.push(Event::Remote(state));
        }
        FromPlugin::Agents(report) => {
            if !manifest.capabilities.contains(&Capability::AgentSessions) {
                return Err("reports agents without the capability agents.sessions".to_string());
            }
            events.push(Event::Agents(report));
        }
        FromPlugin::Health { id } => match running.health_waiting {
            Some((waiting, _)) if waiting == id => {
                running.health_waiting = None;
                running.health_due = Instant::now() + HEALTH_EVERY;
            }
            _ => return Err(format!("unexpected health reply {id}")),
        },
    }
    Ok(())
}
