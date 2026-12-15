//! Kernel events for full mode. See ADR 0001 for design decisions and measurements.
//!
//! A system logger session combines `Microsoft-Windows-Kernel-Process` (sequence numbers and
//! final counters) with SystemTraceProvider (command line).

use std::mem::size_of;
use std::ptr::{null, null_mut};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::thread::JoinHandle;

use windows_sys::Win32::Foundation::{
    ERROR_MORE_DATA, ERROR_SUCCESS, ERROR_WMI_INSTANCE_NOT_FOUND, STILL_ACTIVE,
};
use windows_sys::Win32::System::Diagnostics::Etw::{
    CONTROLTRACE_HANDLE, CloseTrace, ControlTraceW, EVENT_CONTROL_CODE_ENABLE_PROVIDER,
    EVENT_RECORD, EVENT_TRACE_CONTROL_QUERY, EVENT_TRACE_CONTROL_STOP, EVENT_TRACE_FLAG_PROCESS,
    EVENT_TRACE_LOGFILEW, EVENT_TRACE_NO_PER_PROCESSOR_BUFFERING, EVENT_TRACE_PROPERTIES,
    EVENT_TRACE_REAL_TIME_MODE, EVENT_TRACE_SYSTEM_LOGGER_MODE, EnableTraceEx2, OpenTraceW,
    PROCESS_TRACE_MODE_EVENT_RECORD, PROCESS_TRACE_MODE_REAL_TIME, PROCESSTRACE_HANDLE,
    ProcessTrace, QueryAllTracesW, StartTraceW, WNODE_FLAG_TRACED_GUID,
};
use windows_sys::core::GUID;

/// Session name prefix followed by the PID and a counter. See [`own_session`].
const SESSION_BASE: &str = "monitor-app";
const SESSION_GUID: GUID = GUID::from_u128(0x7c1d2e4a_58b3_4f60_9a27_b1c34d5e6f70);
/// MOF class `Process` (`{3d6fa8d0-fe05-11d0-9dda-00c04fd7ba7c}`).
const PROCESS_GUID: GUID = GUID::from_u128(0x3d6fa8d0_fe05_11d0_9dda_00c04fd7ba7c);
/// `Microsoft-Windows-Kernel-Process`.
const KERNEL_PROCESS_GUID: GUID = GUID::from_u128(0x22fb2cd6_0e7b_422b_a0c7_2fad1fd0e716);
const KEYWORD_PROCESS: u64 = 0x10;
const LEVEL_INFORMATION: u8 = 4;
const OPCODE_START: u8 = 1;
const EVENT_ID_START: u16 = 1;
const EVENT_ID_STOP: u16 = 2;
const SUPPORTED_START_VERSION: u8 = 3;
const SUPPORTED_STOP_VERSION: u8 = 2;
/// The sampler drains the queue every second. Capacity covers bursts well above the measured
/// peak.
const CHANNEL_CAPACITY: usize = 16 * 1024;

/// A process event decoded in the callback without TDH.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProcessEvent {
    Started {
        pid: u32,
        sequence: u64,
        create_time: u64,
        parent_pid: u32,
        parent_sequence: u64,
        session: u32,
    },
    Stopped {
        pid: u32,
        sequence: u64,
        create_time: u64,
        exit_time: u64,
        cycles: u64,
        commit_peak: u64,
        hard_faults: u32,
        read_bytes: u64,
        write_bytes: u64,
        name: String,
    },
    Command {
        pid: u32,
        parent_pid: u32,
        image: String,
        command: String,
    },
}

fn read_u32(data: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        data.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

fn read_u64(data: &[u8], offset: usize) -> Option<u64> {
    Some(u64::from_le_bytes(
        data.get(offset..offset + 8)?.try_into().ok()?,
    ))
}

fn read_wide_z(data: &[u8]) -> String {
    let units: Vec<u16> = data
        .as_chunks::<2>()
        .0
        .iter()
        .map(|unit| u16::from_le_bytes(*unit))
        .take_while(|unit| *unit != 0)
        .collect();
    String::from_utf16_lossy(&units)
}

/// See ADR 0001 for the layout, verified against hex dumps and TDH.
pub fn decode_kernel_start(data: &[u8], version: u8) -> Option<ProcessEvent> {
    if version < SUPPORTED_START_VERSION {
        return None;
    }
    Some(ProcessEvent::Started {
        pid: read_u32(data, 0)?,
        sequence: read_u64(data, 4)?,
        create_time: read_u64(data, 12)?,
        parent_pid: read_u32(data, 20)?,
        parent_sequence: read_u64(data, 24)?,
        session: read_u32(data, 32)?,
    })
}

pub fn decode_kernel_stop(data: &[u8], version: u8) -> Option<ProcessEvent> {
    if version < SUPPORTED_STOP_VERSION {
        return None;
    }
    // After CPUCycleCount at offset 56 come Read/WriteOperationCount (u32),
    // Read/WriteTransferKiloBytes (u32), HardFaultCount (u32) and the name.
    let name_offset = 56 + 8 + 4 * 5;
    Some(ProcessEvent::Stopped {
        pid: read_u32(data, 0)?,
        sequence: read_u64(data, 4)?,
        create_time: read_u64(data, 12)?,
        exit_time: read_u64(data, 20)?,
        commit_peak: read_u64(data, 48)?,
        cycles: read_u64(data, 56)?,
        read_bytes: u64::from(read_u32(data, 72)?) * 1024,
        write_bytes: u64::from(read_u32(data, 76)?) * 1024,
        hard_faults: read_u32(data, 80)?,
        name: String::from_utf8_lossy(
            data.get(name_offset..)?
                .split(|byte| *byte == 0)
                .next()
                .unwrap_or_default(),
        )
        .into_owned(),
    })
}

/// `Process_TypeGroup1` on x64 contains the key, PID, parent PID, session, exit status, DTB,
/// flags (version 4 onward), SID, ANSI image name and UTF-16 command line.
pub fn decode_system_start(data: &[u8], version: u8) -> Option<ProcessEvent> {
    let pid = read_u32(data, 8)?;
    let parent_pid = read_u32(data, 12)?;
    let mut offset = 32;
    if version >= 4 {
        offset += 4;
    }
    if read_u32(data, offset)? == 0 {
        offset += 4;
    } else {
        // TOKEN_USER (16 bytes) followed by the SID itself.
        offset += 16;
        let sub_authorities = usize::from(*data.get(offset + 1)?);
        offset += 8 + 4 * sub_authorities;
    }
    let tail = data.get(offset..)?;
    let image_end = tail.iter().position(|byte| *byte == 0)?;
    Some(ProcessEvent::Command {
        pid,
        parent_pid,
        image: String::from_utf8_lossy(&tail[..image_end]).into_owned(),
        command: read_wide_z(tail.get(image_end + 1..)?),
    })
}

pub(crate) fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

pub(crate) fn same_guid(left: &GUID, right: &GUID) -> bool {
    left.data1 == right.data1
        && left.data2 == right.data2
        && left.data3 == right.data3
        && left.data4 == right.data4
}

pub(crate) struct Properties {
    // u64 provides the alignment required by EVENT_TRACE_PROPERTIES.
    buffer: Vec<u64>,
}

impl Properties {
    pub(crate) fn new(name: &str) -> Self {
        let name_bytes = (name.len() + 1) * size_of::<u16>();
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

    pub(crate) fn raw(&mut self) -> &mut EVENT_TRACE_PROPERTIES {
        unsafe { &mut *self.buffer.as_mut_ptr().cast() }
    }
}

pub(crate) fn control(session: &str, code: u32) -> (u32, Properties) {
    let name = wide(session);
    let mut properties = Properties::new(session);
    let status = unsafe {
        ControlTraceW(
            CONTROLTRACE_HANDLE { Value: 0 },
            name.as_ptr(),
            properties.raw(),
            code,
        )
    };
    (status, properties)
}

/// Names a new session `<base>-<pid>-<number>`. Each capture gets its own session so it cannot
/// stop another capture, including one from an older version, another user or a test.
pub(crate) fn own_session(base: &str) -> String {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let number = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("{base}-{}-{number}", std::process::id())
}

/// PID from one of our session names, otherwise `None`.
fn session_pid(base: &str, name: &str) -> Option<u32> {
    let rest = name.strip_prefix(base)?.strip_prefix('-')?;
    let (pid, number) = rest.split_once('-')?;
    number.parse::<u32>().ok()?;
    pid.parse().ok()
}

fn process_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        // Access denied leaves the process state unknown. Keep the session.
        return std::io::Error::last_os_error().raw_os_error() != Some(87);
    }
    let mut code = 0u32;
    let ok = unsafe { GetExitCodeProcess(handle, &mut code) };
    unsafe { CloseHandle(handle) };
    ok == 0 || code == STILL_ACTIVE as u32
}

/// Names of all active ETW sessions.
fn session_names() -> Vec<String> {
    const MAX_SESSIONS: usize = 64;
    const NAME_CHARS: usize = 1024;
    let header = size_of::<EVENT_TRACE_PROPERTIES>();
    let bytes = header + 2 * NAME_CHARS * size_of::<u16>();
    let mut buffers: Vec<Vec<u64>> = (0..MAX_SESSIONS)
        .map(|_| vec![0u64; bytes.div_ceil(size_of::<u64>())])
        .collect();
    let mut pointers: Vec<*mut EVENT_TRACE_PROPERTIES> = buffers
        .iter_mut()
        .map(|buffer| {
            let raw = buffer.as_mut_ptr().cast::<EVENT_TRACE_PROPERTIES>();
            unsafe {
                (*raw).Wnode.BufferSize = bytes as u32;
                (*raw).LoggerNameOffset = header as u32;
                (*raw).LogFileNameOffset = (header + NAME_CHARS * size_of::<u16>()) as u32;
            }
            raw
        })
        .collect();
    let mut count = 0u32;
    let status = unsafe { QueryAllTracesW(pointers.as_mut_ptr(), MAX_SESSIONS as u32, &mut count) };
    if status != ERROR_SUCCESS && status != ERROR_MORE_DATA {
        return Vec::new();
    }
    pointers[..(count as usize).min(MAX_SESSIONS)]
        .iter()
        .map(|raw| unsafe {
            let start = raw
                .cast::<u8>()
                .add((**raw).LoggerNameOffset as usize)
                .cast::<u16>();
            let length = (0..NAME_CHARS)
                .take_while(|&index| *start.add(index) != 0)
                .count();
            String::from_utf16_lossy(std::slice::from_raw_parts(start, length))
        })
        .collect()
}

/// ETW sessions can outlive their owners. Stop only our own sessions from previous runs whose
/// processes have exited. Leave other captures running.
pub(crate) fn stop_orphans(base: &str) {
    for name in session_names() {
        if let Some(pid) = session_pid(base, &name)
            && pid != std::process::id()
            && !process_alive(pid)
        {
            let _ = stop_named(&name);
        }
    }
}

pub(crate) fn stop_named(session: &str) -> Result<(), u32> {
    match control(session, EVENT_TRACE_CONTROL_STOP).0 {
        ERROR_SUCCESS | ERROR_WMI_INSTANCE_NOT_FOUND => Ok(()),
        other => Err(other),
    }
}

/// Losses reported by the kernel since this session started.
pub(crate) fn events_lost_of(session: &str) -> u32 {
    let (status, mut properties) = control(session, EVENT_TRACE_CONTROL_QUERY);
    if status != ERROR_SUCCESS {
        return 0;
    }
    let raw = properties.raw();
    raw.EventsLost + raw.RealTimeBuffersLost + raw.LogBuffersLost
}

struct Context {
    sender: SyncSender<ProcessEvent>,
    dropped: std::sync::Arc<std::sync::atomic::AtomicU32>,
}

pub(crate) fn event_data(record: &EVENT_RECORD) -> &[u8] {
    unsafe { std::slice::from_raw_parts(record.UserData.cast(), record.UserDataLength.into()) }
}

unsafe extern "system" fn on_event(record: *mut EVENT_RECORD) {
    let record = unsafe { &*record };
    let context = unsafe { &*record.UserContext.cast::<Context>() };
    let provider = &record.EventHeader.ProviderId;
    let descriptor = record.EventHeader.EventDescriptor;

    let event = if same_guid(provider, &KERNEL_PROCESS_GUID) {
        match descriptor.Id {
            EVENT_ID_START => decode_kernel_start(event_data(record), descriptor.Version),
            EVENT_ID_STOP => decode_kernel_stop(event_data(record), descriptor.Version),
            _ => None,
        }
    } else if same_guid(provider, &PROCESS_GUID) && descriptor.Opcode == OPCODE_START {
        decode_system_start(event_data(record), descriptor.Version)
    } else {
        None
    };

    if let Some(event) = event
        && let Err(TrySendError::Full(_)) = context.sender.try_send(event)
    {
        // Count dropped events so losses stay visible. Blocking the callback could overflow the
        // session.
        context
            .dropped
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

pub struct Session {
    name: String,
    consumer: Option<JoinHandle<u32>>,
    trace: u64,
    context: *mut Context,
    pub dropped: std::sync::Arc<std::sync::atomic::AtomicU32>,
}

// The session owns the context until the consumer thread exits.
unsafe impl Send for Session {}

impl Session {
    /// Requires administrator privileges. See ADR 0001.
    pub fn start() -> Result<(Self, Receiver<ProcessEvent>), String> {
        stop_orphans(SESSION_BASE);
        let session = own_session(SESSION_BASE);
        let name = wide(&session);
        let mut properties = Properties::new(&session);
        let raw = properties.raw();
        raw.Wnode.ClientContext = 1; // QPC
        raw.Wnode.Guid = SESSION_GUID;
        raw.BufferSize = 64;
        raw.MinimumBuffers = 8;
        raw.MaximumBuffers = 64;
        raw.FlushTimer = 1;
        raw.LogFileMode = EVENT_TRACE_REAL_TIME_MODE
            | EVENT_TRACE_NO_PER_PROCESSOR_BUFFERING
            | EVENT_TRACE_SYSTEM_LOGGER_MODE;
        raw.EnableFlags = EVENT_TRACE_FLAG_PROCESS;

        let mut handle = CONTROLTRACE_HANDLE { Value: 0 };
        let code = unsafe { StartTraceW(&mut handle, name.as_ptr(), properties.raw()) };
        if code != ERROR_SUCCESS {
            return Err(format!("StartTraceW returned {code}"));
        }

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
            let _ = stop_named(&session);
            return Err(format!("EnableTraceEx2 returned {code}"));
        }

        let (sender, receiver) = sync_channel(CHANNEL_CAPACITY);
        let dropped = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let context = Box::into_raw(Box::new(Context {
            sender,
            dropped: std::sync::Arc::clone(&dropped),
        }));

        let mut logfile: EVENT_TRACE_LOGFILEW = unsafe { std::mem::zeroed() };
        let mut logger_name = wide(&session);
        logfile.LoggerName = logger_name.as_mut_ptr();
        logfile.Anonymous1.ProcessTraceMode =
            PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
        logfile.Anonymous2.EventRecordCallback = Some(on_event);
        logfile.Context = context.cast();

        let opened = unsafe { OpenTraceW(&mut logfile) };
        if opened.Value == u64::MAX {
            let error = std::io::Error::last_os_error();
            let _ = stop_named(&session);
            drop(unsafe { Box::from_raw(context) });
            return Err(format!("OpenTraceW: {error}"));
        }
        let trace = opened.Value;
        let consumer = std::thread::spawn(move || {
            let handles = [PROCESSTRACE_HANDLE { Value: trace }];
            unsafe { ProcessTrace(handles.as_ptr(), 1, null_mut(), null_mut()) }
        });

        Ok((
            Self {
                name: session,
                consumer: Some(consumer),
                trace,
                context,
                dropped,
            },
            receiver,
        ))
    }
}

impl Session {
    /// Losses reported by the kernel since the session started.
    pub fn events_lost(&self) -> u32 {
        events_lost_of(&self.name)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = stop_named(&self.name);
        if let Some(consumer) = self.consumer.take() {
            let _ = consumer.join();
        }
        unsafe { CloseTrace(PROCESSTRACE_HANDLE { Value: self.trace }) };
        drop(unsafe { Box::from_raw(self.context) });
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ProcessEvent, decode_kernel_start, decode_kernel_stop, decode_system_start, own_session,
        process_alive, session_pid,
    };

    #[test]
    fn own_session_names_carry_pid_and_never_match_other_programs() {
        let first = own_session("monitor-app");
        let second = own_session("monitor-app");
        assert_ne!(first, second, "jede Erfassung ihre eigene Session");
        assert_eq!(session_pid("monitor-app", &first), Some(std::process::id()));
        // Exclude legacy and network sessions.
        assert_eq!(session_pid("monitor-app", "monitor-app"), None);
        assert_eq!(session_pid("monitor-app", "monitor-app-net-12-0"), None);
        assert_eq!(
            session_pid("monitor-app-net", "monitor-app-net-12-0"),
            Some(12)
        );
        assert_eq!(session_pid("monitor-app", "other-12-0"), None);
    }

    #[test]
    fn a_running_process_is_alive_and_a_missing_one_is_not() {
        assert!(process_alive(std::process::id()));
        // Windows PIDs are multiples of four, so these IDs are unused.
        assert!(!process_alive(u32::MAX - 2));
    }

    fn bytes(hex: &str) -> Vec<u8> {
        hex.split_whitespace()
            .map(|pair| u8::from_str_radix(pair, 16).expect("Hex"))
            .collect()
    }

    // Synthetic event pair based on ADR 0001. Distinct counters expose swapped fields and
    // truncated 64-bit values.
    const START_V4: &str = "00 10 00 00 02 00 00 00 01 00 00 00 10 32 54 76 98 ba dc 01 \
        00 04 00 00 01 00 00 00 01 00 00 00 03 00 00 00 00 00 00 00 02 00 00 00 01 00 00 00";
    const STOP_V2: &str = "00 10 00 00 02 00 00 00 01 00 00 00 10 32 54 76 98 ba dc 01 \
        10 32 54 78 98 ba dc 01 00 00 00 00 02 00 00 00 10 00 00 00 00 00 10 00 00 00 00 00 \
        00 00 20 00 00 00 00 00 34 12 00 00 01 00 00 00 01 00 00 00 02 00 00 00 04 00 00 00 \
        08 00 00 00 03 00 00 00 74 65 73 74 00";

    #[test]
    fn decodes_kernel_start_v4() {
        let event = decode_kernel_start(&bytes(START_V4), 4).expect("Start");
        let ProcessEvent::Started {
            pid,
            sequence,
            parent_pid,
            parent_sequence,
            create_time,
            session,
        } = event
        else {
            panic!("falscher Typ");
        };
        assert_eq!(pid, 4096);
        assert_eq!(sequence, 0x1_0000_0002);
        assert_eq!(parent_pid, 1024);
        assert_eq!(parent_sequence, 0x1_0000_0001);
        assert_eq!(create_time, 0x01dc_ba98_7654_3210);
        assert_eq!(session, 3);
    }

    #[test]
    fn decodes_kernel_stop_v2() {
        let event = decode_kernel_stop(&bytes(STOP_V2), 2).expect("Stop");
        let ProcessEvent::Stopped {
            pid,
            sequence,
            cycles,
            commit_peak,
            exit_time,
            create_time,
            read_bytes,
            write_bytes,
            hard_faults,
            name,
        } = event
        else {
            panic!("falscher Typ");
        };
        assert_eq!(pid, 4096);
        assert_eq!(sequence, 0x1_0000_0002);
        assert_eq!(cycles, 0x1_0000_1234);
        assert_eq!(commit_peak, 2 * 1024 * 1024);
        assert_eq!(create_time, 0x01dc_ba98_7654_3210);
        assert_eq!(exit_time, 0x01dc_ba98_7854_3210);
        assert_eq!((read_bytes, write_bytes), (4096, 8192));
        assert_eq!(hard_faults, 3);
        assert_eq!(name, "test");
    }

    #[test]
    fn rejects_unknown_and_truncated_events() {
        assert!(decode_kernel_start(&bytes(START_V4), 2).is_none());
        assert!(decode_kernel_stop(&bytes(STOP_V2), 1).is_none());
        assert!(decode_kernel_start(&[0; 8], 4).is_none());
        assert!(decode_kernel_stop(&[0; 40], 2).is_none());
        assert!(decode_system_start(&[0; 8], 4).is_none());
    }

    #[test]
    fn decodes_a_system_start_with_and_without_sid() {
        let build = |with_sid: bool| {
            let mut data = vec![0u8; 8];
            data.extend_from_slice(&1234u32.to_le_bytes());
            data.extend_from_slice(&99u32.to_le_bytes());
            data.extend_from_slice(&[0; 16]); // Session, Exit, DTB
            data.extend_from_slice(&[0; 4]); // Flags from version 4 onward
            if with_sid {
                data.extend_from_slice(&[1; 16]); // TOKEN_USER
                data.extend_from_slice(&[1, 2, 0, 0, 0, 0, 0, 5]);
                data.extend_from_slice(&[7; 8]); // Two subauthorities
            } else {
                data.extend_from_slice(&[0; 4]);
            }
            data.extend_from_slice(b"node.exe\0");
            for unit in "node --test".encode_utf16() {
                data.extend_from_slice(&unit.to_le_bytes());
            }
            data.extend_from_slice(&[0, 0]);
            data
        };
        for with_sid in [true, false] {
            let event = decode_system_start(&build(with_sid), 4).expect("Start");
            assert_eq!(
                event,
                ProcessEvent::Command {
                    pid: 1234,
                    parent_pid: 99,
                    image: "node.exe".to_string(),
                    command: "node --test".to_string(),
                }
            );
        }
    }

    #[test]
    fn survives_arbitrary_bytes() {
        // Exercise malformed inputs because the parser runs with elevated privileges and must
        // never crash.
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        for length in 0..600usize {
            let mut data = Vec::with_capacity(length);
            for _ in 0..length {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                data.push(state as u8);
            }
            let _ = decode_kernel_start(&data, 4);
            let _ = decode_kernel_stop(&data, 2);
            let _ = decode_system_start(&data, 4);
            let _ = decode_system_start(&data, 3);
        }
    }
}
