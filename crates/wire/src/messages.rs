//! Version 1 messages. Keep field numbers permanent and give each new field a fresh number. Make
//! additions optional so old and new peers can read each other's messages. An absent optional value
//! is unknown. Zero is a distinct value.

/// Process identity combines the PID and start time in the runner's native units.
#[derive(Clone, Copy, PartialEq, Eq, Hash, prost::Message)]
pub struct Key {
    #[prost(uint32, tag = "1")]
    pub pid: u32,
    #[prost(uint64, tag = "2")]
    pub start_time: u64,
}

/// Session of a coding agent.
#[derive(Clone, PartialEq, prost::Message)]
pub struct AgentSession {
    #[prost(string, tag = "1")]
    pub agent: String,
    #[prost(string, tag = "2")]
    pub id: String,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct Meta {
    #[prost(message, optional, tag = "1")]
    pub key: Option<Key>,
    #[prost(message, optional, tag = "2")]
    pub parent: Option<Key>,
    #[prost(uint32, tag = "3")]
    pub parent_pid: u32,
    #[prost(string, tag = "4")]
    pub name: String,
    #[prost(uint32, tag = "5")]
    pub session: u32,
    /// Only when the runner owner has enabled sharing.
    #[prost(string, optional, tag = "6")]
    pub command: Option<String>,
    #[prost(string, optional, tag = "7")]
    pub directory: Option<String>,
    /// Agent sessions from the inherited environment, under the same condition.
    #[prost(message, repeated, tag = "8")]
    pub agent_sessions: Vec<AgentSession>,
    /// The process hides its environment, so missing sessions prove nothing.
    #[prost(bool, tag = "9")]
    pub partial_environment: bool,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct Usage {
    #[prost(message, optional, tag = "1")]
    pub key: Option<Key>,
    #[prost(float, tag = "2")]
    pub cpu_percent: f32,
    #[prost(float, tag = "3")]
    pub read_bytes_per_s: f32,
    #[prost(float, tag = "4")]
    pub write_bytes_per_s: f32,
    #[prost(float, tag = "5")]
    pub hard_faults_per_s: f32,
    #[prost(uint64, tag = "6")]
    pub private_bytes: u64,
    #[prost(uint64, tag = "7")]
    pub private_working_set: u64,
    #[prost(uint32, tag = "8")]
    pub ready_threads: u32,
    #[prost(uint32, tag = "9")]
    pub threads: u32,
    #[prost(float, tag = "10")]
    pub gpu_percent: f32,
    #[prost(uint64, tag = "11")]
    pub gpu_memory_bytes: u64,
    #[prost(float, tag = "12")]
    pub net_received_per_s: f32,
    #[prost(float, tag = "13")]
    pub net_sent_per_s: f32,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct Disk {
    /// Display label, the drive letter on Windows.
    #[prost(string, tag = "1")]
    pub label: String,
    #[prost(float, tag = "2")]
    pub latency_ms: f32,
    #[prost(float, tag = "3")]
    pub queue: f32,
    #[prost(float, tag = "4")]
    pub transfers_per_s: f32,
    #[prost(float, tag = "5")]
    pub read_per_s: f32,
    #[prost(float, tag = "6")]
    pub write_per_s: f32,
    /// Absent when a disk has no single filesystem.
    #[prost(float, optional, tag = "7")]
    pub free_percent: Option<f32>,
    #[prost(float, tag = "8")]
    pub busy_percent: f32,
}

/// Fan reading.
#[derive(Clone, PartialEq, prost::Message)]
pub struct Fan {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(float, tag = "2")]
    pub rpm: f32,
    #[prost(float, optional, tag = "3")]
    pub percent: Option<f32>,
}

/// Temperatures, power and fan readings. Missing values indicate unavailable measurements.
#[derive(Clone, PartialEq, prost::Message)]
pub struct Sensors {
    #[prost(float, optional, tag = "1")]
    pub cpu_c: Option<f32>,
    #[prost(float, repeated, tag = "2")]
    pub ccd_c: Vec<f32>,
    #[prost(float, optional, tag = "3")]
    pub cpu_power_w: Option<f32>,
    #[prost(float, optional, tag = "4")]
    pub board_c: Option<f32>,
    #[prost(message, repeated, tag = "5")]
    pub fans: Vec<Fan>,
}

/// A single GPU.
#[derive(Clone, PartialEq, prost::Message)]
pub struct Gpu {
    #[prost(float, optional, tag = "1")]
    pub utilization_percent: Option<f32>,
    #[prost(float, optional, tag = "2")]
    pub temperature_c: Option<f32>,
    #[prost(float, optional, tag = "3")]
    pub fan_percent: Option<f32>,
    #[prost(float, optional, tag = "4")]
    pub power_w: Option<f32>,
    #[prost(uint64, optional, tag = "5")]
    pub memory_used_bytes: Option<u64>,
    #[prost(uint64, optional, tag = "6")]
    pub memory_total_bytes: Option<u64>,
    /// Shared system memory in use. Older runners omit it.
    #[prost(uint64, optional, tag = "7")]
    pub shared_used_bytes: Option<u64>,
}

/// System metrics. Runners do not yet measure response times.
#[derive(Clone, PartialEq, prost::Message)]
pub struct System {
    #[prost(float, tag = "1")]
    pub cpu_percent: f32,
    #[prost(float, repeated, tag = "2")]
    pub cpu_cores: Vec<f32>,
    #[prost(float, tag = "3")]
    pub cpu_mhz: f32,
    #[prost(float, tag = "4")]
    pub cpu_limit_percent: f32,
    #[prost(float, optional, tag = "5")]
    pub thermal_zone_c: Option<f32>,
    #[prost(float, tag = "6")]
    pub dpc_percent: f32,
    #[prost(float, tag = "7")]
    pub interrupt_percent: f32,
    #[prost(uint32, tag = "8")]
    pub logical_cpus: u32,
    #[prost(uint32, tag = "9")]
    pub ready_threads: u32,
    #[prost(uint64, tag = "10")]
    pub memory_available_bytes: u64,
    #[prost(uint64, tag = "11")]
    pub memory_total_bytes: u64,
    #[prost(uint64, tag = "12")]
    pub commit_used_bytes: u64,
    #[prost(uint64, tag = "13")]
    pub commit_limit_bytes: u64,
    #[prost(float, tag = "14")]
    pub pages_in_per_s: f32,
    #[prost(float, tag = "15")]
    pub pages_out_per_s: f32,
    #[prost(float, tag = "16")]
    pub net_down_per_s: f32,
    #[prost(float, tag = "17")]
    pub net_up_per_s: f32,
    #[prost(message, repeated, tag = "18")]
    pub disks: Vec<Disk>,
    #[prost(float, tag = "19")]
    pub process_starts_per_s: f32,
    #[prost(bool, tag = "20")]
    pub starts_exact: bool,
    #[prost(uint32, tag = "21")]
    pub events_lost: u32,
    /// Absent when the runner has no sensors.
    #[prost(message, optional, tag = "22")]
    pub sensors: Option<Sensors>,
    /// Primary GPU for peers that support only one. Absent when no GPU is measured.
    #[prost(message, optional, tag = "23")]
    pub gpu: Option<Gpu>,
    /// All GPUs indexed as in `Hello.gpu_names`. For older runners this list is empty, so use
    /// `gpu`.
    #[prost(message, repeated, tag = "24")]
    pub gpus: Vec<Gpu>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct Churn {
    #[prost(message, optional, tag = "1")]
    pub parent: Option<Key>,
    #[prost(string, tag = "2")]
    pub name: String,
    #[prost(uint32, tag = "3")]
    pub count: u32,
    #[prost(float, tag = "4")]
    pub cpu_percent: f32,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct Frame {
    #[prost(uint64, tag = "1")]
    pub time_ms: u64,
    #[prost(float, tag = "2")]
    pub interval_s: f32,
    #[prost(message, optional, tag = "3")]
    pub system: Option<System>,
    /// Only processes with significant activity.
    #[prost(message, repeated, tag = "4")]
    pub usage: Vec<Usage>,
    #[prost(message, repeated, tag = "5")]
    pub churn: Vec<Churn>,
}

/// State after a tick. A baseline replaces all previous state and includes metadata for every live
/// process. Subsequent updates send only new metadata.
#[derive(Clone, PartialEq, prost::Message)]
pub struct Update {
    /// Consecutive within each connection. A gap indicates missing ticks.
    #[prost(uint64, tag = "1")]
    pub seq: u64,
    #[prost(bool, tag = "2")]
    pub baseline: bool,
    #[prost(message, repeated, tag = "3")]
    pub metas: Vec<Meta>,
    #[prost(message, repeated, tag = "4")]
    pub frames: Vec<Frame>,
    #[prost(message, repeated, tag = "5")]
    pub live: Vec<Key>,
    /// Resource usage for all live processes.
    #[prost(message, repeated, tag = "6")]
    pub usage: Vec<Usage>,
}

/// Redeem an invitation only on a connection whose hub key matches the invitation's pinned
/// fingerprint. The TLS handshake establishes the device key.
#[derive(Clone, PartialEq, prost::Message)]
pub struct Enroll {
    #[prost(bytes = "vec", tag = "1")]
    pub token: Vec<u8>,
    #[prost(string, tag = "2")]
    pub name: String,
    #[prost(string, tag = "3")]
    pub os: String,
}

/// First message on an approved connection.
#[derive(Clone, PartialEq, prost::Message)]
pub struct Hello {
    #[prost(uint32, tag = "1")]
    pub protocol: u32,
    #[prost(string, tag = "2")]
    pub version: String,
    #[prost(string, tag = "3")]
    pub name: String,
    #[prost(string, tag = "4")]
    pub os: String,
    /// Boot ID. A change separates process identities and history across boots.
    #[prost(string, tag = "5")]
    pub boot_id: String,
    /// Changes each time the runner starts.
    #[prost(uint64, tag = "6")]
    pub stream: u64,
    /// Measured capabilities. An omitted capability indicates no measurement.
    #[prost(string, repeated, tag = "7")]
    pub capabilities: Vec<String>,
    /// OS identifier (`linux` or `windows`). Unknown if absent.
    #[prost(string, tag = "8")]
    pub platform: String,
    /// CPU model, if known.
    #[prost(string, optional, tag = "9")]
    pub cpu_name: Option<String>,
    /// First GPU's name for peers that support only one. Absent when no GPU is measured.
    #[prost(string, optional, tag = "10")]
    pub gpu_name: Option<String>,
    /// All GPU names indexed as in `System.gpus`. Older runners leave this list empty.
    #[prost(string, repeated, tag = "11")]
    pub gpu_names: Vec<String>,
}

/// One minute of overview data with averages for available measurements.
#[derive(Clone, PartialEq, prost::Message)]
pub struct Bucket {
    #[prost(uint64, tag = "1")]
    pub time_ms: u64,
    #[prost(float, optional, tag = "2")]
    pub cpu_percent: Option<f32>,
    #[prost(float, optional, tag = "3")]
    pub memory_percent: Option<f32>,
}

/// One chunk of a history response covering exactly one boot. A response can span multiple chunks.
/// The final chunk sets `last`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct HistoryPart {
    #[prost(uint64, tag = "1")]
    pub id: u64,
    #[prost(string, tag = "2")]
    pub boot_id: String,
    #[prost(message, repeated, tag = "3")]
    pub frames: Vec<Frame>,
    #[prost(message, repeated, tag = "4")]
    pub metas: Vec<Meta>,
    #[prost(message, repeated, tag = "5")]
    pub buckets: Vec<Bucket>,
    #[prost(bool, tag = "6")]
    pub last: bool,
    /// Reason for missing data, e.g. “not recorded” or “truncated”.
    #[prost(string, tag = "7")]
    pub note: String,
}

#[derive(Clone, PartialEq, prost::Oneof)]
pub enum RunnerBody {
    #[prost(message, tag = "1")]
    Enroll(Enroll),
    #[prost(message, tag = "2")]
    Hello(Hello),
    #[prost(message, tag = "3")]
    Update(Update),
    #[prost(message, tag = "4")]
    History(HistoryPart),
}

/// Messages from runner to hub.
#[derive(Clone, PartialEq, prost::Message)]
pub struct RunnerMessage {
    #[prost(oneof = "RunnerBody", tags = "1, 2, 3, 4")]
    pub body: Option<RunnerBody>,
}

/// Invitation redeemed. Data transfer requires the owner's confirmation of the device.
#[derive(Clone, PartialEq, prost::Message)]
pub struct Enrolled {}

/// Approved. Updates may follow.
#[derive(Clone, PartialEq, prost::Message)]
pub struct Welcome {
    #[prost(uint32, tag = "1")]
    pub protocol: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum Reason {
    /// Device unknown or access revoked. Pair again.
    NotAdmitted = 0,
    /// Awaiting confirmation on the host computer.
    Pending = 1,
    /// Invitation unknown, already redeemed or expired.
    Invitation = 2,
    /// Message violates the protocol.
    Protocol = 3,
    /// Too many connections. Retry later.
    Busy = 4,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct Refused {
    #[prost(enumeration = "Reason", tag = "1")]
    pub reason: i32,
    #[prost(string, tag = "2")]
    pub text: String,
}

/// The hub dropped data and needs a baseline next.
#[derive(Clone, PartialEq, prost::Message)]
pub struct Resync {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum HistoryKind {
    /// One-minute overview values for up to one day.
    Overview = 0,
    /// All ticks and process metadata for a short interval.
    Period = 1,
}

/// Read-only query of the runner's recordings. A new query replaces any in progress.
#[derive(Clone, PartialEq, prost::Message)]
pub struct HistoryQuery {
    #[prost(uint64, tag = "1")]
    pub id: u64,
    #[prost(uint64, tag = "2")]
    pub from_ms: u64,
    #[prost(uint64, tag = "3")]
    pub to_ms: u64,
    #[prost(enumeration = "HistoryKind", tag = "4")]
    pub kind: i32,
}

#[derive(Clone, PartialEq, prost::Oneof)]
pub enum HubBody {
    #[prost(message, tag = "1")]
    Enrolled(Enrolled),
    #[prost(message, tag = "2")]
    Welcome(Welcome),
    #[prost(message, tag = "3")]
    Refused(Refused),
    #[prost(message, tag = "4")]
    Resync(Resync),
    #[prost(message, tag = "5")]
    History(HistoryQuery),
}

/// Messages from hub to runner.
#[derive(Clone, PartialEq, prost::Message)]
pub struct HubMessage {
    #[prost(oneof = "HubBody", tags = "1, 2, 3, 4, 5")]
    pub body: Option<HubBody>,
}
