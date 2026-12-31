//! The runner's uplink connects to the hub and sends local readings.
//!
//! The runner initiates the connection without opening a listening port. It verifies the hub's
//! pin and authenticates with its own key. Capture never waits for the network. A short queue
//! feeds ticks to the uplink thread. If the queue fills, the runner drops a tick and sends a
//! baseline next.
//!
//! Only the service account can read the files in the uplink directory.
//! - `device.key` holds the runner's key, generated once.
//! - The pairing script writes `hub=`, `pin=` and `token=` to `invitation.txt`. The runner
//!   removes it when the hub accepts or refuses the invitation, or if the file is invalid.
//! - `hub.txt` stores the hub address and pin after successful pairing.
//!
//! The runner sends command lines and paths only with the owner's explicit permission.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use mon_model::{Frame, ProcKey, ProcMeta, ProcUsage};
use mon_wire::convert::{HistoryChunk, encode_history, encode_update, history_footprint};
use mon_wire::messages::{
    Enroll, Hello, HistoryKind, HistoryQuery, HubBody, HubMessage, Reason, RunnerBody,
    RunnerMessage, Update,
};

use crate::channel::{HANDSHAKE, RunnerChannel};
use crate::identity::{Identity, Pin, parse_hex32};

/// Reads the local recording for a history query. Arguments specify the time range, whether to
/// return minute summaries or individual ticks, and where to send the parts. At most one reader
/// runs at a time, on a dedicated thread separate from capture.
pub type HistorySource = Arc<dyn Fn(u64, u64, bool, &Answer) + Send + Sync>;

/// Maximum number of parts queued for the uplink before the reader must wait.
const REPLIES: usize = 2;

enum Reply {
    Chunk(HistoryChunk),
    Done,
}

/// Passes parts from the reader to the uplink while this query is current.
pub struct Answer {
    generation: u64,
    current: Arc<AtomicU64>,
    sender: SyncSender<(u64, Reply)>,
}

impl Answer {
    /// Whether the response is still wanted. A newer query or a disconnect cancels it.
    pub fn wanted(&self) -> bool {
        self.current.load(Ordering::Relaxed) == self.generation
    }

    /// Forwards a part, waiting for the uplink to catch up. Stop reading on `false`.
    pub fn send(&self, chunk: HistoryChunk) -> bool {
        self.deliver(Reply::Chunk(chunk))
    }

    fn deliver(&self, reply: Reply) -> bool {
        let mut item = (self.generation, reply);
        loop {
            if !self.wanted() {
                return false;
            }
            match self.sender.try_send(item) {
                Ok(()) => return true,
                Err(TrySendError::Full(back)) => {
                    item = back;
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(TrySendError::Disconnected(_)) => return false,
            }
        }
    }
}

/// Response currently being sent.
struct Answering {
    id: u64,
    generation: u64,
    packer: Option<Packer>,
    /// Bytes sent for this response.
    sent: usize,
    oversized: bool,
    notes: Vec<String>,
}

/// Maximum time range for a minute overview.
pub const OVERVIEW_SPAN_MS: u64 = 25 * 3_600_000;
/// Maximum time range for a query with individual ticks.
pub const PERIOD_SPAN_MS: u64 = 30 * 60_000;
/// Maximum response size across all parts of one query (ADR 0005 §4).
pub const ANSWER_BYTES: usize = 8 * 1024 * 1024;
/// Per-part limits on ticks and process metadata, well below the decoding limits.
const FRAMES_PER_PART: usize = 200;
const PART_METAS: usize = 4096;
/// Maximum encoded part size. The message limit is 1 MiB.
const PART_BYTES: usize = 512 * 1024;
/// Maximum decoded size per part, one quarter of the hub's per-connection budget.
pub const PART_FOOTPRINT: usize = mon_wire::convert::MAX_PART_FOOTPRINT;

/// Ticks the uplink retains for the next baseline.
pub const FRAMES: usize = 60;
const QUEUE: usize = 4;
const BACKOFF_MAX: Duration = Duration::from_secs(60);
/// Retry infrequently for unknown or revoked devices.
const NOT_ADMITTED: Duration = Duration::from_secs(300);
const PENDING: Duration = Duration::from_secs(5);
/// A connection lasting this long resets the retry delay.
const STABLE: Duration = Duration::from_secs(60);

/// One capture tick.
#[derive(Clone, Debug, Default)]
pub struct Tick {
    pub frame: Frame,
    pub live: Vec<ProcKey>,
    /// Resource usage of all live processes.
    pub usage: Vec<(ProcKey, ProcUsage)>,
    /// Process metadata the uplink has yet to receive.
    pub metas: Vec<ProcMeta>,
}

/// Runner description.
#[derive(Clone, Debug)]
pub struct Describe {
    pub name: String,
    pub os: String,
    pub boot_id: String,
    pub version: String,
    pub capabilities: Vec<String>,
    /// `linux` or `windows`.
    pub platform: String,
    pub cpu_name: Option<String>,
    /// Graphics adapter names in the same order as [`mon_model::SystemMetric::gpus`].
    pub gpu_names: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    NotPaired,
    Pairing,
    /// Invitation redeemed. The owner must approve the device on the host computer.
    WaitingForConfirmation,
    Connecting,
    Connected,
    /// Offline with a reason. The uplink will retry later.
    Offline(String),
}

pub struct Uplink {
    ticks: SyncSender<Tick>,
    dropped: Arc<AtomicBool>,
    status: Arc<Mutex<Status>>,
    pin: Pin,
    /// Processes whose metadata the uplink thread has already received.
    offered: Mutex<HashSet<ProcKey>>,
}

impl Uplink {
    /// Loads or creates the key and starts the uplink thread. `history` supplies the recording
    /// for history queries. Without it, the runner reports that no recording is available.
    pub fn start(
        dir: PathBuf,
        describe: Describe,
        share_commands: bool,
        history: Option<HistorySource>,
    ) -> Result<Self, String> {
        crate::keystore::create_private_dir(&dir)
            .map_err(|error| format!("{}: {error}", dir.display()))?;
        let identity = Identity::load_or_create(&dir.join("device.key"))?;
        let pin = identity.pin();
        let (ticks, receiver) = sync_channel(QUEUE);
        let dropped = Arc::new(AtomicBool::new(false));
        let status = Arc::new(Mutex::new(Status::NotPaired));
        let (replies_to, replies) = sync_channel(REPLIES);
        let mut worker = Worker {
            history,
            generation: Arc::new(AtomicU64::new(0)),
            reading: Arc::new(AtomicBool::new(false)),
            replies_to,
            replies,
            queued: None,
            answering: None,
            dir,
            describe,
            share_commands,
            identity,
            ticks: receiver,
            dropped: Arc::clone(&dropped),
            status: Arc::clone(&status),
            state: State::default(),
            stream: stream_id(),
        };
        std::thread::Builder::new()
            .name("uplink".to_string())
            .spawn(move || worker.run())
            .map_err(|error| error.to_string())?;
        Ok(Self {
            ticks,
            dropped,
            status,
            pin,
            offered: Mutex::new(HashSet::new()),
        })
    }

    /// Offers a tick without waiting. On `false`, the uplink dropped the tick and its metadata.
    /// The caller must offer that metadata again with the next tick.
    pub fn offer(&self, tick: Tick) -> bool {
        match self.ticks.try_send(tick) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) => {
                self.dropped.store(true, Ordering::Relaxed);
                false
            }
            Err(TrySendError::Disconnected(_)) => false,
        }
    }

    /// Offers a capture tick with any process metadata missing from the uplink. Mark metadata as
    /// delivered only when the uplink accepts the tick. After a drop, include it again with the
    /// next tick.
    pub fn offer_tick(
        &self,
        frame: Frame,
        live: Vec<ProcKey>,
        usage: Vec<(ProcKey, ProcUsage)>,
        meta: impl Fn(&ProcKey) -> Option<ProcMeta>,
    ) -> bool {
        let mut offered = self.offered.lock().unwrap_or_else(PoisonError::into_inner);
        let metas: Vec<ProcMeta> = live
            .iter()
            .filter(|key| !offered.contains(key))
            .filter_map(&meta)
            .collect();
        let keys: Vec<ProcKey> = metas.iter().map(|meta| meta.key).collect();
        let current: HashSet<ProcKey> = live.iter().copied().collect();
        offered.retain(|key| current.contains(key));
        let accepted = self.offer(Tick {
            frame,
            live,
            usage,
            metas,
        });
        if accepted {
            offered.extend(keys);
        }
        accepted
    }

    pub fn status(&self) -> Status {
        self.status
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Local pin for comparison with the one displayed on the host computer.
    pub fn pin(&self) -> Pin {
        self.pin
    }
}

fn stream_id() -> u64 {
    let mut bytes = [0u8; 8];
    let _ = ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut bytes);
    u64::from_le_bytes(bytes)
}

/// Values from a file of `key=value` lines.
fn fields(text: &str) -> HashMap<&str, &str> {
    text.lines()
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.trim(), value.trim()))
        .collect()
}

struct Target {
    hub: String,
    pin: Pin,
}

fn read_target(file: &Path) -> io::Result<Option<(Target, Option<[u8; 32]>)>> {
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let values = fields(&text);
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, format!("{}", file.display()));
    let hub = values.get("hub").ok_or_else(invalid)?.to_string();
    let pin = values
        .get("pin")
        .and_then(|pin| Pin::parse_hex(pin))
        .ok_or_else(invalid)?;
    let token = match values.get("token") {
        Some(token) => Some(parse_hex32(token).ok_or_else(invalid)?),
        None => None,
    };
    Ok(Some((Target { hub, pin }, token)))
}

/// Data the uplink retains for a baseline.
#[derive(Default)]
struct State {
    metas: HashMap<ProcKey, ProcMeta>,
    frames: VecDeque<Frame>,
    live: Vec<ProcKey>,
    usage: Vec<(ProcKey, ProcUsage)>,
}

impl State {
    fn absorb(&mut self, tick: Tick) {
        for meta in tick.metas {
            self.metas.insert(meta.key, meta);
        }
        let live: HashSet<ProcKey> = tick.live.iter().copied().collect();
        self.metas.retain(|key, _| live.contains(key));
        self.frames.push_back(tick.frame);
        while self.frames.len() > FRAMES {
            self.frames.pop_front();
        }
        self.live = tick.live;
        self.usage = tick.usage;
    }
}

/// Next step after a connection attempt.
enum Next {
    /// Fixed delay, for example while waiting for approval.
    Wait(Duration),
    /// Retry with increasing delays. A stable connection resets the delay.
    Retry { stable: bool },
}

/// How a connection ended.
enum Ended {
    /// The hub refused the connection.
    Refused(Reason, String),
    Failed(String),
}

impl From<io::Error> for Ended {
    fn from(error: io::Error) -> Self {
        Self::Failed(error.to_string())
    }
}

struct Worker {
    history: Option<HistorySource>,
    /// Counts queries and cancellations. Readers stop when their generation becomes stale.
    generation: Arc<AtomicU64>,
    /// Whether a reader is running. At most one may run at a time.
    reading: Arc<AtomicBool>,
    replies_to: SyncSender<(u64, Reply)>,
    replies: Receiver<(u64, Reply)>,
    /// Query whose reader starts when the previous reader stops.
    queued: Option<(u64, HistoryQuery)>,
    answering: Option<Answering>,
    dir: PathBuf,
    describe: Describe,
    share_commands: bool,
    identity: Identity,
    ticks: Receiver<Tick>,
    dropped: Arc<AtomicBool>,
    status: Arc<Mutex<Status>>,
    state: State,
    stream: u64,
}

impl Worker {
    fn status(&self) -> Status {
        self.status
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn set_status(&self, status: Status) {
        let mut current = self.status.lock().unwrap_or_else(PoisonError::into_inner);
        if *current != status {
            println!("uplink: {}", describe_status(&status));
            *current = status;
        }
    }

    /// Waits while continuing to collect ticks.
    fn idle(&mut self, duration: Duration) {
        let until = Instant::now() + duration;
        loop {
            let remaining = until.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return;
            }
            match self.ticks.recv_timeout(remaining) {
                Ok(tick) => self.state.absorb(tick),
                Err(RecvTimeoutError::Timeout) => return,
                // The runner is shutting down.
                Err(RecvTimeoutError::Disconnected) => std::thread::sleep(remaining),
            }
        }
    }

    fn run(&mut self) {
        let mut backoff = Duration::from_secs(1);
        loop {
            let wait = match self.attempt() {
                Next::Wait(wait) => {
                    backoff = Duration::from_secs(1);
                    wait
                }
                Next::Retry { stable } => {
                    if stable {
                        backoff = Duration::from_secs(1);
                    }
                    let wait = backoff;
                    backoff = (backoff * 2).min(BACKOFF_MAX);
                    wait
                }
            };
            self.idle(jitter(wait));
        }
    }

    /// Makes one attempt to redeem a pending invitation or otherwise connect.
    fn attempt(&mut self) -> Next {
        let invitation = self.dir.join("invitation.txt");
        match read_target(&invitation) {
            Ok(Some((target, Some(token)))) => {
                return Next::Wait(self.enroll(&invitation, &target, token));
            }
            Ok(Some((_, None))) | Err(_) => {
                let _ = std::fs::remove_file(&invitation);
                self.set_status(Status::Offline("invitation unreadable".to_string()));
                return Next::Wait(Duration::from_secs(5));
            }
            Ok(None) => {}
        }
        let target = match read_target(&self.dir.join("hub.txt")) {
            Ok(Some((target, _))) => target,
            Ok(None) => {
                self.set_status(Status::NotPaired);
                return Next::Wait(Duration::from_secs(5));
            }
            Err(error) => {
                self.set_status(Status::Offline(error.to_string()));
                return Next::Wait(Duration::from_secs(60));
            }
        };
        // Preserve known status across retries so the log shows only actual changes.
        let retrying = matches!(
            self.status(),
            Status::WaitingForConfirmation | Status::Offline(_)
        );
        if !retrying {
            self.set_status(Status::Connecting);
        }
        let started = Instant::now();
        let ended = self.session(&target);
        // Responses belong to the connection. Stop any active reader.
        self.cancel_history();
        let stable = started.elapsed() >= STABLE;
        match ended {
            Ok(()) => Next::Retry { stable },
            Err(Ended::Refused(Reason::Pending, _)) => {
                self.set_status(Status::WaitingForConfirmation);
                Next::Wait(PENDING)
            }
            Err(Ended::Refused(Reason::NotAdmitted, text)) => {
                self.set_status(Status::Offline(text));
                Next::Wait(NOT_ADMITTED)
            }
            Err(Ended::Refused(_, text) | Ended::Failed(text)) => {
                self.set_status(Status::Offline(text));
                Next::Retry { stable }
            }
        }
    }

    fn enroll(&mut self, file: &Path, target: &Target, token: [u8; 32]) -> Duration {
        self.set_status(Status::Pairing);
        let result = crate::tls::runner_config(target.pin, &self.identity)
            .map_err(Ended::Failed)
            .and_then(|config| Ok(RunnerChannel::connect(&target.hub, config)?))
            .and_then(|mut channel| {
                channel.send(&RunnerMessage {
                    body: Some(RunnerBody::Enroll(Enroll {
                        token: token.to_vec(),
                        name: self.describe.name.clone(),
                        os: self.describe.os.clone(),
                    })),
                })?;
                match channel.receive::<HubMessage>(4096, HANDSHAKE)? {
                    Some(HubMessage {
                        body: Some(HubBody::Enrolled(_)),
                    }) => Ok(()),
                    Some(HubMessage {
                        body: Some(HubBody::Refused(refused)),
                    }) => Err(Ended::Refused(
                        Reason::try_from(refused.reason).unwrap_or(Reason::Protocol),
                        refused.text,
                    )),
                    _ => Err(Ended::Failed("no answer".to_string())),
                }
            });
        match result {
            Ok(()) => {
                let text = format!("hub={}\npin={}\n", target.hub, target.pin.to_hex());
                let hub = self.dir.join("hub.txt");
                let temporary = self.dir.join("hub.new");
                let _ = std::fs::remove_file(&temporary);
                let saved = crate::keystore::write_private(&temporary, text.as_bytes())
                    .and_then(|()| std::fs::rename(&temporary, &hub));
                let _ = std::fs::remove_file(file);
                match saved {
                    Ok(()) => {
                        println!(
                            "uplink: paired; confirm this computer in the app, key {}",
                            self.identity.pin().short()
                        );
                        self.set_status(Status::WaitingForConfirmation);
                    }
                    Err(error) => self.set_status(Status::Offline(error.to_string())),
                }
                Duration::from_secs(1)
            }
            Err(Ended::Refused(_, text)) => {
                // Never retry a refused token.
                let _ = std::fs::remove_file(file);
                self.set_status(Status::Offline(format!("invitation refused: {text}")));
                Duration::from_secs(5)
            }
            Err(Ended::Failed(text)) => {
                // Keep the invitation for retry. If the hub was unreachable or its pin
                // mismatched, the runner never sent the token.
                self.set_status(Status::Offline(format!("pairing: {text}")));
                Duration::from_secs(5)
            }
        }
    }

    fn update(&self, seq: u64, baseline: bool, metas: Vec<ProcMeta>, frames: &[Frame]) -> Update {
        let metas: Vec<ProcMeta> = metas
            .into_iter()
            .map(|meta| {
                if self.share_commands {
                    meta
                } else {
                    ProcMeta {
                        command: None,
                        directory: None,
                        inherited: Default::default(),
                        ..meta
                    }
                }
            })
            .collect();
        encode_update(
            seq,
            baseline,
            &metas,
            frames,
            &self.state.live,
            &self.state.usage,
        )
    }

    /// Include all retained ticks in the baseline. If they exceed one message, send only the
    /// latest tick.
    fn baseline(&self, seq: u64) -> Result<Vec<u8>, String> {
        let metas: Vec<ProcMeta> = self.state.metas.values().cloned().collect();
        let frames: Vec<Frame> = self.state.frames.iter().cloned().collect();
        let message = |frames: &[Frame]| RunnerMessage {
            body: Some(RunnerBody::Update(self.update(
                seq,
                true,
                metas.clone(),
                frames,
            ))),
        };
        mon_wire::encode(&message(&frames))
            .or_else(|_| mon_wire::encode(&message(&frames[frames.len().saturating_sub(1)..])))
    }

    fn session(&mut self, target: &Target) -> Result<(), Ended> {
        let config =
            crate::tls::runner_config(target.pin, &self.identity).map_err(Ended::Failed)?;
        let mut channel = RunnerChannel::connect(&target.hub, config)?;
        channel.send(&RunnerMessage {
            body: Some(RunnerBody::Hello(Hello {
                protocol: mon_wire::PROTOCOL,
                version: self.describe.version.clone(),
                name: self.describe.name.clone(),
                os: self.describe.os.clone(),
                boot_id: self.describe.boot_id.clone(),
                stream: self.stream,
                capabilities: self.describe.capabilities.clone(),
                platform: self.describe.platform.clone(),
                cpu_name: self.describe.cpu_name.clone(),
                // Older hubs recognize only one name.
                gpu_name: self.describe.gpu_names.first().cloned(),
                gpu_names: self.describe.gpu_names.clone(),
            })),
        })?;
        // With TLS 1.3, the runner first sees a device rejection here, after connecting.
        match channel.receive::<HubMessage>(4096, HANDSHAKE)? {
            Some(HubMessage {
                body: Some(HubBody::Welcome(_)),
            }) => {}
            Some(HubMessage {
                body: Some(HubBody::Refused(refused)),
            }) => {
                return Err(Ended::Refused(
                    Reason::try_from(refused.reason).unwrap_or(Reason::Protocol),
                    refused.text,
                ));
            }
            _ => return Err(Ended::Failed("no welcome".to_string())),
        }
        self.set_status(Status::Connected);
        let mut seq = 0u64;
        let mut want_baseline = true;
        let mut sent: HashSet<ProcKey> = HashSet::new();
        let mut last_time = 0u64;
        loop {
            if self.dropped.swap(false, Ordering::Relaxed) {
                want_baseline = true;
            }
            if !self.state.frames.is_empty() {
                let bytes = if want_baseline {
                    sent = self.state.live.iter().copied().collect();
                    self.baseline(seq).map_err(Ended::Failed)?
                } else {
                    let metas: Vec<ProcMeta> = self
                        .state
                        .live
                        .iter()
                        .filter(|key| !sent.contains(key))
                        .filter_map(|key| self.state.metas.get(key).cloned())
                        .collect();
                    sent.extend(metas.iter().map(|meta| meta.key));
                    let live: HashSet<&ProcKey> = self.state.live.iter().collect();
                    sent.retain(|key| live.contains(key));
                    let frames: Vec<Frame> = self
                        .state
                        .frames
                        .iter()
                        .filter(|frame| frame.time_ms > last_time)
                        .cloned()
                        .collect();
                    mon_wire::encode(&RunnerMessage {
                        body: Some(RunnerBody::Update(self.update(seq, false, metas, &frames))),
                    })
                    .map_err(Ended::Failed)?
                };
                channel.send_raw(&bytes)?;
                last_time = self.state.frames.back().map_or(0, |frame| frame.time_ms);
                want_baseline = false;
                seq += 1;
            }
            // Listen for hub messages while waiting for the next tick. Shorten the wait during a
            // response.
            let wait = if self.answering.is_some() {
                Duration::from_millis(20)
            } else {
                Duration::from_secs(5)
            };
            match self.ticks.recv_timeout(wait) {
                Ok(tick) => self.state.absorb(tick),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
            }
            self.pump_history(&mut channel)?;
            while let Some(message) =
                channel.receive::<HubMessage>(4096, Duration::from_millis(1))?
            {
                match message.body {
                    Some(HubBody::Resync(_)) => want_baseline = true,
                    Some(HubBody::History(query)) => self.ask(&mut channel, &query)?,
                    Some(HubBody::Refused(refused)) => {
                        return Err(Ended::Refused(
                            Reason::try_from(refused.reason).unwrap_or(Reason::Protocol),
                            refused.text,
                        ));
                    }
                    _ => return Err(Ended::Failed("unexpected message".to_string())),
                }
            }
        }
    }
}

impl Worker {
    /// Cancels the current response and any queued query. The reader stops at its next check.
    fn cancel_history(&mut self) {
        self.generation.fetch_add(1, Ordering::Relaxed);
        self.answering = None;
        self.queued = None;
    }

    /// Accepts a history query, replacing the current one. If it cannot be answered, send the
    /// reason immediately.
    fn ask(&mut self, channel: &mut RunnerChannel, query: &HistoryQuery) -> Result<(), Ended> {
        self.cancel_history();
        let overview = query.kind == HistoryKind::Overview as i32;
        let span = if overview {
            OVERVIEW_SPAN_MS
        } else {
            PERIOD_SPAN_MS
        };
        let refusal = if query.to_ms <= query.from_ms || query.to_ms - query.from_ms > span {
            Some("period not accepted")
        } else if HistoryKind::try_from(query.kind).is_err() {
            Some("unknown kind of query")
        } else if self.history.is_none() {
            Some("not recorded on this computer")
        } else {
            None
        };
        if let Some(note) = refusal {
            return send_part(
                channel,
                &HistoryChunk {
                    id: query.id,
                    last: true,
                    note: note.to_string(),
                    ..HistoryChunk::default()
                },
            )
            .map(drop);
        }
        let generation = self.generation.load(Ordering::Relaxed);
        self.answering = Some(Answering {
            id: query.id,
            generation,
            packer: None,
            sent: 0,
            oversized: false,
            notes: Vec::new(),
        });
        self.queued = Some((generation, query.clone()));
        Ok(())
    }

    /// Starts a queued reader once the previous one stops and sends available data. Limit time
    /// per call to keep live updates flowing.
    fn pump_history(&mut self, channel: &mut RunnerChannel) -> Result<(), Ended> {
        if self.queued.is_some() && !self.reading.load(Ordering::Acquire) {
            self.start_reader(channel)?;
        }
        let until = Instant::now() + Duration::from_millis(200);
        while Instant::now() < until {
            let Ok((generation, reply)) = self.replies.try_recv() else {
                break;
            };
            if self
                .answering
                .as_ref()
                .is_none_or(|answering| answering.generation != generation)
            {
                continue;
            }
            match reply {
                Reply::Chunk(chunk) => self.absorb(channel, chunk)?,
                Reply::Done => self.finish(channel)?,
            }
        }
        Ok(())
    }

    fn start_reader(&mut self, channel: &mut RunnerChannel) -> Result<(), Ended> {
        let (Some((generation, query)), Some(history)) = (self.queued.take(), self.history.clone())
        else {
            return Ok(());
        };
        let answer = Answer {
            generation,
            current: Arc::clone(&self.generation),
            sender: self.replies_to.clone(),
        };
        if !answer.wanted() {
            return Ok(());
        }
        let reading = Arc::clone(&self.reading);
        reading.store(true, Ordering::Release);
        let overview = query.kind == HistoryKind::Overview as i32;
        let spawned = std::thread::Builder::new()
            .name("uplink-history".to_string())
            .spawn(move || {
                // Allow the next reader to start even if the previous one panicked.
                struct Reading(Arc<AtomicBool>);
                impl Drop for Reading {
                    fn drop(&mut self) {
                        self.0.store(false, Ordering::Release);
                    }
                }
                let _reading = Reading(reading);
                history(query.from_ms, query.to_ms, overview, &answer);
                answer.deliver(Reply::Done);
            });
        if spawned.is_err() {
            self.reading.store(false, Ordering::Release);
            self.answering = None;
            send_part(
                channel,
                &HistoryChunk {
                    id: query.id,
                    last: true,
                    note: "the recording could not be read".to_string(),
                    ..HistoryChunk::default()
                },
            )?;
        }
        Ok(())
    }

    /// Packs a chunk from the reader and sends any full parts.
    fn absorb(&mut self, channel: &mut RunnerChannel, chunk: HistoryChunk) -> Result<(), Ended> {
        let Some(mut answering) = self.answering.take() else {
            return Ok(());
        };
        if !chunk.note.is_empty() {
            answering.notes.push(chunk.note);
        }
        let mut ready = Vec::new();
        let same_boot = answering
            .packer
            .as_ref()
            .is_some_and(|packer| packer.empty.boot_id == chunk.boot_id);
        if !same_boot || !chunk.buckets.is_empty() {
            if let Some(packer) = answering.packer.take() {
                packer.finish(&mut ready);
            }
            answering.packer = Some(Packer::new(answering.id, chunk.boot_id, chunk.buckets));
        }
        let packer = answering.packer.as_mut().expect("Packer gesetzt");
        for meta in chunk.metas {
            let meta = if self.share_commands {
                meta
            } else {
                ProcMeta {
                    command: None,
                    directory: None,
                    inherited: Default::default(),
                    ..meta
                }
            };
            answering.oversized |= !packer.push(Entry::Meta(meta), &mut ready);
        }
        for frame in chunk.frames {
            answering.oversized |= !packer.push(Entry::Frame(Box::new(frame)), &mut ready);
        }
        for part in ready {
            if !self.send_counted(channel, &mut answering, part)? {
                return Ok(());
            }
        }
        self.answering = Some(answering);
        Ok(())
    }

    /// The reader has finished. Send the final part with all notes.
    fn finish(&mut self, channel: &mut RunnerChannel) -> Result<(), Ended> {
        let Some(mut answering) = self.answering.take() else {
            return Ok(());
        };
        let mut ready = Vec::new();
        if let Some(packer) = answering.packer.take() {
            packer.finish(&mut ready);
        }
        let mut last = ready.pop().unwrap_or_else(|| HistoryChunk {
            id: answering.id,
            ..HistoryChunk::default()
        });
        for part in ready {
            if !self.send_counted(channel, &mut answering, part)? {
                return Ok(());
            }
        }
        if answering.oversized {
            answering
                .notes
                .push("some entries were too large to send".to_string());
        }
        if answering.sent == 0 && last.frames.is_empty() && last.buckets.is_empty() {
            answering
                .notes
                .push("nothing recorded in this period".to_string());
        }
        last.last = true;
        last.note = answering.notes.join("; ");
        self.send_counted(channel, &mut answering, last)?;
        Ok(())
    }

    /// Sends a part within the [`ANSWER_BYTES`] response limit. Otherwise send a final notice,
    /// stop the reader and return `false`.
    fn send_counted(
        &mut self,
        channel: &mut RunnerChannel,
        answering: &mut Answering,
        part: HistoryChunk,
    ) -> Result<bool, Ended> {
        let bytes = encoded_part(&part)?;
        if answering.sent + bytes.len() > ANSWER_BYTES {
            self.cancel_history();
            send_part(
                channel,
                &HistoryChunk {
                    id: answering.id,
                    boot_id: part.boot_id,
                    last: true,
                    note: "answer cut at 8 MiB".to_string(),
                    ..HistoryChunk::default()
                },
            )?;
            return Ok(false);
        }
        answering.sent += bytes.len();
        channel.send_raw(&bytes)?;
        Ok(true)
    }
}

fn encoded_part(part: &HistoryChunk) -> Result<Vec<u8>, Ended> {
    mon_wire::encode(&RunnerMessage {
        body: Some(RunnerBody::History(encode_history(part))),
    })
    .map_err(Ended::Failed)
}

fn send_part(channel: &mut RunnerChannel, part: &HistoryChunk) -> Result<usize, Ended> {
    let bytes = encoded_part(part)?;
    channel.send_raw(&bytes)?;
    Ok(bytes.len())
}

/// One response item to pack into a part.
enum Entry {
    Meta(ProcMeta),
    Frame(Box<Frame>),
}

/// Packs a response for a single boot. Each encoded part must fit within [`PART_BYTES`] (1 MiB
/// per message). Decoded parts must fit within [`PART_FOOTPRINT`], which the hub charges against
/// its per-connection budget.
struct Packer {
    empty: HistoryChunk,
    part: HistoryChunk,
    base: (usize, usize),
    size: (usize, usize),
}

/// Encoded size and decoded memory footprint of a part.
fn measure(chunk: &HistoryChunk) -> (usize, usize) {
    (
        prost::Message::encoded_len(&encode_history(chunk)),
        history_footprint(chunk),
    )
}

impl Packer {
    fn new(id: u64, boot_id: String, buckets: Vec<mon_wire::convert::HistoryBucket>) -> Self {
        let empty = HistoryChunk {
            id,
            boot_id,
            ..HistoryChunk::default()
        };
        let part = HistoryChunk {
            buckets,
            ..empty.clone()
        };
        Self {
            base: measure(&empty),
            size: measure(&part),
            empty,
            part,
        }
    }

    /// Adds an item, starting a new part if needed. If the item alone exceeds the limit, skip it
    /// and return `false`.
    fn push(&mut self, entry: Entry, parts: &mut Vec<HistoryChunk>) -> bool {
        // Each item increases the size of a repeated field by exactly its own contribution.
        let mut single = self.empty.clone();
        match entry {
            Entry::Meta(meta) => single.metas.push(meta),
            Entry::Frame(frame) => single.frames.push(*frame),
        }
        let (bytes, footprint) = measure(&single);
        let cost = (bytes - self.base.0, footprint - self.base.1);
        if bytes > PART_BYTES || footprint > PART_FOOTPRINT {
            return false;
        }
        let full = self.part.metas.len() >= PART_METAS
            || self.part.frames.len() >= FRAMES_PER_PART
            || self.size.0 + cost.0 > PART_BYTES
            || self.size.1 + cost.1 > PART_FOOTPRINT;
        if full {
            parts.push(std::mem::replace(&mut self.part, self.empty.clone()));
            self.size = self.base;
        }
        self.part.metas.append(&mut single.metas);
        self.part.frames.append(&mut single.frames);
        self.size = (self.size.0 + cost.0, self.size.1 + cost.1);
        true
    }

    fn finish(self, parts: &mut Vec<HistoryChunk>) {
        let part = self.part;
        if !part.metas.is_empty() || !part.frames.is_empty() || !part.buckets.is_empty() {
            parts.push(part);
        }
    }
}

fn describe_status(status: &Status) -> String {
    match status {
        Status::NotPaired => "not paired".to_string(),
        Status::Pairing => "pairing".to_string(),
        Status::WaitingForConfirmation => "waiting for confirmation in the app".to_string(),
        Status::Connecting => "connecting".to_string(),
        Status::Connected => "connected".to_string(),
        Status::Offline(reason) => format!("offline: {reason}"),
    }
}

/// Vary the delay by ±20% to keep runners from reconnecting in sync.
fn jitter(wait: Duration) -> Duration {
    let mut byte = [0u8; 1];
    let _ = ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut byte);
    let factor = 0.8 + f64::from(byte[0]) / 255.0 * 0.4;
    wait.mul_f64(factor)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uplink(capacity: usize) -> (Uplink, Receiver<Tick>) {
        let (ticks, receiver) = sync_channel(capacity);
        (
            Uplink {
                ticks,
                dropped: Arc::new(AtomicBool::new(false)),
                status: Arc::new(Mutex::new(Status::NotPaired)),
                pin: Pin([0; 32]),
                offered: Mutex::new(HashSet::new()),
            },
            receiver,
        )
    }

    #[test]
    fn names_from_a_dropped_tick_come_with_the_next_one() {
        let (uplink, receiver) = uplink(1);
        let key = ProcKey {
            pid: 9,
            start_time: 1,
        };
        let meta = |key: &ProcKey| {
            Some(ProcMeta {
                key: *key,
                parent: None,
                parent_pid: 0,
                name: "new-process".to_string(),
                session: 0,
                command: None,
                directory: None,
                inherited: Default::default(),
            })
        };
        assert!(uplink.offer_tick(Frame::default(), Vec::new(), Vec::new(), meta));
        // The full queue drops the tick along with the new name.
        assert!(!uplink.offer_tick(Frame::default(), vec![key], Vec::new(), meta));
        assert!(uplink.dropped.load(Ordering::Relaxed));
        let mut state = State::default();
        state.absorb(receiver.recv().unwrap());
        assert!(uplink.offer_tick(Frame::default(), vec![key], Vec::new(), meta));
        state.absorb(receiver.recv().unwrap());
        assert_eq!(state.metas[&key].name, "new-process");
        // Do not resend it after delivery.
        assert!(uplink.offer_tick(Frame::default(), vec![key], Vec::new(), meta));
        assert!(receiver.recv().unwrap().metas.is_empty());
    }
}
