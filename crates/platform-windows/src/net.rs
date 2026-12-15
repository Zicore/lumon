//! Network bytes per process from `TcpIp` and `UdpIp` kernel events.
//!
//! A separate system logger session isolates process events from network event loss under heavy
//! traffic (ADR 0001, decision 7). The callback only accumulates counts. The sampler reads the
//! totals once per tick. Requires administrator privileges.

use std::collections::HashMap;
use std::ptr::null_mut;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Diagnostics::Etw::{
    CONTROLTRACE_HANDLE, CloseTrace, EVENT_RECORD, EVENT_TRACE_FLAG_NETWORK_TCPIP,
    EVENT_TRACE_LOGFILEW, EVENT_TRACE_NO_PER_PROCESSOR_BUFFERING, EVENT_TRACE_REAL_TIME_MODE,
    EVENT_TRACE_SYSTEM_LOGGER_MODE, OpenTraceW, PROCESS_TRACE_MODE_EVENT_RECORD,
    PROCESS_TRACE_MODE_REAL_TIME, PROCESSTRACE_HANDLE, ProcessTrace, StartTraceW,
};
use windows_sys::core::GUID;

use crate::etw::{
    Properties, event_data, events_lost_of, own_session, same_guid, stop_named, stop_orphans, wide,
};

/// Session name prefix followed by the PID and a counter, as for process events.
const SESSION_BASE: &str = "monitor-app-net";
const SESSION_GUID: GUID = GUID::from_u128(0x5e2b7c91_3a4d_4b8e_9f16_c2d8a0e4b7f3);
/// `TcpIp` MOF class.
const TCPIP_GUID: GUID = GUID::from_u128(0x9a280ac0_c8e0_11d1_84e2_00c04fb998a2);
/// `UdpIp` MOF class.
const UDPIP_GUID: GUID = GUID::from_u128(0xbf3a50c5_a9c9_4988_a005_2df0b7c80f80);
/// Count IPv4 and IPv6 sends and receives. Exclude `TCPCopy` and retransmissions to avoid double
/// counting.
const OPCODE_SEND: u8 = 10;
const OPCODE_RECEIVE: u8 = 11;
const OPCODE_SEND_V6: u8 = 26;
const OPCODE_RECEIVE_V6: u8 = 27;
/// From version 2 onward, `PID` and `size` are u32 fields at offsets 0 and 4 respectively.
const MIN_VERSION: u8 = 2;

/// Bytes sent and received by a process since the last read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NetBytes {
    pub received: u64,
    pub sent: u64,
}

/// Process, direction and byte count for one event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Transfer {
    pub pid: u32,
    pub sent: bool,
    pub bytes: u32,
}

/// Decodes a `TcpIp` or `UdpIp` event. Ignores other opcodes, older versions and truncated
/// payloads.
pub fn decode(opcode: u8, version: u8, data: &[u8]) -> Option<Transfer> {
    let sent = match opcode {
        OPCODE_SEND | OPCODE_SEND_V6 => true,
        OPCODE_RECEIVE | OPCODE_RECEIVE_V6 => false,
        _ => return None,
    };
    if version < MIN_VERSION {
        return None;
    }
    let pid = u32::from_le_bytes(data.get(0..4)?.try_into().ok()?);
    let bytes = u32::from_le_bytes(data.get(4..8)?.try_into().ok()?);
    Some(Transfer { pid, sent, bytes })
}

type Totals = Arc<Mutex<HashMap<u32, NetBytes>>>;

unsafe extern "system" fn on_event(record: *mut EVENT_RECORD) {
    let record = unsafe { &*record };
    let totals = unsafe { &*record.UserContext.cast::<Mutex<HashMap<u32, NetBytes>>>() };
    let provider = &record.EventHeader.ProviderId;
    if !same_guid(provider, &TCPIP_GUID) && !same_guid(provider, &UDPIP_GUID) {
        return;
    }
    let descriptor = record.EventHeader.EventDescriptor;
    let Some(transfer) = decode(descriptor.Opcode, descriptor.Version, event_data(record)) else {
        return;
    };
    if let Ok(mut totals) = totals.lock() {
        let entry = totals.entry(transfer.pid).or_default();
        if transfer.sent {
            entry.sent += u64::from(transfer.bytes);
        } else {
            entry.received += u64::from(transfer.bytes);
        }
    }
}

pub struct NetSession {
    name: String,
    consumer: Option<JoinHandle<u32>>,
    trace: u64,
    totals: Totals,
    /// Keeps the callback pointer valid until the consumer exits.
    context: *const Mutex<HashMap<u32, NetBytes>>,
}

// The session owns the context until the consumer thread exits.
unsafe impl Send for NetSession {}

impl NetSession {
    /// Requires administrator privileges.
    pub fn start() -> Result<Self, String> {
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
        raw.EnableFlags = EVENT_TRACE_FLAG_NETWORK_TCPIP;

        let mut handle = CONTROLTRACE_HANDLE { Value: 0 };
        let code = unsafe { StartTraceW(&mut handle, name.as_ptr(), properties.raw()) };
        if code != ERROR_SUCCESS {
            return Err(format!("StartTraceW returned {code}"));
        }

        let totals: Totals = Arc::new(Mutex::new(HashMap::new()));
        let context = Arc::into_raw(Arc::clone(&totals));
        let mut logfile: EVENT_TRACE_LOGFILEW = unsafe { std::mem::zeroed() };
        let mut logger_name = wide(&session);
        logfile.LoggerName = logger_name.as_mut_ptr();
        logfile.Anonymous1.ProcessTraceMode =
            PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
        logfile.Anonymous2.EventRecordCallback = Some(on_event);
        logfile.Context = context.cast_mut().cast();

        let opened = unsafe { OpenTraceW(&mut logfile) };
        if opened.Value == u64::MAX {
            let error = std::io::Error::last_os_error();
            let _ = stop_named(&session);
            drop(unsafe { Arc::from_raw(context) });
            return Err(format!("OpenTraceW: {error}"));
        }
        let trace = opened.Value;
        let consumer = std::thread::spawn(move || {
            let handles = [PROCESSTRACE_HANDLE { Value: trace }];
            unsafe { ProcessTrace(handles.as_ptr(), 1, null_mut(), null_mut()) }
        });
        Ok(Self {
            name: session,
            consumer: Some(consumer),
            trace,
            totals,
            context,
        })
    }

    /// Totals by PID since the last call.
    pub fn take(&self) -> HashMap<u32, NetBytes> {
        self.totals
            .lock()
            .map(|mut totals| std::mem::take(&mut *totals))
            .unwrap_or_default()
    }

    /// Losses reported by the kernel since this session started.
    pub fn events_lost(&self) -> u32 {
        events_lost_of(&self.name)
    }
}

impl Drop for NetSession {
    fn drop(&mut self) {
        let _ = stop_named(&self.name);
        if let Some(consumer) = self.consumer.take() {
            let _ = consumer.join();
        }
        unsafe { CloseTrace(PROCESSTRACE_HANDLE { Value: self.trace }) };
        drop(unsafe { Arc::from_raw(self.context) });
    }
}

#[cfg(test)]
mod tests {
    use super::{NetSession, Transfer, decode};
    use std::io::{Read, Write};
    use std::time::{Duration, Instant};

    fn event(pid: u32, size: u32) -> Vec<u8> {
        let mut data = Vec::new();
        data.extend_from_slice(&pid.to_le_bytes());
        data.extend_from_slice(&size.to_le_bytes());
        // Addresses and ports do not affect the counts.
        data.extend_from_slice(&[0; 32]);
        data
    }

    #[test]
    fn decodes_send_and_receive_for_both_ip_versions() {
        let data = event(4242, 1460);
        for (opcode, sent) in [(10, true), (11, false), (26, true), (27, false)] {
            assert_eq!(
                decode(opcode, 2, &data),
                Some(Transfer {
                    pid: 4242,
                    sent,
                    bytes: 1460
                })
            );
        }
    }

    #[test]
    fn ignores_copies_retransmits_old_versions_and_short_data() {
        let data = event(4242, 1460);
        for opcode in [12, 13, 14, 18, 34] {
            assert_eq!(decode(opcode, 2, &data), None, "Opcode {opcode}");
        }
        assert_eq!(decode(10, 1, &data), None);
        assert_eq!(decode(10, 2, &data[..6]), None);
        assert_eq!(decode(10, 2, &[]), None);
    }

    /// Generates real traffic over loopback. Without elevation, no session starts and the test
    /// skips its assertions.
    #[test]
    fn counts_real_loopback_traffic_for_this_process() {
        let Ok(session) = NetSession::start() else {
            return;
        };
        const PAYLOAD: usize = 4 * 1024 * 1024;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("Port");
        let address = listener.local_addr().expect("Adresse");
        let reader = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("Verbindung");
            let mut buffer = vec![0u8; 64 * 1024];
            let mut total = 0;
            while total < PAYLOAD {
                let read = stream.read(&mut buffer).expect("Lesen");
                if read == 0 {
                    break;
                }
                total += read;
            }
            total
        });
        let mut stream = std::net::TcpStream::connect(address).expect("Verbinden");
        stream.write_all(&vec![7u8; PAYLOAD]).expect("Schreiben");
        drop(stream);
        assert_eq!(reader.join().expect("Leser"), PAYLOAD);

        let own = std::process::id();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut counted = super::NetBytes::default();
        while Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(300));
            if let Some(bytes) = session.take().get(&own) {
                counted.sent += bytes.sent;
                counted.received += bytes.received;
            }
            if counted.sent >= PAYLOAD as u64 && counted.received >= PAYLOAD as u64 {
                break;
            }
        }
        assert!(
            counted.sent >= PAYLOAD as u64 && counted.received >= PAYLOAD as u64,
            "gezählt {counted:?}"
        );
        assert!(
            counted.sent < 2 * PAYLOAD as u64 && counted.received < 2 * PAYLOAD as u64,
            "doppelt gezählt: {counted:?}"
        );
    }
}
