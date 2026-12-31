//! Messages between the app (host) and an extension use a little-endian u32 length prefix
//! followed by a postcard payload. Both ship in the same release. Contract major versions must
//! match. The minor version indicates optional capabilities.

use std::io::{self, Read, Write};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// Version 2 supports all graphics adapters ([`SourceDescription::gpu_names`] and a GPU list per
/// frame). Version 3 adds the agent session to process metadata. A new field layout breaks
/// compatibility with the old postcard encoding, so the contract requires a new major version.
pub const CONTRACT_MAJOR: u16 = 3;
/// Minor version 1 adds remote pairing ([`RemoteRequest`], [`RemoteState`]). Minor version 2 adds
/// agent sessions ([`AgentWatch`], [`AgentReport`]).
pub const CONTRACT_MINOR: u16 = 2;
/// Message size limit, checked before allocation.
pub const MAX_MESSAGE: usize = 1024 * 1024;
/// Maximum simultaneous sources per extension. Extensions choose their own numbers and should
/// keep them stable because the app derives source identities from them.
pub const MAX_SOURCES: u32 = 8;
/// Environment variable the host sets to the extension's data directory.
pub const DATA_DIR: &str = "MON_PLUGIN_DATA";
/// Maximum devices in a [`RemoteState`].
pub const MAX_DEVICES: usize = 32;
/// Maximum agent processes in an [`AgentWatch`] and tasks in an [`AgentReport`].
pub const MAX_AGENTS: usize = 64;
/// Maximum running calls per [`AgentTask`].
pub const MAX_CALLS: usize = 16;

/// Messages from the host to the extension.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ToPlugin {
    Hello {
        major: u16,
        minor: u16,
    },
    /// Requests a heartbeat. The reply carries the same ID.
    Health {
        id: u64,
    },
    /// Requests a graceful exit. The host terminates the process after a short grace period.
    Shutdown,
    /// Only for extensions with `network.listen`.
    Remote(RemoteRequest),
    /// Only for extensions with `agents.sessions`. Replaces the previous list.
    Agents(AgentWatch),
}

/// Agents running on this computer whose sessions the extension should follow.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentWatch {
    pub processes: Vec<AgentProcess>,
    /// Settings folders of agents seen in the command lines of their programs, in addition to the
    /// default folders.
    pub folders: Vec<String>,
}

/// A running agent process.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentProcess {
    /// `claude` or `codex`.
    pub agent: String,
    pub pid: u32,
    /// Start time as in [`mon_model::ProcKey`]. Distinguishes reused PIDs.
    pub start_time: u64,
    /// Sessions known from the process environment. One process can serve several.
    pub sessions: Vec<String>,
}

/// What the watched agents are working on. Replaces the previous report.
///
/// The texts come from local session files. They stay in the app's memory and must not enter
/// recordings, reports or connections to other computers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentReport {
    pub tasks: Vec<AgentTask>,
}

/// One agent session. Every text is optional because the file formats are internal to the agents.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentTask {
    pub agent: String,
    pub pid: u32,
    pub start_time: u64,
    pub session: String,
    pub title: Option<String>,
    pub state: AgentState,
    /// Start of the current state in milliseconds since the Unix epoch.
    pub since_ms: Option<u64>,
    /// Latest request to the agent.
    pub request: Option<String>,
    /// Latest statement by the agent.
    pub statement: Option<String>,
    /// Calls without a result yet, oldest first.
    pub calls: Vec<AgentCall>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentState {
    /// The session files do not say.
    #[default]
    Unknown,
    Working,
    /// Needs an answer or a permission to go on.
    Waiting,
    /// Finished its turn and waits for the next request.
    Idle,
}

/// A tool call in progress.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentCall {
    pub tool: String,
    /// Description given by the agent.
    pub purpose: Option<String>,
    pub command: Option<String>,
    pub started_ms: Option<u64>,
    /// The agent continues while this call runs.
    pub background: bool,
}

/// Actions the owner can initiate in the app for remote computers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RemoteRequest {
    /// Creates an invitation.
    Invite,
    /// Cancels pending invitations.
    CancelInvitations,
    /// Approves or rejects a pending device.
    Confirm { device: u32, accept: bool },
    /// Revokes access and closes the connection.
    Revoke { device: u32 },
    /// Reads a connected computer's recording as minute summaries (`overview`) or every tick in a
    /// short interval. A new query for the same computer replaces the current one.
    History {
        device: u32,
        id: u64,
        from_ms: u64,
        to_ms: u64,
        overview: bool,
    },
}

/// One minute of overview data.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Minute {
    pub time_ms: u64,
    pub cpu_percent: Option<f32>,
    pub memory_percent: Option<f32>,
}

/// Part of a history response covering a single boot.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct HistoryAnswer {
    pub source: u32,
    pub id: u64,
    /// Boot identifier as in [`SourceDescription::boot`].
    pub boot: u64,
    pub frames: Vec<mon_model::Frame>,
    pub metas: Vec<mon_model::ProcMeta>,
    pub minutes: Vec<Minute>,
    /// Whether this is the final part of the response.
    pub last: bool,
    /// Reason for missing data, such as a gap in recording, an offline device or a truncated
    /// response.
    pub note: String,
}

/// Maximum minute summaries per response.
pub const MAX_MINUTES: usize = 1500;

/// A device as seen by the extension.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteDevice {
    /// Also the device's source number.
    pub id: u32,
    pub name: String,
    pub os: String,
    /// Short key fingerprint to compare with the runner's display.
    pub key: String,
    /// Awaiting approval.
    pub pending: bool,
    pub connected: bool,
    /// Last authorized connection in milliseconds since the Unix epoch.
    pub seen_ms: u64,
}

/// Full connection state sent after each change.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteState {
    /// Address for incoming connections.
    pub listening: Option<String>,
    pub error: Option<String>,
    /// Pending invitation text. Keep it secret and transfer it only to the runner.
    pub invitation: Option<String>,
    /// Expiration time in milliseconds since the Unix epoch.
    pub invitation_until_ms: u64,
    pub devices: Vec<RemoteDevice>,
}

/// A computer reported by an extension. Its index is local to the extension. The app assigns the
/// source identity.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SourceDescription {
    pub index: u32,
    pub name: String,
    pub os: String,
    pub boot: u64,
    /// Metrics collected, named as in `Capabilities`. An omitted capability indicates an
    /// unmeasured metric.
    pub capabilities: Vec<String>,
    /// OS identifier (`windows` or `linux`), empty if unknown. Determines how processes are
    /// classified as system or application processes.
    pub platform: String,
    /// CPU model, if known.
    pub cpu_name: Option<String>,
    /// Names of sampled graphics adapters, indexed in the same order as GPU metrics in frames.
    pub gpu_names: Vec<String>,
}

/// Messages from the extension to the host.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum FromPlugin {
    Hello {
        major: u16,
        minor: u16,
        id: String,
        version: String,
    },
    Source(SourceDescription),
    /// Source update. A `baseline` replaces all previous state for this source.
    Update {
        source: u32,
        baseline: bool,
        update: mon_ipc::wire::Update,
    },
    /// The source is no longer reachable.
    Offline {
        source: u32,
        reason: String,
    },
    Health {
        id: u64,
    },
    /// Only from extensions with `network.listen`.
    Remote(RemoteState),
    /// Part of a response to [`RemoteRequest::History`].
    History(HistoryAnswer),
    /// Only from extensions with `agents.sessions`.
    Agents(AgentReport),
}

/// Additional limits per extension message. A payload under 1 MiB can occupy several times that
/// much memory after decoding, so lists and strings have individual limits.
pub const MAX_TEXT: usize = 4096;
pub const MAX_PROCESSES: usize = 16_384;
/// Maximum agent sessions per process.
pub const MAX_SESSIONS: usize = 8;
/// A baseline may include the diagnostic history window.
pub const MAX_FRAMES: usize = 600;
/// Limit for cores, drives, fans, groups and capabilities.
pub const MAX_ITEMS: usize = 1024;
/// Maximum graphics adapters per source.
pub const MAX_GPUS: usize = 16;

fn text(name: &str, value: &str) -> Result<(), String> {
    if value.len() > MAX_TEXT {
        return Err(format!("{name} longer than {MAX_TEXT} bytes"));
    }
    Ok(())
}

fn list(name: &str, length: usize, limit: usize) -> Result<(), String> {
    if length > limit {
        return Err(format!("{length} {name}, at most {limit}"));
    }
    Ok(())
}

/// Each process may appear only once per list.
fn unique<'a>(
    name: &str,
    keys: impl Iterator<Item = &'a mon_model::ProcKey>,
) -> Result<(), String> {
    let mut seen = std::collections::HashSet::new();
    for key in keys {
        if !seen.insert(*key) {
            return Err(format!("process {} twice in {name}", key.pid));
        }
    }
    Ok(())
}

fn check_metas(metas: &[mon_model::ProcMeta]) -> Result<(), String> {
    list("metas", metas.len(), MAX_PROCESSES)?;
    unique("metas", metas.iter().map(|meta| &meta.key))?;
    for meta in metas {
        text("name", &meta.name)?;
        text("command", meta.command.as_deref().unwrap_or_default())?;
        text("directory", meta.directory.as_deref().unwrap_or_default())?;
        let sessions = &meta.inherited.sessions;
        list("agent sessions", sessions.len(), MAX_SESSIONS)?;
        for session in sessions {
            text("agent", &session.agent)?;
            text("session", &session.id)?;
        }
    }
    Ok(())
}

fn check_frames(frames: &[mon_model::Frame]) -> Result<(), String> {
    list("frames", frames.len(), MAX_FRAMES)?;
    for frame in frames {
        list("usage", frame.usage.len(), MAX_PROCESSES)?;
        unique("frame usage", frame.usage.iter().map(|(key, _)| key))?;
        list("gpu loads", frame.gpu_loads.len(), MAX_PROCESSES)?;
        list("churn", frame.churn.len(), MAX_ITEMS)?;
        list("cores", frame.system.cpu_cores.len(), MAX_ITEMS)?;
        list("disks", frame.system.disks.len(), MAX_ITEMS)?;
        list("gpus", frame.system.gpus.len(), MAX_GPUS)?;
        for disk in &frame.system.disks {
            text("disk", &disk.label)?;
        }
        for group in &frame.churn {
            text("name", &group.name)?;
        }
        if let Some(sensors) = &frame.system.sensors {
            list("ccds", sensors.ccd_c.len(), MAX_ITEMS)?;
            list("fans", sensors.fans.len(), MAX_ITEMS)?;
            for fan in &sensors.fans {
                text("name", &fan.name)?;
            }
        }
    }
    Ok(())
}

fn agent_task_texts(task: &AgentTask) -> impl Iterator<Item = &str> {
    [task.agent.as_str(), task.session.as_str()]
        .into_iter()
        .chain(
            [&task.title, &task.request, &task.statement]
                .into_iter()
                .flatten()
                .map(String::as_str),
        )
        .chain(task.calls.iter().flat_map(|call| {
            [
                call.tool.as_str(),
                call.purpose.as_deref().unwrap_or_default(),
                call.command.as_deref().unwrap_or_default(),
            ]
        }))
}

fn metas_size(metas: &[mon_model::ProcMeta]) -> usize {
    metas
        .iter()
        .map(|meta| {
            std::mem::size_of::<mon_model::ProcMeta>()
                + meta.name.len()
                + meta.command.as_ref().map_or(0, String::len)
                + meta.directory.as_ref().map_or(0, String::len)
                + meta
                    .inherited
                    .sessions
                    .iter()
                    .map(|session| {
                        std::mem::size_of::<mon_model::AgentSession>()
                            + session.agent.len()
                            + session.id.len()
                    })
                    .sum::<usize>()
        })
        .sum()
}

fn frames_size(frames: &[mon_model::Frame]) -> usize {
    use std::mem::size_of;

    use mon_model::{ChurnGroup, DiskMetric, FanMetric, Frame, GpuMetric, ProcKey, ProcUsage};
    frames
        .iter()
        .map(|frame| {
            size_of::<Frame>()
                + frame.usage.len() * size_of::<(ProcKey, ProcUsage)>()
                + frame
                    .churn
                    .iter()
                    .map(|group| size_of::<ChurnGroup>() + group.name.len())
                    .sum::<usize>()
                + frame.system.cpu_cores.len() * size_of::<f32>()
                + frame.system.gpus.len() * size_of::<GpuMetric>()
                + frame
                    .system
                    .disks
                    .iter()
                    .map(|disk| size_of::<DiskMetric>() + disk.label.len())
                    .sum::<usize>()
                + frame.system.sensors.as_ref().map_or(0, |sensors| {
                    sensors.ccd_c.len() * size_of::<f32>()
                        + sensors
                            .fans
                            .iter()
                            .map(|fan| size_of::<FanMetric>() + fan.name.len())
                            .sum::<usize>()
                })
        })
        .sum()
}

/// Checks message limits. Exceeding any limit violates the extension contract.
pub fn check(message: &FromPlugin) -> Result<(), String> {
    match message {
        FromPlugin::Hello { id, version, .. } => {
            text("id", id)?;
            text("version", version)
        }
        FromPlugin::Source(source) => {
            text("name", &source.name)?;
            text("os", &source.os)?;
            text("platform", &source.platform)?;
            text("cpu", source.cpu_name.as_deref().unwrap_or_default())?;
            list("gpus", source.gpu_names.len(), MAX_GPUS)?;
            for name in &source.gpu_names {
                text("gpu", name)?;
            }
            list("capabilities", source.capabilities.len(), MAX_ITEMS)?;
            source
                .capabilities
                .iter()
                .try_for_each(|name| text("capability", name))
        }
        FromPlugin::Update { update, .. } => {
            list("live", update.live.len(), MAX_PROCESSES)?;
            list("usage", update.usage.len(), MAX_PROCESSES)?;
            unique("live", update.live.iter())?;
            unique("usage", update.usage.iter().map(|(key, _)| key))?;
            check_metas(&update.metas)?;
            check_frames(&update.frames)?;
            let status = &update.status;
            text("error", status.error.as_deref().unwrap_or_default())?;
            text(
                "recorder error",
                status.recorder_error.as_deref().unwrap_or_default(),
            )?;
            if let Some(mon_ipc::wire::CaptureMode::FullFailed(reason)) = &status.mode {
                text("mode", reason)?;
            }
            Ok(())
        }
        FromPlugin::Offline { reason, .. } => text("reason", reason),
        FromPlugin::Health { .. } => Ok(()),
        FromPlugin::History(answer) => {
            check_metas(&answer.metas)?;
            check_frames(&answer.frames)?;
            list("minutes", answer.minutes.len(), MAX_MINUTES)?;
            text("note", &answer.note)
        }
        FromPlugin::Remote(state) => {
            list("devices", state.devices.len(), MAX_DEVICES)?;
            for value in [&state.listening, &state.error, &state.invitation]
                .into_iter()
                .flatten()
            {
                text("text", value)?;
            }
            for device in &state.devices {
                text("name", &device.name)?;
                text("os", &device.os)?;
                text("key", &device.key)?;
            }
            Ok(())
        }
        FromPlugin::Agents(report) => {
            list("agent tasks", report.tasks.len(), MAX_AGENTS)?;
            for task in &report.tasks {
                list("agent calls", task.calls.len(), MAX_CALLS)?;
                agent_task_texts(task).try_for_each(|value| text("agent text", value))?;
            }
            Ok(())
        }
    }
}

/// Estimated memory used by a decoded message, for the host's memory budget.
pub fn footprint(message: &FromPlugin) -> usize {
    use std::mem::size_of;

    use mon_model::{ProcKey, ProcUsage};
    let base = size_of::<FromPlugin>();
    match message {
        FromPlugin::Hello { id, version, .. } => base + id.len() + version.len(),
        FromPlugin::Source(source) => {
            base + source.name.len()
                + source.os.len()
                + source.platform.len()
                + source.cpu_name.as_ref().map_or(0, String::len)
                + source.gpu_names.iter().map(String::len).sum::<usize>()
                + source
                    .capabilities
                    .iter()
                    .map(|name| size_of::<String>() + name.len())
                    .sum::<usize>()
        }
        FromPlugin::Update { update, .. } => {
            let metas = metas_size(&update.metas);
            let frames = frames_size(&update.frames);
            let status = &update.status;
            base + metas
                + frames
                + update.live.len() * size_of::<ProcKey>()
                + update.usage.len() * size_of::<(ProcKey, ProcUsage)>()
                + status.error.as_ref().map_or(0, String::len)
                + status.recorder_error.as_ref().map_or(0, String::len)
        }
        FromPlugin::Offline { reason, .. } => base + reason.len(),
        FromPlugin::Health { .. } => base,
        FromPlugin::History(answer) => {
            base + metas_size(&answer.metas)
                + frames_size(&answer.frames)
                + answer.minutes.len() * size_of::<Minute>()
                + answer.note.len()
        }
        FromPlugin::Remote(state) => {
            base + state
                .devices
                .iter()
                .map(|device| {
                    size_of::<RemoteDevice>()
                        + device.name.len()
                        + device.os.len()
                        + device.key.len()
                })
                .sum::<usize>()
                + [&state.listening, &state.error, &state.invitation]
                    .into_iter()
                    .flatten()
                    .map(String::len)
                    .sum::<usize>()
        }
        FromPlugin::Agents(report) => {
            base + report
                .tasks
                .iter()
                .map(|task| {
                    size_of::<AgentTask>()
                        + task.calls.len() * size_of::<AgentCall>()
                        + agent_task_texts(task).map(str::len).sum::<usize>()
                })
                .sum::<usize>()
        }
    }
}

/// Encodes a length-prefixed message. Rejects oversized messages before writing any bytes.
pub fn encode<T: Serialize>(message: &T) -> io::Result<Vec<u8>> {
    let body = postcard::to_allocvec(message)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
    if body.len() > MAX_MESSAGE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "message too large",
        ));
    }
    let mut framed = Vec::with_capacity(4 + body.len());
    framed.extend_from_slice(&(body.len() as u32).to_le_bytes());
    framed.extend_from_slice(&body);
    Ok(framed)
}

pub fn write<T: Serialize>(writer: &mut impl Write, message: &T) -> io::Result<()> {
    writer.write_all(&encode(message)?)?;
    writer.flush()
}

pub fn read<T: DeserializeOwned>(reader: &mut impl Read) -> io::Result<T> {
    let mut prefix = [0u8; 4];
    reader.read_exact(&mut prefix)?;
    let length = u32::from_le_bytes(prefix) as usize;
    if length > MAX_MESSAGE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "message too large",
        ));
    }
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body)?;
    postcard::from_bytes(&body).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_round_trip_and_oversized_ones_are_refused() {
        let mut buffer = Vec::new();
        let message = FromPlugin::Source(SourceDescription {
            index: 0,
            name: "server".to_string(),
            os: "Ubuntu".to_string(),
            boot: 7,
            capabilities: vec!["recordings".to_string()],
            platform: "linux".to_string(),
            cpu_name: None,
            gpu_names: Vec::new(),
        });
        write(&mut buffer, &message).unwrap();
        assert_eq!(read::<FromPlugin>(&mut buffer.as_slice()).unwrap(), message);

        let mut oversized = ((MAX_MESSAGE + 1) as u32).to_le_bytes().to_vec();
        oversized.extend([0u8; 16]);
        assert!(read::<FromPlugin>(&mut oversized.as_slice()).is_err());
        // Invalid payloads must return an error without crashing.
        let mut garbage = 3u32.to_le_bytes().to_vec();
        garbage.extend([0xff, 0xff, 0xff]);
        assert!(read::<FromPlugin>(&mut garbage.as_slice()).is_err());
    }

    #[test]
    fn lists_and_texts_are_limited_and_counted() {
        let key = mon_model::ProcKey {
            pid: 1,
            start_time: 1,
        };
        let meta = |name: String| mon_model::ProcMeta {
            key,
            parent: None,
            parent_pid: 0,
            name,
            session: 0,
            command: None,
            directory: None,
            inherited: Default::default(),
        };
        let update = |metas, live| FromPlugin::Update {
            source: 0,
            baseline: true,
            update: mon_ipc::wire::Update {
                metas,
                live,
                ..mon_ipc::wire::Update::default()
            },
        };
        let small = update(vec![meta("a".to_string())], vec![key]);
        assert_eq!(check(&small), Ok(()));
        let long_name = update(vec![meta("x".repeat(MAX_TEXT + 1))], Vec::new());
        assert!(check(&long_name).unwrap_err().contains("name"));
        let many = update(Vec::new(), vec![key; MAX_PROCESSES + 1]);
        assert!(check(&many).unwrap_err().contains("live"));
        let twice = update(Vec::new(), vec![key, key]);
        assert!(check(&twice).unwrap_err().contains("twice"));
        // The memory budget must account for the decoded contents.
        let keys: Vec<mon_model::ProcKey> = (0..10_000)
            .map(|pid| mon_model::ProcKey { pid, start_time: 1 })
            .collect();
        let large = update(Vec::new(), keys);
        assert!(footprint(&large) >= 10_000 * std::mem::size_of::<mon_model::ProcKey>());
        assert!(footprint(&large) > footprint(&small));
    }

    #[test]
    fn agent_reports_are_limited_and_counted() {
        let task = |title: String, calls: usize| AgentTask {
            agent: "claude".to_string(),
            title: Some(title),
            calls: vec![AgentCall::default(); calls],
            ..AgentTask::default()
        };
        let report = |tasks| FromPlugin::Agents(AgentReport { tasks });
        let short = report(vec![task("a".to_string(), 1)]);
        let long = report(vec![task("x".repeat(MAX_TEXT), 1)]);
        assert_eq!(check(&long), Ok(()));
        assert_eq!(footprint(&long) - footprint(&short), MAX_TEXT - 1);
        for refused in [
            report(vec![task("x".repeat(MAX_TEXT + 1), 0)]),
            report(vec![task(String::new(), MAX_CALLS + 1)]),
            report(vec![AgentTask::default(); MAX_AGENTS + 1]),
        ] {
            assert!(check(&refused).is_err());
        }
    }

    #[test]
    fn disk_labels_are_limited_and_count_against_the_budget() {
        let with_label = |label: String| FromPlugin::Update {
            source: 0,
            baseline: true,
            update: mon_ipc::wire::Update {
                frames: vec![mon_model::Frame {
                    system: mon_model::SystemMetric {
                        disks: vec![mon_model::DiskMetric {
                            label,
                            ..mon_model::DiskMetric::default()
                        }],
                        ..mon_model::SystemMetric::default()
                    },
                    ..mon_model::Frame::default()
                }],
                ..mon_ipc::wire::Update::default()
            },
        };
        let short = with_label("a".to_string());
        let long = with_label("x".repeat(MAX_TEXT));
        assert_eq!(check(&long), Ok(()));
        assert_eq!(footprint(&long) - footprint(&short), MAX_TEXT - 1);
        assert!(
            check(&with_label("x".repeat(MAX_TEXT + 1)))
                .unwrap_err()
                .contains("disk")
        );
    }
}
