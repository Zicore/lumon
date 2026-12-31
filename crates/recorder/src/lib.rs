//! Flight recorder for frames and process metadata with bounded local storage and no network
//! access.
//!
//! Hourly files contain blocks framed as `length (u32) | LZ4 data without CRC`. Readers ignore a
//! truncated final block after a crash. Block writes leave capture free to continue.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

use mon_model::{
    AgentSession, ChurnGroup, DiskMetric, FanMetric, Frame, GPU_CARDS, GpuLoads, GpuMetric,
    Inherited, ProbeMetric, ProcKey, ProcMeta, ProcUsage, SensorMetric, SystemMetric,
};

const FILE_EXTENSION: &str = "monrec";
/// Format 4 added IDs for disks without drive letters (`TAG_DISKS`). Format 5 distinguishes missing
/// GPU utilization, temperature and memory readings from zero. Format 6 stores all GPUs including
/// shared memory, with [`SystemMetric::gpu_main_only`] in the low bit of the encoded count. Format 7
/// adds the agent session a process was started from. Format 8 tells apart the load of a process on
/// several graphics cards (`TAG_GPU_LOADS`). Older readers skip files in newer formats to avoid
/// misinterpreting values.
const FORMAT_VERSION: u8 = 8;
/// Supported formats. Continue an older file for the current hour in its original format.
const READABLE: [u8; 6] = [3, 4, 5, 6, 7, 8];
/// Marker for missing GPU memory readings since format 5.
const MISSING_BYTES: u64 = u64::MAX;
const FRAMES_PER_BLOCK: usize = 10;
const MS_PER_HOUR: u64 = 3_600_000;
const TAG_META: u8 = 1;
const TAG_FRAME: u8 = 2;
/// Sensor data for the preceding frame. A separate entry keeps older files readable without a
/// format change.
const TAG_SENSORS: u8 = 3;
/// Per-process network traffic in full mode. An absent entry indicates no capture of this metric
/// and keeps older files readable.
const TAG_NET: u8 = 4;
/// Disk IDs other than single drive letters for the preceding frame, available since format 4.
const TAG_DISKS: u8 = 5;
/// Load per process and graphics card for the preceding frame on computers with several cards,
/// available since format 8.
const TAG_GPU_LOADS: u8 = 6;
/// Placeholder for missing temperature and power readings.
const MISSING: f32 = -1000.0;
/// Limit for both compressed and uncompressed block sizes. A ten-frame block fits well below it.
/// The limit bounds memory use when reading corrupt files, even in a service with little memory.
const MAX_BLOCK: u32 = 16 * 1024 * 1024;

pub const DEFAULT_RETENTION_MS: u64 = 24 * MS_PER_HOUR;
pub const DEFAULT_MAX_BYTES: u64 = 1024 * 1024 * 1024;

/// A recording file and its current size on disk.
#[derive(Clone, Debug)]
pub struct RecordingFile {
    pub path: PathBuf,
    pub size_bytes: u64,
}

/// Lists files by hour, newest first, reading only metadata. A missing directory yields an empty
/// list. Access errors propagate.
pub fn list_recordings(dir: &Path) -> io::Result<Vec<RecordingFile>> {
    let dir = std::path::absolute(dir)?;
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|value| value.to_str()) != Some(FILE_EXTENSION) {
            continue;
        }
        let Some(hour) = path
            .file_stem()
            .and_then(|value| value.to_str())
            .and_then(|value| value.parse::<u64>().ok())
        else {
            continue;
        };
        // On Windows, `DirEntry` metadata may be stale for open files.
        let metadata = match fs::metadata(&path) {
            Ok(metadata) => metadata,
            // Retention cleanup can remove a file during the query.
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if metadata.is_file() {
            files.push((
                hour,
                RecordingFile {
                    path,
                    size_bytes: metadata.len(),
                },
            ));
        }
    }
    files.sort_by(|left, right| {
        right
            .0
            .cmp(&left.0)
            .then_with(|| left.1.path.cmp(&right.1.path))
    });
    Ok(files.into_iter().map(|(_, file)| file).collect())
}

#[derive(Default)]
struct Writer(Vec<u8>);

impl Writer {
    fn u8(&mut self, value: u8) {
        self.0.push(value);
    }

    fn varint(&mut self, mut value: u64) {
        while value >= 0x80 {
            self.0.push((value as u8) | 0x80);
            value >>= 7;
        }
        self.0.push(value as u8);
    }

    fn f32(&mut self, value: f32) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }

    /// Lower precision suffices here and saves substantial space in recordings.
    fn scaled(&mut self, value: f32, factor: f32) {
        self.varint((value.max(0.0) * factor).round() as u64);
    }

    fn text(&mut self, value: &str) {
        self.varint(value.len() as u64);
        self.0.extend_from_slice(value.as_bytes());
    }

    fn optional_text(&mut self, value: Option<&str>) {
        match value {
            Some(text) => {
                self.u8(1);
                self.text(text);
            }
            None => self.u8(0),
        }
    }
}

struct Reader<'a> {
    data: &'a [u8],
    position: usize,
}

impl Reader<'_> {
    fn remaining(&self) -> usize {
        self.data.len() - self.position
    }

    fn u8(&mut self) -> Option<u8> {
        let value = *self.data.get(self.position)?;
        self.position += 1;
        Some(value)
    }

    fn varint(&mut self) -> Option<u64> {
        let mut value = 0u64;
        let mut shift = 0;
        loop {
            let byte = self.u8()?;
            value |= u64::from(byte & 0x7F) << shift;
            if byte & 0x80 == 0 {
                return Some(value);
            }
            shift += 7;
            if shift > 63 {
                return None;
            }
        }
    }

    fn f32(&mut self) -> Option<f32> {
        let bytes = self.data.get(self.position..self.position + 4)?;
        self.position += 4;
        Some(f32::from_le_bytes(bytes.try_into().ok()?))
    }

    fn scaled(&mut self, factor: f32) -> Option<f32> {
        Some(self.varint()? as f32 / factor)
    }

    fn text(&mut self) -> Option<String> {
        let length = usize::try_from(self.varint()?).ok()?;
        let end = self.position.checked_add(length)?;
        let text = std::str::from_utf8(self.data.get(self.position..end)?).ok()?;
        self.position = end;
        Some(text.to_string())
    }

    fn optional_text(&mut self) -> Option<Option<String>> {
        match self.u8()? {
            0 => Some(None),
            _ => Some(Some(self.text()?)),
        }
    }
}

fn write_key(writer: &mut Writer, key: &ProcKey) {
    writer.varint(u64::from(key.pid));
    writer.varint(key.start_time);
}

fn read_key(reader: &mut Reader) -> Option<ProcKey> {
    Some(ProcKey {
        pid: u32::try_from(reader.varint()?).ok()?,
        start_time: reader.varint()?,
    })
}

fn write_meta(writer: &mut Writer, meta: &ProcMeta, version: u8) {
    writer.u8(TAG_META);
    write_key(writer, &meta.key);
    match &meta.parent {
        Some(parent) => {
            writer.u8(1);
            write_key(writer, parent);
        }
        None => writer.u8(0),
    }
    writer.varint(u64::from(meta.parent_pid));
    writer.text(&meta.name);
    writer.varint(u64::from(meta.session));
    writer.optional_text(meta.command.as_deref());
    if version >= 7 {
        let inherited = &meta.inherited;
        writer.varint((inherited.sessions.len() as u64) << 1 | u64::from(inherited.partial));
        for session in &inherited.sessions {
            writer.text(&session.agent);
            writer.text(&session.id);
        }
    }
}

fn read_inherited(reader: &mut Reader) -> Option<Inherited> {
    let head = reader.varint()?;
    let mut sessions = Vec::new();
    for _ in 0..(head >> 1).min(reader.remaining() as u64) {
        sessions.push(AgentSession {
            agent: reader.text()?,
            id: reader.text()?,
        });
    }
    Some(Inherited {
        sessions,
        partial: head & 1 == 1,
    })
}

fn read_meta(reader: &mut Reader, version: u8) -> Option<ProcMeta> {
    let key = read_key(reader)?;
    let parent = match reader.u8()? {
        0 => None,
        _ => Some(read_key(reader)?),
    };
    Some(ProcMeta {
        key,
        parent,
        parent_pid: u32::try_from(reader.varint()?).ok()?,
        name: reader.text()?,
        session: u32::try_from(reader.varint()?).ok()?,
        command: reader.optional_text()?,
        directory: None,
        inherited: if version >= 7 {
            read_inherited(reader)?
        } else {
            Inherited::default()
        },
    })
}

fn write_usage(writer: &mut Writer, usage: &ProcUsage) {
    writer.scaled(usage.cpu_percent, 100.0);
    writer.varint(usage.read_bytes_per_s as u64 / 1024);
    writer.varint(usage.write_bytes_per_s as u64 / 1024);
    writer.scaled(usage.hard_faults_per_s, 1.0);
    writer.varint(usage.private_bytes / (1024 * 1024));
    writer.varint(u64::from(usage.ready_threads));
    writer.varint(u64::from(usage.threads));
    writer.scaled(usage.gpu_percent, 10.0);
    writer.varint(usage.gpu_memory_bytes / (1024 * 1024));
}

fn read_usage(reader: &mut Reader) -> Option<ProcUsage> {
    Some(ProcUsage {
        cpu_percent: reader.scaled(100.0)?,
        read_bytes_per_s: reader.varint()? as f32 * 1024.0,
        write_bytes_per_s: reader.varint()? as f32 * 1024.0,
        hard_faults_per_s: reader.scaled(1.0)?,
        private_bytes: reader.varint()? * 1024 * 1024,
        // Omitted from recordings because the memory map uses only live values.
        private_working_set: 0,
        ready_threads: u32::try_from(reader.varint()?).ok()?,
        threads: u32::try_from(reader.varint()?).ok()?,
        gpu_percent: reader.scaled(10.0)?,
        gpu_memory_bytes: reader.varint()? * 1024 * 1024,
        // Stored in a separate section after the frame when captured.
        net_received_per_s: 0.0,
        net_sent_per_s: 0.0,
    })
}

/// `version` selects the file format. Format 4 adds IDs without drive letters, 5 marks missing GPU
/// values and 6 stores all GPUs. Earlier versions store only the primary GPU.
fn write_frame(writer: &mut Writer, frame: &Frame, version: u8) {
    let labels = version >= 4;
    // Older formats used zero for missing readings.
    let gpu_missing = if version >= 5 { -1.0 } else { 0.0 };
    let bytes_missing = if version >= 5 { MISSING_BYTES } else { 0 };
    writer.u8(TAG_FRAME);
    writer.varint(frame.time_ms);
    writer.f32(frame.interval_s);
    let system = &frame.system;
    writer.f32(system.cpu_percent);
    writer.varint(system.cpu_cores.len() as u64);
    for core in &system.cpu_cores {
        writer.scaled(*core, 1.0);
    }
    writer.f32(system.cpu_mhz);
    writer.f32(system.cpu_limit_percent);
    writer.f32(system.thermal_zone_c.unwrap_or(-1000.0));
    writer.f32(system.net_down_per_s);
    writer.f32(system.net_up_per_s);
    writer.f32(system.dpc_percent);
    writer.f32(system.interrupt_percent);
    writer.varint(u64::from(system.logical_cpus));
    writer.varint(u64::from(system.ready_threads));
    writer.varint(system.memory_available_bytes);
    writer.varint(system.memory_total_bytes);
    writer.varint(system.commit_used_bytes);
    writer.varint(system.commit_limit_bytes);
    writer.f32(system.pages_in_per_s);
    writer.f32(system.pages_out_per_s);
    writer.varint(system.disks.len() as u64);
    for disk in &system.disks {
        writer.u8(drive_letter(&disk.label).unwrap_or(b'?'));
        writer.f32(disk.latency_ms);
        writer.f32(disk.queue);
        writer.f32(disk.transfers_per_s);
        writer.f32(disk.read_per_s);
        writer.f32(disk.write_per_s);
        writer.f32(disk.free_percent.unwrap_or(MISSING));
        writer.f32(disk.busy_percent);
    }
    let write_gpu = |writer: &mut Writer, gpu: &GpuMetric| {
        writer.f32(gpu.utilization_percent.unwrap_or(gpu_missing));
        writer.f32(gpu.temperature_c.unwrap_or(gpu_missing));
        writer.f32(gpu.fan_percent.unwrap_or(-1.0));
        writer.f32(gpu.power_w.unwrap_or(-1.0));
        writer.varint(gpu.memory_used_bytes.unwrap_or(bytes_missing));
        writer.varint(gpu.memory_total_bytes.unwrap_or(bytes_missing));
    };
    if version >= 6 {
        writer.varint((system.gpus.len() as u64) << 1 | u64::from(system.gpu_main_only));
        for gpu in &system.gpus {
            write_gpu(writer, gpu);
            writer.varint(gpu.shared_used_bytes.unwrap_or(MISSING_BYTES));
        }
    } else {
        match system.main_gpu() {
            Some(gpu) => {
                writer.u8(1);
                write_gpu(writer, &gpu);
            }
            None => writer.u8(0),
        }
    }
    let probes = &system.probes;
    writer.f32(probes.sched_normal_ms);
    writer.f32(probes.sched_high_ms);
    writer.f32(probes.io_ms);
    writer.f32(probes.ui_ms);
    writer.varint(u64::from(probes.hung_pid.unwrap_or(0)));
    writer.varint(u64::from(probes.blocked_by_pid.unwrap_or(0)));
    writer.varint(u64::from(probes.foreground_pid.unwrap_or(0)));
    writer.f32(system.process_starts_per_s);
    writer.u8(u8::from(system.starts_exact));
    writer.varint(u64::from(system.events_lost));

    writer.varint(frame.usage.len() as u64);
    for (key, usage) in &frame.usage {
        write_key(writer, key);
        write_usage(writer, usage);
    }
    writer.varint(frame.churn.len() as u64);
    for group in &frame.churn {
        match &group.parent {
            Some(parent) => {
                writer.u8(1);
                write_key(writer, parent);
            }
            None => writer.u8(0),
        }
        writer.text(&group.name);
        writer.varint(u64::from(group.count));
        writer.f32(group.cpu_percent);
    }
    if frame.system.net_per_process {
        write_net(writer, frame);
    }
    if version >= 8 && !frame.gpu_loads.is_empty() {
        write_gpu_loads(writer, frame);
    }
    if let Some(sensors) = &frame.system.sensors {
        write_sensors(writer, frame.time_ms, sensors);
    }
    if labels
        && frame
            .system
            .disks
            .iter()
            .any(|disk| drive_letter(&disk.label).is_none())
    {
        writer.u8(TAG_DISKS);
        writer.varint(frame.time_ms);
        writer.varint(frame.system.disks.len() as u64);
        for disk in &frame.system.disks {
            writer.text(&disk.label);
        }
    }
}

/// A single ASCII letter encoded as a byte, as stored in older files.
fn drive_letter(label: &str) -> Option<u8> {
    match label.as_bytes() {
        [letter] if letter.is_ascii_alphabetic() => Some(*letter),
        _ => None,
    }
}

/// Timestamp and disk IDs.
fn read_disks(reader: &mut Reader) -> Option<(u64, Vec<String>)> {
    let time_ms = reader.varint()?;
    let count = reader.varint()?;
    let mut labels = Vec::new();
    for _ in 0..count.min(reader.remaining() as u64) {
        labels.push(reader.text()?);
    }
    Some((time_ms, labels))
}

fn write_net(writer: &mut Writer, frame: &Frame) {
    writer.u8(TAG_NET);
    writer.varint(frame.time_ms);
    let busy: Vec<_> = frame
        .usage
        .iter()
        .filter(|(_, usage)| usage.net_received_per_s + usage.net_sent_per_s >= 1.0)
        .collect();
    writer.varint(busy.len() as u64);
    for (key, usage) in busy {
        write_key(writer, key);
        writer.varint(usage.net_received_per_s as u64);
        writer.varint(usage.net_sent_per_s as u64);
    }
}

fn write_gpu_loads(writer: &mut Writer, frame: &Frame) {
    writer.u8(TAG_GPU_LOADS);
    writer.varint(frame.time_ms);
    let cards = frame.system.gpus.len().min(GPU_CARDS);
    writer.varint(cards as u64);
    writer.varint(frame.gpu_loads.len() as u64);
    for (key, loads) in &frame.gpu_loads {
        write_key(writer, key);
        for load in &loads[..cards] {
            writer.scaled(*load, 10.0);
        }
    }
}

/// Timestamp and per-process loads.
fn read_gpu_loads(reader: &mut Reader) -> Option<(u64, Vec<(ProcKey, GpuLoads)>)> {
    let time_ms = reader.varint()?;
    let cards = usize::try_from(reader.varint()?).ok()?;
    let count = reader.varint()?;
    let mut rows = Vec::new();
    for _ in 0..count {
        let key = read_key(reader)?;
        let mut loads = GpuLoads::default();
        for load in loads.get_mut(..cards)? {
            *load = reader.scaled(10.0)?;
        }
        rows.push((key, loads));
    }
    Some((time_ms, rows))
}

/// Bytes received and sent per second by one process.
type NetRow = (ProcKey, f32, f32);

/// Timestamp and per-process traffic.
fn read_net(reader: &mut Reader) -> Option<(u64, Vec<NetRow>)> {
    let time_ms = reader.varint()?;
    let count = reader.varint()?;
    let mut rows = Vec::new();
    for _ in 0..count {
        let key = read_key(reader)?;
        let received = reader.varint()? as f32;
        let sent = reader.varint()? as f32;
        rows.push((key, received, sent));
    }
    Some((time_ms, rows))
}

fn write_sensors(writer: &mut Writer, time_ms: u64, sensors: &SensorMetric) {
    writer.u8(TAG_SENSORS);
    writer.varint(time_ms);
    writer.f32(sensors.cpu_c.unwrap_or(MISSING));
    writer.varint(sensors.ccd_c.len() as u64);
    for ccd in &sensors.ccd_c {
        writer.f32(*ccd);
    }
    writer.f32(sensors.cpu_power_w.unwrap_or(MISSING));
    writer.f32(sensors.board_c.unwrap_or(MISSING));
    writer.varint(sensors.fans.len() as u64);
    for fan in &sensors.fans {
        writer.text(&fan.name);
        writer.f32(fan.rpm);
        writer.f32(fan.percent.unwrap_or(MISSING));
    }
}

fn read_sensors(reader: &mut Reader) -> Option<(u64, SensorMetric)> {
    let present = |value: f32| (value > MISSING + 1.0).then_some(value);
    let time_ms = reader.varint()?;
    let cpu_c = present(reader.f32()?);
    let ccds = usize::try_from(reader.varint()?).ok()?;
    let mut ccd_c = Vec::with_capacity(ccds.min(64));
    for _ in 0..ccds {
        ccd_c.push(reader.f32()?);
    }
    let cpu_power_w = present(reader.f32()?);
    let board_c = present(reader.f32()?);
    let fans = usize::try_from(reader.varint()?).ok()?;
    let mut list = Vec::with_capacity(fans.min(64));
    for _ in 0..fans {
        list.push(FanMetric {
            name: reader.text()?,
            rpm: reader.f32()?,
            percent: present(reader.f32()?),
        });
    }
    Some((
        time_ms,
        SensorMetric {
            cpu_c,
            ccd_c,
            cpu_power_w,
            board_c,
            fans: list,
        },
    ))
}

fn read_frame(reader: &mut Reader, version: u8) -> Option<Frame> {
    let time_ms = reader.varint()?;
    let interval_s = reader.f32()?;
    let cpu_percent = reader.f32()?;
    let core_count = usize::try_from(reader.varint()?).ok()?;
    let mut cpu_cores = Vec::with_capacity(core_count.min(1024));
    for _ in 0..core_count {
        cpu_cores.push(reader.scaled(1.0)?);
    }
    let cpu_mhz = reader.f32()?;
    let cpu_limit_percent = reader.f32()?;
    let thermal = reader.f32()?;
    let net_down_per_s = reader.f32()?;
    let net_up_per_s = reader.f32()?;
    let mut system = SystemMetric {
        cpu_percent,
        cpu_cores,
        cpu_mhz,
        cpu_limit_percent,
        thermal_zone_c: (thermal > -999.0).then_some(thermal),
        net_down_per_s,
        net_up_per_s,
        dpc_percent: reader.f32()?,
        interrupt_percent: reader.f32()?,
        logical_cpus: u32::try_from(reader.varint()?).ok()?,
        ready_threads: u32::try_from(reader.varint()?).ok()?,
        memory_available_bytes: reader.varint()?,
        memory_total_bytes: reader.varint()?,
        commit_used_bytes: reader.varint()?,
        commit_limit_bytes: reader.varint()?,
        pages_in_per_s: reader.f32()?,
        pages_out_per_s: reader.f32()?,
        ..SystemMetric::default()
    };
    let disks = usize::try_from(reader.varint()?).ok()?;
    for _ in 0..disks.min(reader.remaining()) {
        system.disks.push(DiskMetric {
            label: char::from(reader.u8()?).to_string(),
            latency_ms: reader.f32()?,
            queue: reader.f32()?,
            transfers_per_s: reader.f32()?,
            read_per_s: reader.f32()?,
            write_per_s: reader.f32()?,
            free_percent: Some(reader.f32()?).filter(|value| *value != MISSING),
            busy_percent: reader.f32()?,
        });
    }
    let bytes = |value: u64| (value != MISSING_BYTES).then_some(value);
    let read_gpu = |reader: &mut Reader| -> Option<GpuMetric> {
        let utilization_percent = reader.f32()?;
        let temperature_c = reader.f32()?;
        let fan = reader.f32()?;
        let power = reader.f32()?;
        Some(GpuMetric {
            utilization_percent: (utilization_percent >= 0.0).then_some(utilization_percent),
            temperature_c: (temperature_c >= 0.0).then_some(temperature_c),
            fan_percent: (fan >= 0.0).then_some(fan),
            power_w: (power >= 0.0).then_some(power),
            memory_used_bytes: bytes(reader.varint()?),
            memory_total_bytes: bytes(reader.varint()?),
            shared_used_bytes: None,
        })
    };
    if version >= 6 {
        let head = reader.varint()?;
        let count = usize::try_from(head >> 1).ok()?;
        system.gpu_main_only = head & 1 == 1;
        for _ in 0..count.min(reader.remaining()) {
            let mut gpu = read_gpu(reader)?;
            gpu.shared_used_bytes = bytes(reader.varint()?);
            system.gpus.push(gpu);
        }
    } else if reader.u8()? == 1 {
        system.gpus.push(read_gpu(reader)?);
        // The primary GPU at the time of recording. Its current adapter index is unknown.
        system.gpu_main_only = true;
    }
    system.probes = ProbeMetric {
        sched_normal_ms: reader.f32()?,
        sched_high_ms: reader.f32()?,
        io_ms: reader.f32()?,
        ui_ms: reader.f32()?,
        hung_pid: u32::try_from(reader.varint()?).ok().filter(|pid| *pid != 0),
        blocked_by_pid: u32::try_from(reader.varint()?).ok().filter(|pid| *pid != 0),
        foreground_pid: u32::try_from(reader.varint()?).ok().filter(|pid| *pid != 0),
    };
    system.process_starts_per_s = reader.f32()?;
    system.starts_exact = reader.u8()? != 0;
    system.events_lost = u32::try_from(reader.varint()?).ok()?;

    let rows = usize::try_from(reader.varint()?).ok()?;
    let mut usage = Vec::with_capacity(rows.min(4096));
    for _ in 0..rows {
        usage.push((read_key(reader)?, read_usage(reader)?));
    }
    let groups = usize::try_from(reader.varint()?).ok()?;
    let mut churn = Vec::with_capacity(groups.min(4096));
    for _ in 0..groups {
        let parent = match reader.u8()? {
            0 => None,
            _ => Some(read_key(reader)?),
        };
        churn.push(ChurnGroup {
            parent,
            name: reader.text()?,
            count: u32::try_from(reader.varint()?).ok()?,
            cpu_percent: reader.f32()?,
        });
    }
    Some(Frame {
        time_ms,
        interval_s,
        system,
        usage,
        churn,
        // Stored in a separate section after the frame.
        gpu_loads: Vec::new(),
    })
}

/// Hourly recording files with age and size limits.
pub struct Recorder {
    dir: PathBuf,
    /// Hour, file and format version.
    file: Option<(u64, File, u8)>,
    /// Processes written to this file, each with its parent.
    written_metas: HashMap<ProcKey, Option<ProcKey>>,
    pending: Writer,
    pending_frames: usize,
    retention_ms: u64,
    /// Size limit for this directory. With a shared budget, siblings take their share first.
    max_bytes: u64,
    /// Share the limit with sibling directories, e.g. one per boot.
    shared_budget: Option<u64>,
}

/// Disk usage and most recent recording hour in a directory.
fn usage_of(dir: &Path) -> (u64, u64) {
    let files = list_files(dir);
    let size = files
        .iter()
        .map(|(_, path)| fs::metadata(path).map_or(0, |meta| meta.len()))
        .sum();
    (size, files.last().map_or(0, |(hour, _)| *hour))
}

/// Prunes sibling recordings of `current` under `root`. Remove expired recordings first, then the
/// oldest until siblings use at most half of `max_bytes`. Leave directories without recordings
/// untouched. Returns the remaining sibling usage.
pub fn prune_siblings(
    root: &Path,
    current: &Path,
    now_ms: u64,
    retention_ms: u64,
    max_bytes: u64,
) -> io::Result<u64> {
    let oldest_hour = file_hour(now_ms.saturating_sub(retention_ms));
    let mut others = Vec::new();
    let Ok(entries) = fs::read_dir(root) else {
        return Ok(0);
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path == current || !path.is_dir() || list_files(&path).is_empty() {
            continue;
        }
        let (size, newest) = usage_of(&path);
        if newest < oldest_hour {
            fs::remove_dir_all(&path)?;
        } else {
            others.push((newest, size, path));
        }
    }
    others.sort();
    let mut total: u64 = others.iter().map(|(_, size, _)| size).sum();
    for (_, size, path) in &others {
        if total <= max_bytes / 2 {
            break;
        }
        fs::remove_dir_all(path)?;
        total -= size;
    }
    Ok(total)
}

fn file_hour(time_ms: u64) -> u64 {
    time_ms / MS_PER_HOUR
}

fn hour_path(dir: &Path, hour: u64) -> PathBuf {
    dir.join(format!("{hour:010}.{FILE_EXTENSION}"))
}

fn file_version(path: &Path) -> Option<u8> {
    let mut version = [0u8; 1];
    File::open(path).ok()?.read_exact(&mut version).ok()?;
    Some(version[0])
}

/// Lists recording files with their hours, oldest first.
fn list_files(dir: &Path) -> Vec<(u64, PathBuf)> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<(u64, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension().and_then(|value| value.to_str()) != Some(FILE_EXTENSION) {
                return None;
            }
            let hour = path.file_stem()?.to_str()?.parse().ok()?;
            Some((hour, path))
        })
        .collect();
    files.sort();
    files
}

impl Recorder {
    pub fn open(dir: impl Into<PathBuf>) -> io::Result<Self> {
        Self::with_limits(dir, DEFAULT_RETENTION_MS, DEFAULT_MAX_BYTES)
    }

    /// Like [`Recorder::with_limits`], sharing `max_bytes` with sibling directories such as
    /// recordings from earlier boots. On open and at each new hour, remove expired siblings, then
    /// prune the oldest until siblings use at most half the budget. This directory gets the
    /// remainder.
    pub fn with_shared_budget(
        dir: impl Into<PathBuf>,
        retention_ms: u64,
        max_bytes: u64,
    ) -> io::Result<Self> {
        let dir = dir.into();
        fs::create_dir_all(&dir)?;
        let mut recorder = Self {
            dir,
            file: None,
            written_metas: HashMap::new(),
            pending: Writer::default(),
            pending_frames: 0,
            retention_ms,
            max_bytes,
            shared_budget: Some(max_bytes),
        };
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_millis() as u64);
        recorder.prune(now_ms)?;
        Ok(recorder)
    }

    pub fn with_limits(
        dir: impl Into<PathBuf>,
        retention_ms: u64,
        max_bytes: u64,
    ) -> io::Result<Self> {
        let dir = dir.into();
        fs::create_dir_all(&dir)?;
        let mut recorder = Self {
            dir,
            file: None,
            written_metas: HashMap::new(),
            pending: Writer::default(),
            pending_frames: 0,
            retention_ms,
            max_bytes,
            shared_budget: None,
        };
        // Account for files from earlier runs immediately, even before the next hour.
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_millis() as u64);
        recorder.prune(now_ms)?;
        Ok(recorder)
    }

    /// Records a frame and writes process metadata only on first appearance in each file.
    pub fn record(
        &mut self,
        frame: &Frame,
        meta: impl FnMut(&ProcKey) -> Option<ProcMeta>,
    ) -> io::Result<()> {
        self.record_with(frame, meta, |_| Vec::new())
    }

    /// Like [`Recorder::record`]. `evidence` names further processes that show which agent session
    /// a process belongs to, so that readers of the recording reach the same result.
    pub fn record_with(
        &mut self,
        frame: &Frame,
        mut meta: impl FnMut(&ProcKey) -> Option<ProcMeta>,
        mut evidence: impl FnMut(&ProcKey) -> Vec<ProcKey>,
    ) -> io::Result<()> {
        let hour = file_hour(frame.time_ms);
        if self.file.as_ref().is_some_and(|(open, _, _)| *open != hour) {
            self.flush()?;
            self.file = None;
            self.written_metas.clear();
            self.prune(frame.time_ms)?;
        }
        if self.file.is_none() {
            let path = hour_path(&self.dir, hour);
            // Continue readable older files in their original format. Replace only unreadable
            // files.
            let existing = file_version(&path);
            if existing.is_some_and(|version| !READABLE.contains(&version)) {
                fs::remove_file(&path)?;
            }
            let version = existing
                .filter(|version| READABLE.contains(version))
                .unwrap_or(FORMAT_VERSION);
            let new = !path.exists();
            let mut file = OpenOptions::new().create(true).append(true).open(path)?;
            if new {
                file.write_all(&[FORMAT_VERSION])?;
            }
            self.file = Some((hour, file, version));
        }

        let mut needed: Vec<ProcKey> = frame
            .usage
            .iter()
            .map(|(key, _)| *key)
            .chain(frame.churn.iter().filter_map(|group| group.parent))
            .collect();
        let version = self
            .file
            .as_ref()
            .map_or(FORMAT_VERSION, |(_, _, version)| *version);
        // Include ancestors to preserve agent attribution after a restart. Follow them even once
        // they are written: evidence for an idle ancestor can turn up later.
        let mut seen = HashSet::new();
        while let Some(key) = needed.pop() {
            if !seen.insert(key) {
                continue;
            }
            let parent = match self.written_metas.get(&key) {
                Some(parent) => *parent,
                None => {
                    // Retry missing entries on later frames by leaving them unmarked.
                    let Some(found) = meta(&key) else {
                        continue;
                    };
                    self.written_metas.insert(key, found.parent);
                    write_meta(&mut self.pending, &found, version);
                    found.parent
                }
            };
            needed.extend(parent);
            needed.extend(evidence(&key));
        }
        write_frame(&mut self.pending, frame, version);
        self.pending_frames += 1;
        if self.pending_frames >= FRAMES_PER_BLOCK {
            self.flush()?;
        }
        Ok(())
    }

    pub fn flush(&mut self) -> io::Result<()> {
        if self.pending.0.is_empty() {
            return Ok(());
        }
        let Some((_, file, _)) = &mut self.file else {
            return Ok(());
        };
        let compressed = lz4_flex::compress_prepend_size(&self.pending.0);
        let mut block = Vec::with_capacity(compressed.len() + 4);
        block.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
        block.extend_from_slice(&compressed);
        file.write_all(&block)?;
        self.pending.0.clear();
        self.pending_frames = 0;
        self.keep_size()
    }

    /// Enforce the limit after every block. Remove older files first, then restart the current hour
    /// if necessary, accepting a gap to stay within the budget.
    fn keep_size(&mut self) -> io::Result<()> {
        let current = self
            .file
            .as_ref()
            .map(|(hour, _, _)| hour_path(&self.dir, *hour));
        let files = list_files(&self.dir);
        let size = |path: &Path| fs::metadata(path).map_or(0, |meta| meta.len());
        let mut total: u64 = files.iter().map(|(_, path)| size(path)).sum();
        for (_, path) in &files {
            if total <= self.max_bytes {
                return Ok(());
            }
            if current.as_ref() == Some(path) {
                continue;
            }
            total -= size(path);
            fs::remove_file(path)?;
        }
        if total > self.max_bytes
            && let Some(path) = current
        {
            self.file = None;
            self.written_metas.clear();
            fs::remove_file(path)?;
        }
        Ok(())
    }

    /// Removes expired files, then the oldest files until usage is within the limit.
    fn prune(&mut self, now_ms: u64) -> io::Result<()> {
        if let Some(total) = self.shared_budget
            && let Some(root) = self.dir.parent()
        {
            let others = prune_siblings(root, &self.dir, now_ms, self.retention_ms, total)?;
            self.max_bytes = total.saturating_sub(others);
        }
        let oldest_hour = file_hour(now_ms.saturating_sub(self.retention_ms));
        let mut remaining = Vec::new();
        for (hour, path) in list_files(&self.dir) {
            if hour < oldest_hour {
                fs::remove_file(&path)?;
            } else {
                let size = fs::metadata(&path).map_or(0, |meta| meta.len());
                remaining.push((path, size));
            }
        }
        let mut total: u64 = remaining.iter().map(|(_, size)| size).sum();
        for (path, size) in &remaining {
            if total <= self.max_bytes {
                break;
            }
            fs::remove_file(path)?;
            total -= size;
        }
        Ok(())
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        let _ = self.flush();
    }
}

/// Contents of a recording.
#[derive(Default)]
pub struct Recording {
    pub frames: Vec<Frame>,
    pub metas: HashMap<ProcKey, ProcMeta>,
}

/// Reads all frames in the time window, skipping corrupt file tails.
pub fn load(dir: &Path, from_ms: u64, to_ms: u64) -> Recording {
    let mut recording = Recording::default();
    scan(dir, from_ms, to_ms, |item| {
        match item {
            Item::Meta(meta) => {
                recording.metas.insert(meta.key, meta);
            }
            Item::Frame(frame) => recording.frames.push(*frame),
        }
        ControlFlow::Continue(())
    });
    recording.frames.sort_by_key(|frame| frame.time_ms);
    recording
}

/// A single entry read from a recording.
pub enum Item {
    Meta(ProcMeta),
    /// Box the frame because it is much larger than process metadata.
    Frame(Box<Frame>),
}

/// Streams entries in file order, holding at most one block in compressed and decompressed form.
/// Returns metadata regardless of time and frames only within the requested window. Reading stops
/// as soon as the callback returns `Break`.
pub fn scan(dir: &Path, from_ms: u64, to_ms: u64, mut item: impl FnMut(Item) -> ControlFlow<()>) {
    let first_hour = file_hour(from_ms);
    let last_hour = file_hour(to_ms);
    for (hour, path) in list_files(dir) {
        if hour < first_hour || hour > last_hour {
            continue;
        }
        let Ok(file) = File::open(&path) else {
            continue;
        };
        if scan_file(io::BufReader::new(file), from_ms, to_ms, &mut item).is_break() {
            return;
        }
    }
}

fn scan_file(
    mut file: impl Read,
    from_ms: u64,
    to_ms: u64,
    item: &mut impl FnMut(Item) -> ControlFlow<()>,
) -> ControlFlow<()> {
    let mut version = [0u8; 1];
    if file.read_exact(&mut version).is_err() || !READABLE.contains(&version[0]) {
        return ControlFlow::Continue(());
    }
    let version = version[0];
    let mut block = Vec::new();
    loop {
        let mut prefix = [0u8; 4];
        if file.read_exact(&mut prefix).is_err() {
            return ControlFlow::Continue(());
        }
        let length = u32::from_le_bytes(prefix);
        if length > MAX_BLOCK {
            return ControlFlow::Continue(());
        }
        block.clear();
        if file
            .by_ref()
            .take(u64::from(length))
            .read_to_end(&mut block)
            .is_err()
            || block.len() != length as usize
        {
            return ControlFlow::Continue(());
        }
        // Validate the leading uncompressed size before allocating.
        let plain_length = block
            .get(..4)
            .and_then(|bytes| bytes.try_into().ok())
            .map_or(u32::MAX, u32::from_le_bytes);
        if plain_length > MAX_BLOCK {
            return ControlFlow::Continue(());
        }
        let Ok(plain) = lz4_flex::decompress_size_prepended(&block) else {
            return ControlFlow::Continue(());
        };
        decode_block(&plain, version, from_ms, to_ms, item)?;
    }
}

/// Entries such as network and sensor readings in a block extend the preceding frame. Emit a frame only once no more
/// entries can belong to it.
fn decode_block(
    plain: &[u8],
    version: u8,
    from_ms: u64,
    to_ms: u64,
    item: &mut impl FnMut(Item) -> ControlFlow<()>,
) -> ControlFlow<()> {
    let mut reader = Reader {
        data: plain,
        position: 0,
    };
    let mut pending: Option<Frame> = None;
    while let Some(tag) = reader.u8() {
        match tag {
            TAG_META => {
                let Some(meta) = read_meta(&mut reader, version) else {
                    break;
                };
                item(Item::Meta(meta))?;
            }
            TAG_FRAME => {
                let Some(frame) = read_frame(&mut reader, version) else {
                    break;
                };
                if let Some(done) = pending.take() {
                    item(Item::Frame(Box::new(done)))?;
                }
                if (from_ms..=to_ms).contains(&frame.time_ms) {
                    pending = Some(frame);
                }
            }
            TAG_NET => {
                let Some((time_ms, rows)) = read_net(&mut reader) else {
                    break;
                };
                if let Some(frame) = pending.as_mut()
                    && frame.time_ms == time_ms
                {
                    frame.system.net_per_process = true;
                    for (key, received, sent) in rows {
                        if let Some((_, usage)) = frame
                            .usage
                            .iter_mut()
                            .find(|(candidate, _)| *candidate == key)
                        {
                            usage.net_received_per_s = received;
                            usage.net_sent_per_s = sent;
                        }
                    }
                }
            }
            TAG_GPU_LOADS => {
                let Some((time_ms, rows)) = read_gpu_loads(&mut reader) else {
                    break;
                };
                if let Some(frame) = pending.as_mut()
                    && frame.time_ms == time_ms
                {
                    frame.gpu_loads = rows;
                }
            }
            TAG_SENSORS => {
                let Some((time_ms, sensors)) = read_sensors(&mut reader) else {
                    break;
                };
                if let Some(frame) = pending.as_mut()
                    && frame.time_ms == time_ms
                {
                    frame.system.sensors = Some(sensors);
                }
            }
            TAG_DISKS => {
                let Some((time_ms, labels)) = read_disks(&mut reader) else {
                    break;
                };
                if let Some(frame) = pending.as_mut()
                    && frame.time_ms == time_ms
                    && frame.system.disks.len() == labels.len()
                {
                    for (disk, label) in frame.system.disks.iter_mut().zip(labels) {
                        disk.label = label;
                    }
                }
            }
            _ => break,
        }
    }
    if let Some(done) = pending {
        item(Item::Frame(Box::new(done)))?;
    }
    ControlFlow::Continue(())
}

#[cfg(test)]
mod tests {
    use super::{
        MS_PER_HOUR, Recorder, hour_path, list_files, list_recordings, load, prune_siblings,
        usage_of,
    };
    use mon_model::{
        AgentSession, ChurnGroup, DiskMetric, FanMetric, Frame, GpuMetric, Inherited, ProbeMetric,
        ProcKey, ProcMeta, ProcUsage, SensorMetric, SystemMetric,
    };
    use std::path::PathBuf;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("mon-rec-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn inventory_matches_recorded_files_and_tracks_growth_and_removal() {
        let dir = TempDir::new("inventory");
        let mut recorder = Recorder::open(&dir.0).expect("Recorder");
        recorder
            .record(&frame(MS_PER_HOUR, &[1]), |_| Some(meta(1, None)))
            .expect("Frame");
        recorder.flush().expect("Flush");
        recorder
            .record(&frame(2 * MS_PER_HOUR, &[1]), |_| Some(meta(1, None)))
            .expect("Frame");
        recorder.flush().expect("Flush");
        std::fs::write(dir.0.join("notes.txt"), b"unrelated").expect("Fremddatei");
        std::fs::write(dir.0.join("invalid.monrec"), b"invalid").expect("Fremddatei");
        std::fs::create_dir(dir.0.join("0000000003.monrec")).expect("Verzeichnis");

        let files = list_recordings(&dir.0).expect("Bestand");
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].path.file_name().unwrap(), "0000000002.monrec");
        for file in &files {
            assert!(file.path.is_absolute());
            assert_eq!(
                file.size_bytes,
                std::fs::metadata(&file.path).unwrap().len()
            );
            assert!(file.size_bytes > 1);
        }
        recorder
            .record(&frame(2 * MS_PER_HOUR + 1000, &[1]), |_| {
                Some(meta(1, None))
            })
            .expect("Frame");
        recorder.flush().expect("Flush");
        let updated = list_recordings(&dir.0).expect("Aktualisiert");
        assert!(updated[0].size_bytes > files[0].size_bytes);
        std::fs::remove_file(&files[1].path).expect("Alte Datei entfernen");
        assert_eq!(list_recordings(&dir.0).unwrap().len(), 1);
    }

    #[test]
    fn inventory_distinguishes_empty_storage_from_access_errors() {
        let dir = TempDir::new("inventory-empty");
        assert!(list_recordings(&dir.0).unwrap().is_empty());
        std::fs::create_dir_all(&dir.0).unwrap();
        assert!(list_recordings(&dir.0).unwrap().is_empty());
        let not_a_directory = dir.0.join("file");
        std::fs::write(&not_a_directory, b"file").unwrap();
        assert!(list_recordings(&not_a_directory).is_err());
    }

    fn key(pid: u32) -> ProcKey {
        ProcKey {
            pid,
            start_time: 1000 + u64::from(pid),
        }
    }

    fn meta(pid: u32, parent: Option<u32>) -> ProcMeta {
        ProcMeta {
            key: key(pid),
            parent: parent.map(key),
            parent_pid: parent.unwrap_or(0),
            name: format!("proc{pid}.exe"),
            session: 1,
            command: Some(format!("proc{pid} --flag")),
            directory: None,
            inherited: Default::default(),
        }
    }

    fn frame(time_ms: u64, pids: &[u32]) -> Frame {
        Frame {
            time_ms,
            interval_s: 1.0,
            system: SystemMetric {
                cpu_percent: 42.5,
                dpc_percent: 1.5,
                interrupt_percent: 0.5,
                logical_cpus: 32,
                ready_threads: 3,
                memory_available_bytes: 1 << 34,
                memory_total_bytes: 1 << 36,
                commit_used_bytes: 1 << 35,
                commit_limit_bytes: 1 << 36,
                pages_in_per_s: 12.0,
                pages_out_per_s: 3.0,
                disks: vec![
                    DiskMetric {
                        label: "C".to_string(),
                        latency_ms: 0.5,
                        queue: 2.0,
                        transfers_per_s: 900.0,
                        read_per_s: 1000.0,
                        write_per_s: 2000.0,
                        free_percent: Some(30.0),
                        busy_percent: 5.0,
                    },
                    DiskMetric {
                        label: "nvme0n1".to_string(),
                        latency_ms: 0.2,
                        free_percent: None,
                        busy_percent: 3.0,
                        ..DiskMetric::default()
                    },
                ],
                cpu_cores: vec![10.0, 20.0],
                cpu_mhz: 5000.0,
                cpu_limit_percent: 100.0,
                thermal_zone_c: Some(47.0),
                net_down_per_s: 123.0,
                net_up_per_s: 45.0,
                // An integrated GPU without dedicated memory alongside a discrete GPU.
                gpus: vec![
                    GpuMetric {
                        utilization_percent: Some(4.0),
                        shared_used_bytes: Some(1 << 28),
                        ..GpuMetric::default()
                    },
                    GpuMetric {
                        utilization_percent: Some(30.0),
                        temperature_c: Some(55.0),
                        fan_percent: Some(40.0),
                        power_w: None,
                        memory_used_bytes: Some(1 << 30),
                        memory_total_bytes: Some(1 << 34),
                        shared_used_bytes: Some(1 << 20),
                    },
                ],
                gpu_main_only: false,
                sensors: Some(SensorMetric {
                    cpu_c: Some(54.9),
                    ccd_c: vec![41.9, 57.1],
                    cpu_power_w: None,
                    board_c: Some(28.0),
                    fans: vec![FanMetric {
                        name: "CPU Fan".to_string(),
                        rpm: 1453.0,
                        percent: Some(38.0),
                    }],
                }),
                probes: ProbeMetric {
                    sched_normal_ms: 1.5,
                    sched_high_ms: 0.5,
                    io_ms: 0.25,
                    ui_ms: 2.0,
                    hung_pid: Some(77),
                    blocked_by_pid: Some(88),
                    foreground_pid: None,
                },
                process_starts_per_s: 4.0,
                starts_exact: true,
                events_lost: 9,
                net_per_process: true,
            },
            usage: pids
                .iter()
                .map(|pid| {
                    (
                        key(*pid),
                        ProcUsage {
                            cpu_percent: 12.34,
                            read_bytes_per_s: 2048.0,
                            write_bytes_per_s: 4096.0,
                            hard_faults_per_s: 3.0,
                            private_bytes: 5 * 1024 * 1024,
                            private_working_set: 0,
                            ready_threads: 1,
                            threads: 8,
                            gpu_percent: 12.5,
                            gpu_memory_bytes: 3 * 1024 * 1024,
                            net_received_per_s: 150_000.0,
                            net_sent_per_s: 3_000.0,
                        },
                    )
                })
                .collect(),
            churn: vec![ChurnGroup {
                parent: Some(key(1)),
                name: "pytest".to_string(),
                count: 12,
                cpu_percent: 7.5,
            }],
            gpu_loads: pids
                .iter()
                .map(|pid| (key(*pid), [4.0, 12.5, 0.0, 0.0]))
                .collect(),
        }
    }

    const BASE: u64 = 500 * MS_PER_HOUR;

    #[test]
    fn meta_that_arrives_late_is_still_written() {
        let dir = TempDir::new("late-meta");
        let mut recorder = Recorder::open(&dir.0).expect("Recorder");
        let wanted = key(42);
        let late = ProcMeta {
            key: wanted,
            parent: None,
            parent_pid: 0,
            name: "spaet.exe".to_string(),
            session: 1,
            command: None,
            directory: None,
            inherited: Default::default(),
        };
        let time = 500 * MS_PER_HOUR;
        let frame = |offset: u64| Frame {
            time_ms: time + offset,
            interval_s: 1.0,
            system: SystemMetric::default(),
            usage: vec![(wanted, ProcUsage::default())],
            churn: Vec::new(),
            gpu_loads: Vec::new(),
        };
        // The first frame arrives before the catalog entry. The second can resolve it.
        recorder.record(&frame(0), |_| None).expect("Frame");
        recorder
            .record(&frame(1000), |_| Some(late.clone()))
            .expect("Frame");
        recorder.flush().expect("flush");
        let recording = load(&dir.0, time, time + 2000);
        assert_eq!(recording.frames.len(), 2);
        assert_eq!(recording.metas.get(&wanted), Some(&late));
    }

    #[test]
    fn agent_sessions_are_recorded_with_their_evidence() {
        let dir = TempDir::new("sessions");
        let session = AgentSession {
            agent: "claude".to_string(),
            id: "session-0001".to_string(),
        };
        let with = |pid, parent, sessions: Vec<AgentSession>, partial| ProcMeta {
            inherited: Inherited { sessions, partial },
            ..meta(pid, parent)
        };
        let known = [
            with(1, None, Vec::new(), false),
            with(2, Some(1), vec![session.clone()], false),
            with(3, None, Vec::new(), true),
        ];
        let lookup = |key: &ProcKey| known.iter().find(|meta| meta.key == *key).cloned();
        let mut recorder = Recorder::open(&dir.0).expect("Recorder");
        // The evidence turns up one frame after the process.
        recorder
            .record(&frame(BASE, &[3]), lookup)
            .expect("schreiben");
        recorder
            .record_with(&frame(BASE + 1000, &[3]), lookup, |wanted| {
                if *wanted == key(3) {
                    vec![key(2)]
                } else {
                    Vec::new()
                }
            })
            .expect("schreiben");
        recorder.flush().expect("flush");
        let read = load(&dir.0, BASE, BASE + 2000).metas;
        for meta in &known {
            assert_eq!(read.get(&meta.key), Some(meta), "mit Beleg und Eltern");
        }

        // An older file continues without sessions and stays readable.
        let mut writer = super::Writer::default();
        super::write_meta(&mut writer, &known[1], 6);
        let mut reader = super::Reader {
            data: &writer.0[1..],
            position: 0,
        };
        let old = super::read_meta(&mut reader, 6).expect("lesbar");
        assert_eq!(old.inherited, Inherited::default());
        assert_eq!(reader.remaining(), 0);
    }

    /// The agent of an idle program turns up while only a child of that program is active.
    #[test]
    fn evidence_for_an_idle_ancestor_is_recorded_when_it_turns_up() {
        let dir = TempDir::new("late-evidence");
        let known = [
            meta(1, None),
            meta(2, Some(1)),
            meta(3, None),
            meta(4, Some(3)),
        ];
        let lookup = |key: &ProcKey| known.iter().find(|meta| meta.key == *key).cloned();
        let mut recorder = Recorder::open(&dir.0).expect("Recorder");
        recorder
            .record(&frame(BASE, &[4]), lookup)
            .expect("schreiben");
        for second in 1..3 {
            recorder
                .record_with(&frame(BASE + second * 1000, &[4]), lookup, |wanted| {
                    if *wanted == key(3) {
                        vec![key(2)]
                    } else {
                        Vec::new()
                    }
                })
                .expect("schreiben");
        }
        recorder.flush().expect("flush");
        let mut written = Vec::new();
        super::scan(&dir.0, BASE, BASE + 5000, |item| {
            if let super::Item::Meta(meta) = item {
                written.push(meta.key.pid);
            }
            std::ops::ControlFlow::Continue(())
        });
        written.sort_unstable();
        assert_eq!(written, [1, 2, 3, 4], "jeder Prozess einmal");
    }

    #[test]
    fn round_trips_frames_and_metas() {
        let temp = TempDir::new("roundtrip");
        {
            let mut recorder = Recorder::open(&temp.0).expect("öffnen");
            for second in 0..25 {
                recorder
                    .record(&frame(BASE + second * 1000, &[1, 2]), |key| {
                        Some(meta(key.pid, (key.pid == 2).then_some(1)))
                    })
                    .expect("schreiben");
            }
        }
        let recording = load(&temp.0, BASE, BASE + MS_PER_HOUR);
        assert_eq!(recording.frames.len(), 25, "auch der letzte Teilblock");
        let first = &recording.frames[0];
        let original = frame(BASE, &[1, 2]);
        assert_eq!(first.system, original.system);
        assert_eq!(first.churn, original.churn);
        assert_eq!(first.usage[0].0, key(1));
        assert!((first.usage[0].1.cpu_percent - 12.34).abs() < 0.01);
        assert_eq!(first.usage[0].1.private_bytes, 5 * 1024 * 1024);
        assert_eq!(first.usage[0].1.read_bytes_per_s, 2048.0);
        assert_eq!(recording.metas.get(&key(2)), Some(&meta(2, Some(1))));
        assert_eq!(recording.metas.len(), 2);
    }

    #[test]
    fn sensors_stay_with_their_frame_and_may_be_missing() {
        let temp = TempDir::new("sensors");
        {
            let mut recorder = Recorder::open(&temp.0).expect("öffnen");
            for second in 0..6 {
                let mut item = frame(BASE + second * 1000, &[]);
                if second % 2 == 1 {
                    item.system.sensors = None;
                }
                recorder.record(&item, |_| None).expect("schreiben");
            }
        }
        // The first frame precedes the requested range. Its sensors must stay with it.
        let recording = load(&temp.0, BASE + 1000, BASE + 5000);
        let present: Vec<bool> = recording
            .frames
            .iter()
            .map(|item| item.system.sensors.is_some())
            .collect();
        assert_eq!(present, [false, true, false, true, false]);
        assert_eq!(
            recording.frames[1].system.sensors,
            frame(BASE, &[]).system.sensors
        );
    }

    #[test]
    fn writes_the_parent_chain_for_later_attribution() {
        let temp = TempDir::new("parents");
        {
            let mut recorder = Recorder::open(&temp.0).expect("öffnen");
            recorder
                .record(&frame(BASE, &[3]), |key| {
                    Some(match key.pid {
                        3 => meta(3, Some(2)),
                        2 => meta(2, Some(1)),
                        other => meta(other, None),
                    })
                })
                .expect("schreiben");
        }
        let recording = load(&temp.0, BASE, BASE + 1000);
        for pid in [1, 2, 3] {
            assert!(recording.metas.contains_key(&key(pid)), "PID {pid} fehlt");
        }
    }

    #[test]
    fn filters_by_time_range() {
        let temp = TempDir::new("range");
        {
            let mut recorder = Recorder::open(&temp.0).expect("öffnen");
            for second in 0..10 {
                recorder
                    .record(&frame(BASE + second * 1000, &[]), |_| None)
                    .expect("schreiben");
            }
        }
        let recording = load(&temp.0, BASE + 3000, BASE + 5000);
        assert_eq!(recording.frames.len(), 3);
    }

    #[test]
    fn ignores_a_truncated_tail_after_a_crash() {
        let temp = TempDir::new("truncated");
        {
            let mut recorder = Recorder::open(&temp.0).expect("öffnen");
            for second in 0..20 {
                recorder
                    .record(&frame(BASE + second * 1000, &[1]), |_| None)
                    .expect("schreiben");
            }
        }
        let (_, path) = list_files(&temp.0).pop().expect("Datei");
        let mut data = std::fs::read(&path).expect("lesen");
        let healthy_blocks_end = data.len();
        data.truncate(healthy_blocks_end - 20);
        std::fs::write(&path, data).expect("schreiben");

        let recording = load(&temp.0, BASE, BASE + MS_PER_HOUR);
        assert_eq!(recording.frames.len(), 10, "nur der intakte erste Block");
    }

    #[test]
    fn a_file_from_an_older_format_does_not_swallow_new_frames() {
        let temp = TempDir::new("oldformat");
        std::fs::create_dir_all(&temp.0).expect("Verzeichnis");
        let hour = BASE / MS_PER_HOUR;
        std::fs::write(temp.0.join(format!("{hour:010}.monrec")), [0u8, 1, 2, 3])
            .expect("schreiben");
        {
            let mut recorder = Recorder::open(&temp.0).expect("öffnen");
            recorder
                .record(&frame(BASE, &[1]), |_| None)
                .expect("schreiben");
        }
        assert_eq!(load(&temp.0, BASE, BASE + 1000).frames.len(), 1);
    }

    #[test]
    fn survives_garbage_files() {
        let temp = TempDir::new("garbage");
        std::fs::create_dir_all(&temp.0).expect("Verzeichnis");
        let hour = BASE / MS_PER_HOUR;
        let path = temp.0.join(format!("{hour:010}.monrec"));
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut data = vec![1u8];
        for _ in 0..4096 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            data.push(state as u8);
        }
        std::fs::write(&path, data).expect("schreiben");
        let recording = load(&temp.0, BASE, BASE + MS_PER_HOUR);
        assert!(recording.frames.is_empty());
    }

    #[test]
    fn enforces_retention_and_size_limit() {
        let temp = TempDir::new("prune");
        {
            let mut recorder =
                Recorder::with_limits(&temp.0, 2 * MS_PER_HOUR, u64::MAX).expect("öffnen");
            for hour in 0..5 {
                recorder
                    .record(&frame(BASE + hour * MS_PER_HOUR, &[1]), |_| None)
                    .expect("schreiben");
            }
        }
        let hours: Vec<u64> = list_files(&temp.0)
            .into_iter()
            .map(|(hour, _)| hour)
            .collect();
        let last = (BASE + 4 * MS_PER_HOUR) / MS_PER_HOUR;
        assert_eq!(hours, vec![last - 2, last - 1, last]);

        let temp = TempDir::new("prune-size");
        {
            let mut recorder =
                Recorder::with_limits(&temp.0, 100 * MS_PER_HOUR, 1).expect("öffnen");
            for hour in 0..3 {
                recorder
                    .record(&frame(BASE + hour * MS_PER_HOUR, &[1]), |_| None)
                    .expect("schreiben");
            }
        }
        assert!(
            list_files(&temp.0).len() <= 1,
            "alte Dateien über dem Limit gelöscht"
        );
    }

    /// Recordings from different boots share age and size limits. Remove expired boots, prune
    /// excess recordings from the oldest boot first and leave unrelated directories intact.
    #[test]
    fn boots_share_one_budget_and_old_boots_expire() {
        let root = TempDir::new("shared");
        let write = |boot: &str, hour: u64, processes: u32| {
            let mut recorder =
                Recorder::with_limits(root.0.join(boot), 100 * MS_PER_HOUR, u64::MAX).unwrap();
            let pids: Vec<u32> = (0..processes).collect();
            recorder
                .record(&frame(BASE + hour * MS_PER_HOUR, &pids), |_| None)
                .unwrap();
        };
        write("boot-old", 0, 10);
        write("boot-a", 30, 400);
        write("boot-b", 31, 400);
        std::fs::create_dir_all(root.0.join("keys")).unwrap();
        std::fs::write(root.0.join("keys").join("device.key"), b"x").unwrap();
        let size = |boot: &str| usage_of(&root.0.join(boot)).0;
        let (a, b) = (size("boot-a"), size("boot-b"));
        // Both previous boots must fit in half the budget, so the older one must go.
        let budget = 2 * b + a / 2;
        let now = BASE + 32 * MS_PER_HOUR;
        let others = prune_siblings(
            &root.0,
            &root.0.join("boot-c"),
            now,
            24 * MS_PER_HOUR,
            budget,
        )
        .unwrap();
        assert!(
            !root.0.join("boot-old").exists(),
            "älter als die Aufbewahrung"
        );
        assert!(!root.0.join("boot-a").exists(), "ältester über der Hälfte");
        assert!(root.0.join("boot-b").exists());
        assert!(root.0.join("keys").join("device.key").exists());
        assert_eq!(others, b);
        // Disable expiration to make the test independent of the clock. The previous boot still
        // uses part of the budget.
        let recorder =
            Recorder::with_shared_budget(root.0.join("boot-c"), u64::MAX, budget).unwrap();
        assert_eq!(recorder.max_bytes, budget - b);
    }

    #[test]
    fn the_size_limit_holds_within_one_hour_and_across_restarts() {
        let temp = TempDir::new("size-hour");
        let total = |dir: &PathBuf| -> u64 {
            list_files(dir)
                .iter()
                .map(|(_, path)| std::fs::metadata(path).map_or(0, |meta| meta.len()))
                .sum()
        };
        let limit = 4096;
        {
            let mut recorder =
                Recorder::with_limits(&temp.0, 100 * MS_PER_HOUR, limit).expect("öffnen");
            let pids: Vec<u32> = (1..=40).collect();
            for second in 0..600 {
                recorder
                    .record(&frame(BASE + second * 1000, &pids), |_| None)
                    .expect("schreiben");
                assert!(total(&temp.0) <= limit, "nach {second} s über dem Limit");
            }
        }
        assert!(total(&temp.0) <= limit);
        // Prune excess files on open, e.g. after a run with a higher limit.
        std::fs::write(temp.0.join("0000000001.monrec"), vec![0u8; 10_000]).unwrap();
        let _recorder = Recorder::with_limits(&temp.0, u64::MAX, limit).expect("öffnen");
        assert!(total(&temp.0) <= limit);
    }

    #[test]
    fn stays_well_below_the_size_budget() {
        let temp = TempDir::new("budget");
        {
            let mut recorder = Recorder::open(&temp.0).expect("öffnen");
            let pids: Vec<u32> = (1..=80).collect();
            for second in 0..600 {
                recorder
                    .record(&frame(BASE + second * 1000, &pids), |key| {
                        Some(meta(key.pid, None))
                    })
                    .expect("schreiben");
            }
        }
        let (_, path) = list_files(&temp.0).pop().expect("Datei");
        let size = std::fs::metadata(path).expect("Größe").len();
        let per_hour = size * 6;
        assert!(per_hour < 30 * 1024 * 1024, "{per_hour} Byte pro Stunde");
    }

    fn linux_frame(time_ms: u64) -> Frame {
        Frame {
            time_ms,
            interval_s: 1.0,
            system: SystemMetric {
                disks: vec![DiskMetric {
                    label: "nvme0n1".to_string(),
                    busy_percent: 4.0,
                    ..DiskMetric::default()
                }],
                ..SystemMetric::default()
            },
            ..Frame::default()
        }
    }

    /// Continue the current hour's format 3 file. The next hour uses the current format with disk
    /// IDs introduced in version 4.
    #[test]
    fn an_older_file_is_continued_not_deleted_and_new_files_carry_their_version() {
        let temp = TempDir::new("versions");
        std::fs::create_dir_all(&temp.0).unwrap();
        // Use the current hour because opening the recorder removes expired files.
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        let base = now / MS_PER_HOUR * MS_PER_HOUR;
        let hour = base / MS_PER_HOUR;
        std::fs::write(hour_path(&temp.0, hour), [3u8]).unwrap();
        {
            let mut recorder = Recorder::open(&temp.0).expect("öffnen");
            for second in 0..10 {
                recorder
                    .record(&linux_frame(base + second * 1000), |_| None)
                    .unwrap();
            }
            for second in 0..10 {
                recorder
                    .record(&linux_frame(base + MS_PER_HOUR + second * 1000), |_| None)
                    .unwrap();
            }
            recorder.flush().unwrap();
        }
        assert_eq!(std::fs::read(hour_path(&temp.0, hour)).unwrap()[0], 3);
        assert_eq!(
            std::fs::read(hour_path(&temp.0, hour + 1)).unwrap()[0],
            super::FORMAT_VERSION
        );
        let recording = load(&temp.0, base, base + 2 * MS_PER_HOUR);
        assert_eq!(recording.frames.len(), 20, "alle Takte beider Dateien");
        // Only the new hour contains the disk ID.
        assert_eq!(recording.frames[0].system.disks[0].label, "?");
        assert_eq!(recording.frames[10].system.disks[0].label, "nvme0n1");
        assert_eq!(recording.frames[10].system.disks[0].free_percent, None);
    }

    /// From format 5 onward, missing GPU readings stay unknown in recordings.
    #[test]
    fn missing_gpu_values_stay_unknown_in_recordings() {
        let temp = TempDir::new("gpu-missing");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        let gpu = GpuMetric {
            utilization_percent: None,
            temperature_c: Some(41.0),
            fan_percent: None,
            power_w: Some(12.5),
            memory_used_bytes: None,
            memory_total_bytes: None,
            shared_used_bytes: None,
        };
        {
            let mut recorder = Recorder::open(&temp.0).expect("öffnen");
            for second in 0..10 {
                let mut frame = linux_frame(now + second * 1000);
                frame.system.gpus = vec![gpu];
                recorder.record(&frame, |_| None).unwrap();
            }
            recorder.flush().unwrap();
        }
        let recording = load(&temp.0, now, now + 60_000);
        assert_eq!(recording.frames.len(), 10);
        assert_eq!(recording.frames[0].system.gpus, vec![gpu]);
    }

    /// Format 8 tells the cards apart. Continuing an older file leaves that open.
    #[test]
    fn loads_per_card_are_recorded_from_format_8() {
        let recorded = |version: u8| {
            let temp = TempDir::new(&format!("cards-{version}"));
            std::fs::create_dir_all(&temp.0).unwrap();
            std::fs::write(hour_path(&temp.0, BASE / MS_PER_HOUR), [version]).unwrap();
            let mut recorder = Recorder::with_limits(&temp.0, u64::MAX, u64::MAX).expect("öffnen");
            recorder
                .record(&frame(BASE, &[1, 2]), |_| None)
                .expect("Frame");
            recorder.flush().expect("flush");
            let frames = load(&temp.0, BASE, BASE + 1000).frames;
            assert_eq!(frames.len(), 1);
            frames[0].clone()
        };
        let (old, new) = (recorded(7), recorded(8));
        assert_eq!(old.usage, new.usage);
        assert!(old.gpu_loads.is_empty());
        assert_eq!(new.gpu_loads, frame(BASE, &[1, 2]).gpu_loads);
    }

    /// Format 6 records all GPUs. Appending to an older file stores just the primary GPU, which
    /// reads back as a single-entry list.
    #[test]
    fn all_gpus_are_recorded_and_older_formats_keep_the_main_card() {
        use super::{Reader, Writer, read_frame, write_frame};
        let mut frame = frame(1_000, &[1]);
        assert_eq!(frame.system.gpus.len(), 2);
        let main = frame.system.gpus[1];
        for (version, expected) in [(6, frame.system.gpus.clone()), (5, vec![main])] {
            let mut writer = Writer::default();
            write_frame(&mut writer, &frame, version);
            let mut reader = Reader {
                data: &writer.0[1..],
                position: 0,
            };
            let read = read_frame(&mut reader, version).expect("lesbar");
            let expected: Vec<GpuMetric> = expected
                .into_iter()
                .map(|gpu| GpuMetric {
                    // Formats before 6 omit shared memory.
                    shared_used_bytes: gpu.shared_used_bytes.filter(|_| version >= 6),
                    ..gpu
                })
                .collect();
            assert_eq!(read.system.gpus, expected, "Format {version}");
            assert_eq!(read.system.gpu_main_only, version < 6, "Format {version}");
            // Preserve the flag when continuing in the new format.
            let mut again = Writer::default();
            write_frame(&mut again, &read, 6);
            let mut reader = Reader {
                data: &again.0[1..],
                position: 0,
            };
            let again = read_frame(&mut reader, 6).expect("lesbar");
            assert_eq!(again.system.gpu_main_only, version < 6, "Format {version}");
            assert_eq!(again.system.gpus, read.system.gpus, "Format {version}");
        }
        frame.system.gpus.clear();
        let mut writer = Writer::default();
        write_frame(&mut writer, &frame, 5);
        let mut reader = Reader {
            data: &writer.0[1..],
            position: 0,
        };
        assert!(read_frame(&mut reader, 5).unwrap().system.gpus.is_empty());
    }
}
