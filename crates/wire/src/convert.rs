//! Explicit conversions between the wire format and the internal model.
//!
//! Treat network input as untrusted. Limit lists and strings, reject missing keys and bound numeric
//! values. These checks protect the receiver. Even an approved runner can report inaccurate
//! readings.

use mon_model::{
    AgentSession, Capabilities, ChurnGroup, DiskMetric, FanMetric, Frame as ModelFrame, GpuMetric,
    Inherited, ProcKey, ProcMeta, ProcUsage, SensorMetric, SystemMetric,
};

use crate::messages::{
    Churn, Disk, Fan, Frame, Gpu, Hello, Key, Meta, Sensors, System, Update, Usage,
};

/// Maximum string length in bytes.
pub const MAX_TEXT: usize = 4096;
pub const MAX_PROCESSES: usize = 16_384;
/// Maximum agent sessions per process.
pub const MAX_SESSIONS: usize = 8;
/// Maximum ticks in a baseline.
pub const MAX_FRAMES: usize = 600;
/// Item limit per list of CPU cores, disks, churn groups, CCDs or fans.
pub const MAX_ITEMS: usize = 1024;
/// One day of one-minute overview buckets with a small margin.
pub const MAX_BUCKETS: usize = 1500;

/// One minute of overview data in the internal model.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct HistoryBucket {
    pub time_ms: u64,
    pub cpu_percent: Option<f32>,
    pub memory_percent: Option<f32>,
}

/// One chunk of a history response in the internal model.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HistoryChunk {
    pub id: u64,
    pub boot_id: String,
    pub frames: Vec<ModelFrame>,
    pub metas: Vec<ProcMeta>,
    pub buckets: Vec<HistoryBucket>,
    pub last: bool,
    pub note: String,
}

/// An update in the internal model.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Decoded {
    pub seq: u64,
    pub baseline: bool,
    pub metas: Vec<ProcMeta>,
    pub frames: Vec<ModelFrame>,
    pub live: Vec<ProcKey>,
    pub usage: Vec<(ProcKey, ProcUsage)>,
}

fn key(key: ProcKey) -> Key {
    Key {
        pid: key.pid,
        start_time: key.start_time,
    }
}

fn usage(process: ProcKey, usage: &ProcUsage) -> Usage {
    Usage {
        key: Some(key(process)),
        cpu_percent: usage.cpu_percent,
        read_bytes_per_s: usage.read_bytes_per_s,
        write_bytes_per_s: usage.write_bytes_per_s,
        hard_faults_per_s: usage.hard_faults_per_s,
        private_bytes: usage.private_bytes,
        private_working_set: usage.private_working_set,
        ready_threads: usage.ready_threads,
        threads: usage.threads,
        gpu_percent: usage.gpu_percent,
        gpu_memory_bytes: usage.gpu_memory_bytes,
        net_received_per_s: usage.net_received_per_s,
        net_sent_per_s: usage.net_sent_per_s,
    }
}

fn meta(meta: &ProcMeta) -> Meta {
    Meta {
        key: Some(key(meta.key)),
        parent: meta.parent.map(key),
        parent_pid: meta.parent_pid,
        name: meta.name.clone(),
        session: meta.session,
        command: meta.command.clone(),
        directory: meta.directory.clone(),
        agent_sessions: meta
            .inherited
            .sessions
            .iter()
            .map(|session| crate::messages::AgentSession {
                agent: session.agent.clone(),
                id: session.id.clone(),
            })
            .collect(),
        partial_environment: meta.inherited.partial,
    }
}

fn wire_gpu(gpu: &GpuMetric) -> Gpu {
    Gpu {
        utilization_percent: gpu.utilization_percent,
        temperature_c: gpu.temperature_c,
        fan_percent: gpu.fan_percent,
        power_w: gpu.power_w,
        memory_used_bytes: gpu.memory_used_bytes,
        memory_total_bytes: gpu.memory_total_bytes,
        shared_used_bytes: gpu.shared_used_bytes,
    }
}

/// Treat invalid readings as unknown. Zero is a valid measurement.
fn model_gpu(gpu: Gpu) -> GpuMetric {
    GpuMetric {
        utilization_percent: gpu.utilization_percent.and_then(valid_percent),
        temperature_c: gpu.temperature_c.and_then(temperature),
        fan_percent: gpu.fan_percent.and_then(valid_percent),
        power_w: gpu
            .power_w
            .filter(|watts| watts.is_finite() && *watts >= 0.0),
        memory_used_bytes: gpu
            .memory_used_bytes
            .filter(|used| gpu.memory_total_bytes.is_some_and(|total| *used <= total)),
        memory_total_bytes: gpu.memory_total_bytes,
        shared_used_bytes: gpu.shared_used_bytes,
    }
}

/// Maximum number of GPUs per source.
pub const MAX_GPUS: usize = 16;
/// Maximum capabilities in a `Hello` message.
pub const MAX_CAPABILITIES: usize = 32;

fn system(system: &SystemMetric) -> System {
    System {
        cpu_percent: system.cpu_percent,
        cpu_cores: system.cpu_cores.clone(),
        cpu_mhz: system.cpu_mhz,
        cpu_limit_percent: system.cpu_limit_percent,
        thermal_zone_c: system.thermal_zone_c,
        dpc_percent: system.dpc_percent,
        interrupt_percent: system.interrupt_percent,
        logical_cpus: system.logical_cpus,
        ready_threads: system.ready_threads,
        memory_available_bytes: system.memory_available_bytes,
        memory_total_bytes: system.memory_total_bytes,
        commit_used_bytes: system.commit_used_bytes,
        commit_limit_bytes: system.commit_limit_bytes,
        pages_in_per_s: system.pages_in_per_s,
        pages_out_per_s: system.pages_out_per_s,
        net_down_per_s: system.net_down_per_s,
        net_up_per_s: system.net_up_per_s,
        disks: system
            .disks
            .iter()
            .map(|disk| Disk {
                label: disk.label.clone(),
                latency_ms: disk.latency_ms,
                queue: disk.queue,
                transfers_per_s: disk.transfers_per_s,
                read_per_s: disk.read_per_s,
                write_per_s: disk.write_per_s,
                free_percent: disk.free_percent,
                busy_percent: disk.busy_percent,
            })
            .collect(),
        process_starts_per_s: system.process_starts_per_s,
        starts_exact: system.starts_exact,
        events_lost: system.events_lost,
        gpu: system.main_gpu().map(|gpu| wire_gpu(&gpu)),
        // Forward a legacy primary GPU without assigning it index 0.
        gpus: if system.gpu_main_only {
            Vec::new()
        } else {
            system.gpus.iter().map(wire_gpu).collect()
        },
        sensors: system.sensors.as_ref().map(|sensors| Sensors {
            cpu_c: sensors.cpu_c,
            ccd_c: sensors.ccd_c.clone(),
            cpu_power_w: sensors.cpu_power_w,
            board_c: sensors.board_c,
            fans: sensors
                .fans
                .iter()
                .map(|fan| Fan {
                    name: fan.name.clone(),
                    rpm: fan.rpm,
                    percent: fan.percent,
                })
                .collect(),
        }),
    }
}

/// Accept only finite percentages from 0 to 100. Treat other values as unknown.
fn valid_percent(value: f32) -> Option<f32> {
    (value.is_finite() && (0.0..=100.0).contains(&value)).then_some(value)
}

/// Accept only finite temperatures in a plausible range.
fn temperature(value: f32) -> Option<f32> {
    (value.is_finite() && (-50.0..=200.0).contains(&value)).then_some(value)
}

fn model_sensors(sensors: Sensors) -> Result<SensorMetric, String> {
    Ok(SensorMetric {
        cpu_c: sensors.cpu_c.and_then(temperature),
        ccd_c: list("ccds", sensors.ccd_c, MAX_ITEMS)?
            .into_iter()
            .filter_map(temperature)
            .collect(),
        cpu_power_w: sensors.cpu_power_w.map(amount),
        board_c: sensors.board_c.and_then(temperature),
        fans: list("fans", sensors.fans, MAX_ITEMS)?
            .into_iter()
            .map(|fan| {
                Ok(FanMetric {
                    name: text("fan", fan.name)?,
                    rpm: amount(fan.rpm),
                    percent: fan.percent.map(percent),
                })
            })
            .collect::<Result<_, String>>()?,
    })
}

fn frame(frame: &ModelFrame) -> Frame {
    Frame {
        time_ms: frame.time_ms,
        interval_s: frame.interval_s,
        system: Some(system(&frame.system)),
        usage: frame
            .usage
            .iter()
            .map(|(process, value)| usage(*process, value))
            .collect(),
        churn: frame
            .churn
            .iter()
            .map(|group| Churn {
                parent: group.parent.map(key),
                name: group.name.clone(),
                count: group.count,
                cpu_percent: group.cpu_percent,
            })
            .collect(),
    }
}

/// Encodes a snapshot for transmission. The caller must strip command lines and paths first unless
/// sharing is enabled.
pub fn encode_update(
    seq: u64,
    baseline: bool,
    metas: &[ProcMeta],
    frames: &[ModelFrame],
    live: &[ProcKey],
    usage_of_live: &[(ProcKey, ProcUsage)],
) -> Update {
    Update {
        seq,
        baseline,
        metas: metas.iter().map(meta).collect(),
        frames: frames.iter().map(frame).collect(),
        live: live.iter().copied().map(key).collect(),
        usage: usage_of_live
            .iter()
            .map(|(process, value)| usage(*process, value))
            .collect(),
    }
}

fn text(name: &str, value: String) -> Result<String, String> {
    if value.len() > MAX_TEXT {
        return Err(format!("{name} longer than {MAX_TEXT} bytes"));
    }
    Ok(value)
}

fn list<T>(name: &str, items: Vec<T>, limit: usize) -> Result<Vec<T>, String> {
    if items.len() > limit {
        return Err(format!("{} {name}, at most {limit}", items.len()));
    }
    Ok(items)
}

/// Rates and amounts must be finite and nonnegative.
fn amount(value: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        0.0
    }
}

fn percent(value: f32) -> f32 {
    amount(value).min(100.0)
}

fn model_key(key: Option<Key>) -> Result<ProcKey, String> {
    let key = key.ok_or("process without key")?;
    Ok(ProcKey {
        pid: key.pid,
        start_time: key.start_time,
    })
}

fn model_usage(usage: Usage) -> Result<(ProcKey, ProcUsage), String> {
    Ok((
        model_key(usage.key)?,
        ProcUsage {
            cpu_percent: percent(usage.cpu_percent),
            read_bytes_per_s: amount(usage.read_bytes_per_s),
            write_bytes_per_s: amount(usage.write_bytes_per_s),
            hard_faults_per_s: amount(usage.hard_faults_per_s),
            private_bytes: usage.private_bytes,
            private_working_set: usage.private_working_set,
            ready_threads: usage.ready_threads,
            threads: usage.threads,
            gpu_percent: percent(usage.gpu_percent),
            gpu_memory_bytes: usage.gpu_memory_bytes,
            net_received_per_s: amount(usage.net_received_per_s),
            net_sent_per_s: amount(usage.net_sent_per_s),
        },
    ))
}

fn model_usages(items: Vec<Usage>) -> Result<Vec<(ProcKey, ProcUsage)>, String> {
    list("usage", items, MAX_PROCESSES)?
        .into_iter()
        .map(model_usage)
        .collect()
}

fn model_meta(meta: Meta) -> Result<ProcMeta, String> {
    Ok(ProcMeta {
        key: model_key(meta.key)?,
        parent: meta
            .parent
            .map(|parent| model_key(Some(parent)))
            .transpose()?,
        parent_pid: meta.parent_pid,
        name: text("name", meta.name)?,
        session: meta.session,
        command: meta
            .command
            .map(|value| text("command", value))
            .transpose()?,
        directory: meta
            .directory
            .map(|value| text("directory", value))
            .transpose()?,
        inherited: Inherited {
            sessions: list("agent sessions", meta.agent_sessions, MAX_SESSIONS)?
                .into_iter()
                .map(|session| {
                    Ok(AgentSession {
                        agent: text("agent", session.agent)?,
                        id: text("session", session.id)?,
                    })
                })
                .collect::<Result<_, String>>()?,
            partial: meta.partial_environment,
        },
    })
}

fn model_system(system: System) -> Result<SystemMetric, String> {
    Ok(SystemMetric {
        cpu_percent: percent(system.cpu_percent),
        cpu_cores: list("cores", system.cpu_cores, MAX_ITEMS)?
            .into_iter()
            .map(percent)
            .collect(),
        cpu_mhz: amount(system.cpu_mhz),
        cpu_limit_percent: amount(system.cpu_limit_percent),
        thermal_zone_c: system.thermal_zone_c.filter(|value| value.is_finite()),
        dpc_percent: percent(system.dpc_percent),
        interrupt_percent: percent(system.interrupt_percent),
        logical_cpus: system.logical_cpus,
        ready_threads: system.ready_threads,
        memory_available_bytes: system.memory_available_bytes,
        memory_total_bytes: system.memory_total_bytes,
        commit_used_bytes: system.commit_used_bytes,
        commit_limit_bytes: system.commit_limit_bytes,
        pages_in_per_s: amount(system.pages_in_per_s),
        pages_out_per_s: amount(system.pages_out_per_s),
        net_down_per_s: amount(system.net_down_per_s),
        net_up_per_s: amount(system.net_up_per_s),
        disks: list("disks", system.disks, MAX_ITEMS)?
            .into_iter()
            .map(|disk| -> Result<DiskMetric, String> {
                Ok(DiskMetric {
                    label: text("disk", disk.label)?,
                    latency_ms: amount(disk.latency_ms),
                    queue: amount(disk.queue),
                    transfers_per_s: amount(disk.transfers_per_s),
                    read_per_s: amount(disk.read_per_s),
                    write_per_s: amount(disk.write_per_s),
                    free_percent: disk.free_percent.map(percent),
                    busy_percent: percent(disk.busy_percent),
                })
            })
            .collect::<Result<_, _>>()?,
        process_starts_per_s: amount(system.process_starts_per_s),
        starts_exact: system.starts_exact,
        events_lost: system.events_lost,
        sensors: system.sensors.map(model_sensors).transpose()?,
        // Older runners and recordings report only the primary GPU.
        gpu_main_only: system.gpus.is_empty() && system.gpu.is_some(),
        gpus: if system.gpus.is_empty() {
            system.gpu.into_iter().map(model_gpu).collect()
        } else {
            list("gpus", system.gpus, MAX_GPUS)?
                .into_iter()
                .map(model_gpu)
                .collect()
        },
        ..SystemMetric::default()
    })
}

fn model_frame(frame: Frame) -> Result<ModelFrame, String> {
    Ok(ModelFrame {
        time_ms: frame.time_ms,
        interval_s: amount(frame.interval_s),
        system: model_system(frame.system.unwrap_or_default())?,
        usage: model_usages(frame.usage)?,
        churn: list("churn", frame.churn, MAX_ITEMS)?
            .into_iter()
            .map(|group| {
                Ok(ChurnGroup {
                    parent: group
                        .parent
                        .map(|parent| model_key(Some(parent)))
                        .transpose()?,
                    name: text("name", group.name)?,
                    count: group.count,
                    cpu_percent: percent(group.cpu_percent),
                })
            })
            .collect::<Result<_, String>>()?,
        // Runners report one card and no load per process.
        gpu_loads: Vec::new(),
    })
}

/// Allow each process at most once per list.
fn unique<'a>(name: &str, keys: impl Iterator<Item = &'a ProcKey>) -> Result<(), String> {
    let mut seen = std::collections::HashSet::new();
    for key in keys {
        if !seen.insert(*key) {
            return Err(format!("process {} twice in {name}", key.pid));
        }
    }
    Ok(())
}

/// Validates and converts an incoming update. Failure indicates a runner protocol violation.
pub fn decode_update(update: Update) -> Result<Decoded, String> {
    let decoded = Decoded {
        seq: update.seq,
        baseline: update.baseline,
        metas: list("metas", update.metas, MAX_PROCESSES)?
            .into_iter()
            .map(model_meta)
            .collect::<Result<_, _>>()?,
        frames: list("frames", update.frames, MAX_FRAMES)?
            .into_iter()
            .map(model_frame)
            .collect::<Result<_, _>>()?,
        live: list("live", update.live, MAX_PROCESSES)?
            .into_iter()
            .map(|process| model_key(Some(process)))
            .collect::<Result<_, _>>()?,
        usage: model_usages(update.usage)?,
    };
    unique("live", decoded.live.iter())?;
    unique("usage", decoded.usage.iter().map(|(key, _)| key))?;
    unique("metas", decoded.metas.iter().map(|meta| &meta.key))?;
    for frame in &decoded.frames {
        unique("frame", frame.usage.iter().map(|(key, _)| key))?;
    }
    Ok(decoded)
}

/// Estimates the memory a converted update uses for queue budgeting.
pub fn footprint(decoded: &Decoded) -> usize {
    use std::mem::size_of;
    size_of::<Decoded>()
        + metas_footprint(&decoded.metas)
        + frames_footprint(&decoded.frames)
        + decoded.live.len() * size_of::<ProcKey>()
        + decoded.usage.len() * size_of::<(ProcKey, ProcUsage)>()
}

/// Maximum decoded size of one history chunk, a quarter of the hub's per-connection budget. Skip
/// transmission of any single tick that exceeds this limit.
pub const MAX_PART_FOOTPRINT: usize = 1024 * 1024;

fn sessions_footprint(sessions: &[AgentSession]) -> usize {
    sessions
        .iter()
        .map(|session| std::mem::size_of::<AgentSession>() + session.agent.len() + session.id.len())
        .sum()
}

/// Memory used by decoded process metadata.
pub fn metas_footprint(metas: &[ProcMeta]) -> usize {
    metas
        .iter()
        .map(|meta| {
            std::mem::size_of::<ProcMeta>()
                + meta.name.len()
                + meta.command.as_ref().map_or(0, String::len)
                + meta.directory.as_ref().map_or(0, String::len)
                + sessions_footprint(&meta.inherited.sessions)
        })
        .sum()
}

/// Memory used by decoded ticks.
pub fn frames_footprint(frames: &[ModelFrame]) -> usize {
    use std::mem::size_of;
    frames
        .iter()
        .map(|frame| {
            size_of::<ModelFrame>()
                + frame.usage.len() * size_of::<(ProcKey, ProcUsage)>()
                + frame.gpu_loads.len() * size_of::<(ProcKey, mon_model::GpuLoads)>()
                + frame.system.cpu_cores.len() * size_of::<f32>()
                + frame.system.gpus.len() * size_of::<GpuMetric>()
                + frame
                    .system
                    .disks
                    .iter()
                    .map(|disk| size_of::<DiskMetric>() + disk.label.len())
                    .sum::<usize>()
                + frame
                    .churn
                    .iter()
                    .map(|group| size_of::<ChurnGroup>() + group.name.len())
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

/// Encodes a history response chunk for transmission.
pub fn encode_history(chunk: &HistoryChunk) -> crate::messages::HistoryPart {
    crate::messages::HistoryPart {
        id: chunk.id,
        boot_id: chunk.boot_id.clone(),
        frames: chunk.frames.iter().map(frame).collect(),
        metas: chunk.metas.iter().map(meta).collect(),
        buckets: chunk
            .buckets
            .iter()
            .map(|bucket| crate::messages::Bucket {
                time_ms: bucket.time_ms,
                cpu_percent: bucket.cpu_percent,
                memory_percent: bucket.memory_percent,
            })
            .collect(),
        last: chunk.last,
        note: chunk.note.clone(),
    }
}

/// Validates and converts an incoming history response chunk.
pub fn decode_history(part: crate::messages::HistoryPart) -> Result<HistoryChunk, String> {
    let chunk = HistoryChunk {
        id: part.id,
        boot_id: text("boot id", part.boot_id)?,
        frames: list("frames", part.frames, MAX_FRAMES)?
            .into_iter()
            .map(model_frame)
            .collect::<Result<_, _>>()?,
        metas: list("metas", part.metas, MAX_PROCESSES)?
            .into_iter()
            .map(model_meta)
            .collect::<Result<_, _>>()?,
        buckets: list("buckets", part.buckets, MAX_BUCKETS)?
            .into_iter()
            .map(|bucket| HistoryBucket {
                time_ms: bucket.time_ms,
                cpu_percent: bucket.cpu_percent.and_then(valid_percent),
                memory_percent: bucket.memory_percent.and_then(valid_percent),
            })
            .collect(),
        last: part.last,
        note: text("note", part.note)?,
    };
    unique("metas", chunk.metas.iter().map(|meta| &meta.key))?;
    for frame in &chunk.frames {
        unique("frame", frame.usage.iter().map(|(key, _)| key))?;
    }
    Ok(chunk)
}

/// Estimates memory use for one history response chunk.
pub fn history_footprint(chunk: &HistoryChunk) -> usize {
    std::mem::size_of::<HistoryChunk>()
        + frames_footprint(&chunk.frames)
        + metas_footprint(&chunk.metas)
        + chunk.buckets.len() * std::mem::size_of::<HistoryBucket>()
        + chunk.boot_id.len()
        + chunk.note.len()
}

/// Validates a runner's `Hello` message.
pub fn check_hello(hello: &Hello) -> Result<(), String> {
    for (name, value) in [
        ("version", &hello.version),
        ("name", &hello.name),
        ("os", &hello.os),
        ("boot id", &hello.boot_id),
        ("platform", &hello.platform),
        ("cpu", hello.cpu_name.as_ref().unwrap_or(&String::new())),
        ("gpu", hello.gpu_name.as_ref().unwrap_or(&String::new())),
    ] {
        if value.len() > MAX_TEXT {
            return Err(format!("{name} longer than {MAX_TEXT} bytes"));
        }
    }
    if hello.gpu_names.len() > MAX_GPUS || hello.gpu_names.iter().any(|name| name.len() > MAX_TEXT)
    {
        return Err("too many or too long gpu names".to_string());
    }
    if hello.capabilities.len() > MAX_CAPABILITIES
        || hello.capabilities.iter().any(|name| name.len() > 64)
    {
        return Err("too many or too long capabilities".to_string());
    }
    Ok(())
}

/// Capability names recognized by the app.
pub fn capability_names(capabilities: &Capabilities) -> Vec<String> {
    [
        ("response_time", capabilities.response_time),
        ("gpu", capabilities.gpu),
        ("sensors", capabilities.sensors),
        ("net_per_process", capabilities.net_per_process),
        ("private_working_set", capabilities.private_working_set),
        ("storage_scan", capabilities.storage_scan),
        ("recordings", capabilities.recordings),
    ]
    .into_iter()
    .filter(|(_, measured)| *measured)
    .map(|(name, _)| name.to_string())
    .collect()
}

#[cfg(test)]
mod tests {
    use prost::Message;

    use super::*;

    fn process(pid: u32) -> ProcKey {
        ProcKey {
            pid,
            start_time: u64::from(pid) * 10,
        }
    }

    fn sample() -> (Vec<ProcMeta>, Vec<ModelFrame>, Vec<(ProcKey, ProcUsage)>) {
        let metas = vec![ProcMeta {
            key: process(812),
            parent: Some(process(1)),
            parent_pid: 1,
            name: "postgres".to_string(),
            session: 0,
            command: None,
            directory: None,
            inherited: Inherited {
                sessions: vec![AgentSession {
                    agent: "claude".to_string(),
                    id: "session-0001".to_string(),
                }],
                partial: false,
            },
        }];
        let usage = vec![(
            process(812),
            ProcUsage {
                cpu_percent: 6.5,
                private_bytes: 64 << 20,
                threads: 4,
                read_bytes_per_s: 1024.0,
                ..ProcUsage::default()
            },
        )];
        let frames = vec![ModelFrame {
            time_ms: 1_794_000_000_000,
            interval_s: 1.0,
            system: SystemMetric {
                cpu_percent: 12.0,
                cpu_cores: vec![10.0, 14.0],
                logical_cpus: 2,
                memory_total_bytes: 8 << 30,
                memory_available_bytes: 5 << 30,
                thermal_zone_c: None,
                gpus: vec![
                    GpuMetric {
                        utilization_percent: Some(3.0),
                        shared_used_bytes: Some(1 << 29),
                        ..GpuMetric::default()
                    },
                    GpuMetric {
                        utilization_percent: None,
                        temperature_c: Some(44.0),
                        fan_percent: Some(0.0),
                        power_w: Some(14.8),
                        memory_used_bytes: Some(18 << 30),
                        memory_total_bytes: Some(24 << 30),
                        shared_used_bytes: None,
                    },
                ],
                sensors: Some(SensorMetric {
                    cpu_c: Some(42.875),
                    ccd_c: vec![34.25, 35.5],
                    cpu_power_w: None,
                    board_c: Some(41.0),
                    fans: vec![FanMetric {
                        name: "Chipset".to_string(),
                        rpm: 3276.0,
                        percent: None,
                    }],
                }),
                ..SystemMetric::default()
            },
            usage: usage.clone(),
            churn: vec![ChurnGroup {
                parent: Some(process(1)),
                name: "sh".to_string(),
                count: 3,
                cpu_percent: 0.5,
            }],
            gpu_loads: Vec::new(),
        }];
        (metas, frames, usage)
    }

    #[test]
    fn an_update_crosses_the_wire_unchanged() {
        let (metas, frames, usage) = sample();
        let live = vec![process(1), process(812)];
        let wire = encode_update(4, true, &metas, &frames, &live, &usage);
        let bytes = wire.encode_to_vec();
        let decoded = decode_update(Update::decode(bytes.as_slice()).unwrap()).unwrap();
        assert_eq!(
            decoded,
            Decoded {
                seq: 4,
                baseline: true,
                metas,
                frames,
                live,
                usage,
            }
        );
    }

    /// Older runners send a single GPU. Older hubs read the primary GPU.
    #[test]
    fn a_single_gpu_from_an_older_runner_becomes_a_list_and_older_hubs_get_the_main_card() {
        let (metas, frames, usage) = sample();
        let mut wire = encode_update(1, true, &metas, &frames, &[], &usage);
        let system = wire.frames[0].system.as_mut().unwrap();
        assert_eq!(system.gpus.len(), 2);
        assert_eq!(
            system.gpu.as_ref().and_then(|gpu| gpu.memory_total_bytes),
            Some(24 << 30)
        );
        system.gpus.clear();
        system.gpu.as_mut().unwrap().shared_used_bytes = None;
        assert!(
            !decode_update(encode_update(1, true, &metas, &frames, &[], &usage))
                .unwrap()
                .frames[0]
                .system
                .gpu_main_only
        );
        let decoded = decode_update(wire.clone()).unwrap();
        assert_eq!(
            decoded.frames[0].system.gpus,
            vec![frames[0].system.gpus[1]]
        );
        // Keep forwarding the primary GPU as such because its adapter index is unknown.
        assert!(decoded.frames[0].system.gpu_main_only);
        let again = encode_update(1, true, &metas, &decoded.frames, &[], &usage);
        assert!(again.frames[0].system.as_ref().unwrap().gpus.is_empty());
        assert!(decode_update(again).unwrap().frames[0].system.gpu_main_only);
        // Reject excessive GPU counts to avoid silently truncating the list.
        let system = wire.frames[0].system.as_mut().unwrap();
        system.gpus = vec![Gpu::default(); MAX_GPUS + 1];
        assert!(decode_update(wire).is_err());
    }

    #[test]
    fn untrusted_values_are_bounded() {
        let (metas, mut frames, mut usage) = sample();
        usage[0].1.cpu_percent = f32::NAN;
        usage[0].1.read_bytes_per_s = -5.0;
        frames[0].system.cpu_percent = 400.0;
        frames[0].system.cpu_cores = vec![f32::INFINITY];
        let wire = encode_update(0, false, &metas, &frames, &[], &usage);
        let decoded = decode_update(wire).unwrap();
        assert_eq!(decoded.usage[0].1.cpu_percent, 0.0);
        assert_eq!(decoded.usage[0].1.read_bytes_per_s, 0.0);
        assert_eq!(decoded.frames[0].system.cpu_percent, 100.0);
        assert_eq!(decoded.frames[0].system.cpu_cores, vec![0.0]);

        let mut long = encode_update(0, false, &metas, &[], &[], &[]);
        long.metas[0].name = "x".repeat(MAX_TEXT + 1);
        assert!(decode_update(long).unwrap_err().contains("name"));
        let mut keyless = encode_update(0, false, &metas, &[], &[], &[]);
        keyless.metas[0].key = None;
        assert!(decode_update(keyless).is_err());
        let many = Update {
            live: vec![Key::default(); MAX_PROCESSES + 1],
            ..Update::default()
        };
        assert!(decode_update(many).unwrap_err().contains("live"));
        let twice = Update {
            live: vec![Key::default(); 2],
            ..Update::default()
        };
        assert!(decode_update(twice).unwrap_err().contains("twice"));
    }

    #[test]
    fn a_missing_optional_value_stays_unknown() {
        let (metas, frames, usage) = sample();
        let decoded = decode_update(encode_update(0, false, &metas, &frames, &[], &usage)).unwrap();
        assert_eq!(decoded.frames[0].system.thermal_zone_c, None);
        let sensors = decoded.frames[0].system.sensors.as_ref().unwrap();
        assert_eq!(
            sensors.cpu_power_w, None,
            "fehlende Leistung bleibt unbekannt"
        );
        assert_eq!(sensors.board_c, Some(41.0));
        let mut without = encode_update(0, false, &metas, &frames, &[], &usage);
        without.frames[0].system.as_mut().unwrap().sensors = None;
        assert_eq!(
            decode_update(without).unwrap().frames[0].system.sensors,
            None
        );
        let mut hot = encode_update(0, false, &metas, &frames, &[], &usage);
        let wire_sensors = hot.frames[0]
            .system
            .as_mut()
            .unwrap()
            .sensors
            .as_mut()
            .unwrap();
        wire_sensors.cpu_c = Some(f32::NAN);
        wire_sensors.board_c = Some(-40.0e3);
        let decoded = decode_update(hot).unwrap();
        let sensors = decoded.frames[0].system.sensors.as_ref().unwrap();
        assert_eq!((sensors.cpu_c, sensors.board_c), (None, None));
        assert_eq!(decoded.metas[0].command, None);
        assert_eq!(
            capability_names(&Capabilities {
                response_time: false,
                gpu: false,
                sensors: false,
                net_per_process: false,
                private_working_set: false,
                storage_scan: false,
                recordings: true,
            }),
            vec!["recordings".to_string()]
        );
    }

    #[test]
    fn disk_labels_count_against_the_queue_budget() {
        let with_label = |label: &str| Decoded {
            frames: vec![ModelFrame {
                system: SystemMetric {
                    disks: vec![DiskMetric {
                        label: label.to_string(),
                        ..DiskMetric::default()
                    }],
                    ..SystemMetric::default()
                },
                ..ModelFrame::default()
            }],
            ..Decoded::default()
        };
        let long = "x".repeat(MAX_TEXT);
        assert_eq!(
            footprint(&with_label(&long)) - footprint(&with_label("a")),
            MAX_TEXT - 1
        );
        // Check GPU counts on each tick as well.
        let mut gpus = with_label("a");
        gpus.frames[0].system.gpus = vec![GpuMetric::default(); MAX_GPUS];
        assert_eq!(
            footprint(&gpus) - footprint(&with_label("a")),
            MAX_GPUS * std::mem::size_of::<GpuMetric>()
        );
    }

    #[test]
    fn a_history_part_crosses_the_wire_and_is_bounded() {
        let (metas, frames, _) = sample();
        let chunk = HistoryChunk {
            id: 7,
            boot_id: "boot-1".to_string(),
            frames,
            metas,
            buckets: vec![HistoryBucket {
                time_ms: 60_000,
                cpu_percent: Some(12.0),
                memory_percent: None,
            }],
            last: true,
            note: String::new(),
        };
        let bytes = encode_history(&chunk).encode_to_vec();
        let back = decode_history(crate::messages::HistoryPart::decode(bytes.as_slice()).unwrap())
            .unwrap();
        assert_eq!(back, chunk);
        assert!(history_footprint(&back) > 0);
        let mut bad = encode_history(&chunk);
        bad.buckets[0].cpu_percent = Some(f32::NAN);
        assert_eq!(decode_history(bad).unwrap().buckets[0].cpu_percent, None);
        let many = crate::messages::HistoryPart {
            buckets: vec![crate::messages::Bucket::default(); MAX_BUCKETS + 1],
            ..Default::default()
        };
        assert!(
            decode_history(many.clone())
                .unwrap_err()
                .contains("buckets")
        );
        let message = crate::messages::RunnerMessage {
            body: Some(crate::messages::RunnerBody::History(many)),
        };
        assert!(
            crate::scan::check_runner_message(&message.encode_to_vec())
                .unwrap_err()
                .contains("buckets"),
            "schon vor dem Dekodieren"
        );
    }

    #[test]
    fn a_tick_with_500_processes_stays_small() {
        let usage: Vec<(ProcKey, ProcUsage)> = (0..500)
            .map(|pid| {
                (
                    process(pid),
                    ProcUsage {
                        private_bytes: 12 << 20,
                        threads: 3,
                        ..ProcUsage::default()
                    },
                )
            })
            .collect();
        let live: Vec<ProcKey> = usage.iter().map(|(key, _)| *key).collect();
        let frame = ModelFrame {
            time_ms: 1_794_000_000_000,
            interval_s: 1.0,
            usage: usage[..20].to_vec(),
            ..ModelFrame::default()
        };
        let bytes = encode_update(9, false, &[], &[frame], &live, &usage)
            .encode_to_vec()
            .len();
        assert!(bytes < 24 * 1024, "{bytes}");
    }
}
