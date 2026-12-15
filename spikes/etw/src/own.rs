//! Thin ETW wrapper over windows-sys. Keep TDH off the hot path.

use std::mem::size_of;
use std::ptr::{null, null_mut};
use std::sync::OnceLock;
use std::time::Duration;

use windows_sys::Win32::Foundation::{ERROR_SUCCESS, ERROR_WMI_INSTANCE_NOT_FOUND};
use windows_sys::Win32::System::Diagnostics::Etw::{
    CONTROLTRACE_HANDLE, CloseTrace, ControlTraceW, EVENT_CONTROL_CODE_ENABLE_PROVIDER,
    EVENT_RECORD, EVENT_TRACE_CONTROL_QUERY, EVENT_TRACE_CONTROL_STOP, EVENT_TRACE_FLAG_CSWITCH,
    EVENT_TRACE_FLAG_PROCESS, EVENT_TRACE_LOGFILEW, EVENT_TRACE_NO_PER_PROCESSOR_BUFFERING,
    EVENT_TRACE_PROPERTIES, EVENT_TRACE_REAL_TIME_MODE, EVENT_TRACE_SYSTEM_LOGGER_MODE,
    EnableTraceEx2, OpenTraceW, PROCESS_TRACE_MODE_EVENT_RECORD, PROCESS_TRACE_MODE_REAL_TIME,
    PROCESSTRACE_HANDLE, ProcessTrace, StartTraceW, WNODE_FLAG_TRACED_GUID,
};
use windows_sys::core::GUID;

use crate::collector::{Collector, TOKEN};

pub const SESSION_NAME: &str = "monitor-app-spike";
pub const FLOOD_SESSION_NAME: &str = "monitor-app-spike-flood";

static ACTIVE_SESSION: OnceLock<String> = OnceLock::new();

/// Set the session name for this consumer process.
pub fn use_session(name: &str) {
    let _ = ACTIVE_SESSION.set(name.to_string());
}

fn active_session() -> &'static str {
    ACTIVE_SESSION.get().map_or(SESSION_NAME, String::as_str)
}

/// For the control run, process events much more slowly than context switches generate them.
const SLOW_CONSUMER_SPIN: Duration = Duration::from_micros(20);
/// Reserve space for the longest session name.
const NAME_CAPACITY: usize = 64;

/// MOF class `Process` (`{3d6fa8d0-fe05-11d0-9dda-00c04fd7ba7c}`).
const PROCESS_GUID: GUID = GUID::from_u128(0x3d6fa8d0_fe05_11d0_9dda_00c04fd7ba7c);
/// `Microsoft-Windows-Kernel-Process`.
const KERNEL_PROCESS_GUID: GUID = GUID::from_u128(0x22fb2cd6_0e7b_422b_a0c7_2fad1fd0e716);
/// A private system logger requires its own session GUID.
const SESSION_GUID: GUID = GUID::from_u128(0x6d0a4f1e_93c2_4b7a_8e15_2c7f60b1d934);
/// Concurrent sessions must use distinct GUIDs.
const FLOOD_SESSION_GUID: GUID = GUID::from_u128(0x2f8c51a7_4d0e_4c39_b6a2_91de37f0c812);

const KEYWORD_PROCESS: u64 = 0x10;
const LEVEL_INFORMATION: u8 = 4;
const OPCODE_START: u8 = 1;
const OPCODE_END: u8 = 2;
const EVENT_ID_START: u16 = 1;
const EVENT_ID_STOP: u16 = 2;
/// Stop v2: ProcessID, SequenceNumber, CreateTime, ExitTime, ExitCode, Elevation, Handles,
/// CommitCharge, CommitPeak, then CPUCycleCount.
const STOP_CYCLES_OFFSET: usize = 56;

#[derive(Clone, Copy, PartialEq)]
pub enum Source {
    /// Private system logger with MOF process events and command lines.
    System,
    /// Like `System`, plus all context switches.
    SystemCswitch,
    /// Run `SystemCswitch` with a deliberately slow consumer as a control.
    SystemCswitchSlow,
    /// Manifest-based provider `Microsoft-Windows-Kernel-Process`.
    KernelProcess,
    /// Both process event sources in one system logger session.
    Combined,
}

pub struct Stats {
    pub events_lost: u32,
    pub log_buffers_lost: u32,
    pub realtime_buffers_lost: u32,
}

struct Properties {
    // u64 provides the alignment required by EVENT_TRACE_PROPERTIES.
    buffer: Vec<u64>,
}

impl Properties {
    fn new() -> Self {
        let name_bytes = NAME_CAPACITY * size_of::<u16>();
        let bytes = size_of::<EVENT_TRACE_PROPERTIES>() + name_bytes;
        let mut properties = Self {
            buffer: vec![0; bytes.div_ceil(size_of::<u64>())],
        };
        let raw = properties.raw();
        raw.Wnode.BufferSize = bytes as u32;
        raw.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
        raw.LoggerNameOffset = size_of::<EVENT_TRACE_PROPERTIES>() as u32;
        properties
    }

    fn raw(&mut self) -> &mut EVENT_TRACE_PROPERTIES {
        unsafe { &mut *self.buffer.as_mut_ptr().cast() }
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

/// Stop this process’s session.
pub fn stop_stale_session() -> Result<(), u32> {
    stop_session(active_session())
}

/// Stop a leftover session. ETW sessions can outlive their processes.
pub fn stop_session(session: &str) -> Result<(), u32> {
    let name = wide(session);
    let mut properties = Properties::new();
    let code = unsafe {
        ControlTraceW(
            CONTROLTRACE_HANDLE { Value: 0 },
            name.as_ptr(),
            properties.raw(),
            EVENT_TRACE_CONTROL_STOP,
        )
    };
    match code {
        ERROR_SUCCESS | ERROR_WMI_INSTANCE_NOT_FOUND => Ok(()),
        other => Err(other),
    }
}

/// Read loss counters for the active session, including the ferrisetw backend.
pub fn query_stats() -> Result<Stats, u32> {
    let name = wide(active_session());
    let mut properties = Properties::new();
    let code = unsafe {
        ControlTraceW(
            CONTROLTRACE_HANDLE { Value: 0 },
            name.as_ptr(),
            properties.raw(),
            EVENT_TRACE_CONTROL_QUERY,
        )
    };
    if code != ERROR_SUCCESS {
        return Err(code);
    }
    let raw = properties.raw();
    Ok(Stats {
        events_lost: raw.EventsLost,
        log_buffers_lost: raw.LogBuffersLost,
        realtime_buffers_lost: raw.RealTimeBuffersLost,
    })
}

pub struct Session {
    consumer: std::thread::JoinHandle<u32>,
    collector: *mut Collector,
    trace: u64,
}

impl Session {
    pub fn start(source: Source, per_cpu_buffers: bool, parent: u32) -> Result<Self, String> {
        let name = wide(active_session());
        let mut properties = Properties::new();
        let raw = properties.raw();
        raw.Wnode.ClientContext = 1; // QPC
        raw.Wnode.Guid = if active_session() == FLOOD_SESSION_NAME {
            FLOOD_SESSION_GUID
        } else {
            SESSION_GUID
        };
        raw.BufferSize = 64;
        raw.MinimumBuffers = 64;
        raw.MaximumBuffers = 128;
        raw.FlushTimer = 1;
        raw.LogFileMode = EVENT_TRACE_REAL_TIME_MODE;
        if !per_cpu_buffers {
            raw.LogFileMode |= EVENT_TRACE_NO_PER_PROCESSOR_BUFFERING;
        }
        match source {
            Source::System => {
                raw.LogFileMode |= EVENT_TRACE_SYSTEM_LOGGER_MODE;
                raw.EnableFlags = EVENT_TRACE_FLAG_PROCESS;
            }
            Source::SystemCswitch | Source::SystemCswitchSlow => {
                raw.LogFileMode |= EVENT_TRACE_SYSTEM_LOGGER_MODE;
                raw.EnableFlags = EVENT_TRACE_FLAG_PROCESS | EVENT_TRACE_FLAG_CSWITCH;
            }
            Source::Combined => {
                raw.LogFileMode |= EVENT_TRACE_SYSTEM_LOGGER_MODE;
                raw.EnableFlags = EVENT_TRACE_FLAG_PROCESS;
            }
            Source::KernelProcess => {}
        }

        let mut handle = CONTROLTRACE_HANDLE { Value: 0 };
        let code = unsafe { StartTraceW(&mut handle, name.as_ptr(), properties.raw()) };
        if code != ERROR_SUCCESS {
            return Err(format!("StartTraceW={code}"));
        }

        if source == Source::KernelProcess || source == Source::Combined {
            let code = unsafe {
                EnableTraceEx2(
                    handle,
                    &KERNEL_PROCESS_GUID,
                    EVENT_CONTROL_CODE_ENABLE_PROVIDER,
                    LEVEL_INFORMATION,
                    KEYWORD_PROCESS,
                    0,
                    0,
                    null(),
                )
            };
            if code != ERROR_SUCCESS {
                let _ = stop_stale_session();
                return Err(format!("EnableTraceEx2={code}"));
            }
        }

        let mut owned = Box::new(Collector::new(parent));
        if source == Source::SystemCswitchSlow {
            owned.spin = SLOW_CONSUMER_SPIN;
        }
        let collector = Box::into_raw(owned);
        let mut logfile: EVENT_TRACE_LOGFILEW = unsafe { std::mem::zeroed() };
        let mut logger_name = wide(active_session());
        logfile.LoggerName = logger_name.as_mut_ptr();
        logfile.Anonymous1.ProcessTraceMode =
            PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
        logfile.Anonymous2.EventRecordCallback = Some(match source {
            Source::System | Source::SystemCswitch | Source::SystemCswitchSlow => on_system_event,
            Source::KernelProcess => on_kernel_process_event,
            Source::Combined => on_combined_event,
        });
        logfile.Context = collector.cast();

        let trace = unsafe { OpenTraceW(&mut logfile) };
        if trace.Value == u64::MAX {
            let error = std::io::Error::last_os_error();
            let _ = stop_stale_session();
            return Err(format!("OpenTraceW={error}"));
        }

        let trace_value = trace.Value;
        let consumer = std::thread::spawn(move || {
            let handles = [PROCESSTRACE_HANDLE { Value: trace_value }];
            unsafe { ProcessTrace(handles.as_ptr(), 1, null_mut(), null_mut()) }
        });

        Ok(Self {
            consumer,
            collector,
            trace: trace_value,
        })
    }

    /// Stop the session and return the results.
    pub fn stop(self) -> Result<Box<Collector>, String> {
        stop_stale_session().map_err(|code| format!("Stop={code}"))?;
        let code = self.consumer.join().map_err(|_| "consumer panicked")?;
        unsafe { CloseTrace(PROCESSTRACE_HANDLE { Value: self.trace }) };
        if code != ERROR_SUCCESS {
            return Err(format!("ProcessTrace={code}"));
        }
        Ok(unsafe { Box::from_raw(self.collector) })
    }
}

fn same_guid(left: &GUID, right: &GUID) -> bool {
    left.data1 == right.data1
        && left.data2 == right.data2
        && left.data3 == right.data3
        && left.data4 == right.data4
}

fn event_data(record: &EVENT_RECORD) -> &[u8] {
    unsafe { std::slice::from_raw_parts(record.UserData.cast(), record.UserDataLength.into()) }
}

fn read_u64(data: &[u8], offset: usize) -> Option<u64> {
    let bytes = data.get(offset..offset + 8)?;
    Some(u64::from_le_bytes(bytes.try_into().ok()?))
}

fn hex(data: &[u8], limit: usize) -> String {
    data.iter()
        .take(limit)
        .map(|byte| format!("{byte:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn read_u32(data: &[u8], offset: usize) -> Option<u32> {
    let bytes = data.get(offset..offset + 4)?;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

/// On x64, `Process_TypeGroup1` contains the key, PID, parent PID, session, exit status,
/// DTB, flags (v4+), SID, ANSI image name and UTF-16 command line, in that order.
fn decode_process(data: &[u8], version: u8) -> Option<(u32, u32, &[u8], &[u8])> {
    let pid = read_u32(data, 8)?;
    let parent = read_u32(data, 12)?;
    let mut offset = 32;
    if version >= 4 {
        offset += 4;
    }
    if read_u32(data, offset)? == 0 {
        offset += 4;
    } else {
        // TOKEN_USER (16 bytes) followed by the SID.
        offset += 16;
        let sub_authorities = usize::from(*data.get(offset + 1)?);
        offset += 8 + 4 * sub_authorities;
    }
    let image_end = offset + data.get(offset..)?.iter().position(|&byte| byte == 0)?;
    let image = &data[offset..image_end];
    let command = data.get(image_end + 1..)?;
    let units = command
        .as_chunks::<2>()
        .0
        .iter()
        .position(|unit| unit == &[0, 0])
        .unwrap_or(command.len() / 2);
    Some((pid, parent, image, &command[..units * 2]))
}

fn utf16_lossy(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|unit| u16::from_le_bytes(*unit))
        .collect();
    String::from_utf16_lossy(&units)
}

fn contains_token(command: &[u8]) -> bool {
    let token: Vec<u8> = TOKEN.encode_utf16().flat_map(u16::to_le_bytes).collect();
    command
        .windows(token.len())
        .step_by(2)
        .any(|window| window == token)
}

unsafe extern "system" fn on_system_event(record: *mut EVENT_RECORD) {
    let record = unsafe { &*record };
    let collector = unsafe { &mut *record.UserContext.cast::<Collector>() };
    collector.total_events += 1;
    collector.burn_spin();

    if !same_guid(&record.EventHeader.ProviderId, &PROCESS_GUID) {
        return;
    }
    let descriptor = record.EventHeader.EventDescriptor;
    if descriptor.Opcode != OPCODE_START && descriptor.Opcode != OPCODE_END {
        return;
    }
    let Some((pid, parent, image, command)) =
        decode_process(event_data(record), descriptor.Version)
    else {
        collector.parse_errors += 1;
        return;
    };

    let timestamp = record.EventHeader.TimeStamp;
    if descriptor.Opcode == OPCODE_END {
        let _ = collector.on_end(pid, timestamp);
        return;
    }
    collector.on_start(pid, parent, timestamp);
    if collector.is_child(parent) {
        collector.on_cmdline(command.len() / 2, contains_token(command));
        collector.note(|| {
            let text = utf16_lossy(command);
            let shown: String = text.chars().take(160).collect();
            format!(
                "start version={} image={} cmd={shown}",
                descriptor.Version,
                String::from_utf8_lossy(image),
            )
        });
    }
}

/// Take lifecycle events from Kernel-Process and command lines from SystemTraceProvider.
unsafe extern "system" fn on_combined_event(record: *mut EVENT_RECORD) {
    let header = unsafe { &*record };
    if same_guid(&header.EventHeader.ProviderId, &KERNEL_PROCESS_GUID) {
        unsafe { on_kernel_process_event(record) };
        return;
    }
    let collector = unsafe { &mut *header.UserContext.cast::<Collector>() };
    collector.total_events += 1;
    let descriptor = header.EventHeader.EventDescriptor;
    if !same_guid(&header.EventHeader.ProviderId, &PROCESS_GUID)
        || descriptor.Opcode != OPCODE_START
    {
        return;
    }
    let Some((_, parent, _, command)) = decode_process(event_data(header), descriptor.Version)
    else {
        collector.parse_errors += 1;
        return;
    };
    if collector.is_child(parent) {
        collector.on_cmdline(command.len() / 2, contains_token(command));
    }
}

unsafe extern "system" fn on_kernel_process_event(record: *mut EVENT_RECORD) {
    let record = unsafe { &*record };
    let collector = unsafe { &mut *record.UserContext.cast::<Collector>() };
    collector.total_events += 1;

    let descriptor = record.EventHeader.EventDescriptor;
    if descriptor.Id != EVENT_ID_START && descriptor.Id != EVENT_ID_STOP {
        return;
    }
    let data = event_data(record);
    // Start v3+ and stop begin with ProcessID (u32), ProcessSequenceNumber (u64), CreateTime (u64).
    let timestamp = record.EventHeader.TimeStamp;
    let Some(pid) = read_u32(data, 0) else {
        collector.parse_errors += 1;
        return;
    };
    if descriptor.Id == EVENT_ID_STOP {
        if collector.on_end(pid, timestamp) {
            if let Some(cycles) = read_u64(data, STOP_CYCLES_OFFSET) {
                collector.child_cycles += cycles;
            }
            if collector.ends.len() <= 2 {
                collector.note(|| format!("own stop v{}: {}", descriptor.Version, hex(data, 96)));
            }
        }
        return;
    }
    let parent_offset = if descriptor.Version >= 3 { 20 } else { 12 };
    let Some(parent) = read_u32(data, parent_offset) else {
        collector.parse_errors += 1;
        return;
    };
    collector.on_start(pid, parent, timestamp);
    if collector.is_child(parent) && collector.starts.len() <= 2 {
        collector.note(|| format!("own start v{}: {}", descriptor.Version, hex(data, 48)));
    }
}
