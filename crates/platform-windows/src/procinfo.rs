//! Process properties read once per process.

use std::collections::HashMap;

use mon_model::ProcKey;
use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, MIB_TCP_STATE_LISTEN, MIB_TCP6ROW_OWNER_PID, MIB_TCP6TABLE_OWNER_PID,
    MIB_TCPROW_OWNER_PID, MIB_TCPTABLE_OWNER_PID, TCP_TABLE_OWNER_PID_ALL,
};
use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6};
use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows_sys::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_VM_READ, QueryFullProcessImageNameW,
};

const PROCESS_BASIC_INFORMATION: i32 = 0;
const PROCESS_COMMAND_LINE_INFORMATION: i32 = 60;
/// 64-bit offsets for `PEB.ProcessParameters` and its `CurrentDirectory.DosPath` field.
const PEB_PROCESS_PARAMETERS: usize = 0x20;
const PARAMETERS_CURRENT_DIRECTORY: usize = 0x38;
const MAX_DIRECTORY_BYTES: usize = 32 * 1024;
const PROCESS_SEQUENCE_NUMBER: i32 = 92;
const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004_u32 as i32;
const MAX_COMMAND_BYTES: u32 = 64 * 1024;

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQueryInformationProcess(
        process: HANDLE,
        class: i32,
        info: *mut u8,
        length: u32,
        returned: *mut u32,
    ) -> i32;
}

struct ProcessHandle(HANDLE);

impl ProcessHandle {
    fn open(pid: u32, access: u32) -> Option<Self> {
        let handle = unsafe { OpenProcess(access, 0, pid) };
        (!handle.is_null()).then_some(Self(handle))
    }
}

impl Drop for ProcessHandle {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

fn read_memory(process: &ProcessHandle, address: usize, into: &mut [u8]) -> Option<()> {
    let mut read = 0usize;
    let ok = unsafe {
        ReadProcessMemory(
            process.0,
            address as *const core::ffi::c_void,
            into.as_mut_ptr().cast(),
            into.len(),
            &mut read,
        )
    };
    (ok != 0 && read == into.len()).then_some(())
}

fn read_usize(process: &ProcessHandle, address: usize) -> Option<usize> {
    let mut bytes = [0u8; size_of::<usize>()];
    read_memory(process, address, &mut bytes)?;
    Some(usize::from_le_bytes(bytes))
}

/// Reads the working directory from the process environment. It stays unknown without permission
/// to read process memory, as is common for other users' processes.
pub fn working_directory(pid: u32) -> Option<String> {
    let process = ProcessHandle::open(pid, PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ)?;
    // PROCESS_BASIC_INFORMATION starts with ExitStatus and PebBaseAddress.
    let mut basic = [0u8; 6 * size_of::<usize>()];
    let mut returned = 0u32;
    let status = unsafe {
        NtQueryInformationProcess(
            process.0,
            PROCESS_BASIC_INFORMATION,
            basic.as_mut_ptr(),
            basic.len() as u32,
            &mut returned,
        )
    };
    if status != 0 {
        return None;
    }
    let peb = usize::from_le_bytes(basic.get(8..16)?.try_into().ok()?);
    let parameters = read_usize(&process, peb.checked_add(PEB_PROCESS_PARAMETERS)?)?;
    // UNICODE_STRING stores byte length, capacity and a pointer.
    let mut unicode = [0u8; 16];
    read_memory(
        &process,
        parameters.checked_add(PARAMETERS_CURRENT_DIRECTORY)?,
        &mut unicode,
    )?;
    let length = usize::from(u16::from_le_bytes([unicode[0], unicode[1]]));
    let buffer = usize::from_le_bytes(unicode[8..16].try_into().ok()?);
    if length == 0 || length > MAX_DIRECTORY_BYTES || buffer == 0 {
        return None;
    }
    let mut bytes = vec![0u8; length];
    read_memory(&process, buffer, &mut bytes)?;
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|unit| u16::from_le_bytes(*unit))
        .collect();
    let path = String::from_utf16_lossy(&units);
    // Strip the trailing separator Windows adds to directories, except at the drive root.
    let trimmed = path.trim_end_matches('\\');
    Some(if trimmed.ends_with(':') {
        path
    } else {
        trimmed.to_string()
    })
}

/// Reads the command line. It stays unknown without access to the process.
pub fn command_line(pid: u32) -> Option<String> {
    let process = ProcessHandle::open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
    let mut needed = 0u32;
    let status = unsafe {
        NtQueryInformationProcess(
            process.0,
            PROCESS_COMMAND_LINE_INFORMATION,
            std::ptr::null_mut(),
            0,
            &mut needed,
        )
    };
    if status != STATUS_INFO_LENGTH_MISMATCH || needed == 0 || needed > MAX_COMMAND_BYTES {
        return None;
    }
    let mut buffer = vec![0u8; needed as usize];
    let status = unsafe {
        NtQueryInformationProcess(
            process.0,
            PROCESS_COMMAND_LINE_INFORMATION,
            buffer.as_mut_ptr(),
            needed,
            &mut needed,
        )
    };
    if status != 0 {
        return None;
    }
    // UNICODE_STRING contains length, capacity and a pointer into the same buffer.
    let length = u16::from_le_bytes(buffer.get(0..2)?.try_into().ok()?) as usize;
    let start = size_of::<usize>() * 2;
    let units: Vec<u16> = buffer
        .get(start..start + length)?
        .as_chunks::<2>()
        .0
        .iter()
        .map(|unit| u16::from_le_bytes(*unit))
        .collect();
    Some(String::from_utf16_lossy(&units))
}

/// Process sequence number since boot.
///
/// This system-wide number increments on every process start. The difference between two readings
/// includes processes that polling missed and requires no administrator privileges.
pub fn sequence_number(pid: u32) -> Option<u64> {
    let process = ProcessHandle::open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
    let mut value = 0u64;
    let mut returned = 0u32;
    let status = unsafe {
        NtQueryInformationProcess(
            process.0,
            PROCESS_SEQUENCE_NUMBER,
            (&raw mut value).cast(),
            size_of::<u64>() as u32,
            &mut returned,
        )
    };
    (status == 0 && value != 0).then_some(value)
}

/// Start time of a running process, as stored in [`ProcKey`].
pub fn start_time(pid: u32) -> Option<u64> {
    let process = ProcessHandle::open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    let ok =
        unsafe { GetProcessTimes(process.0, &mut created, &mut exited, &mut kernel, &mut user) };
    (ok != 0).then(|| (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
}

/// Checks whether the PID still refers to the same process.
pub fn is_same_process(key: ProcKey) -> bool {
    start_time(key.pid) == Some(key.start_time)
}

/// Full executable path.
pub fn image_path(pid: u32) -> Option<String> {
    let process = ProcessHandle::open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
    let mut buffer = vec![0u16; 32 * 1024];
    let mut length = buffer.len() as u32;
    let ok = unsafe {
        QueryFullProcessImageNameW(
            process.0,
            PROCESS_NAME_WIN32,
            buffer.as_mut_ptr(),
            &mut length,
        )
    };
    (ok != 0).then(|| String::from_utf16_lossy(&buffer[..length as usize]))
}

pub use mon_model::TcpUse;

const MIB_TCP_STATE_ESTABLISHED: u32 = 5;

/// Raw data for one address family. `u64` ensures proper structure alignment.
fn raw_tcp_table(family: u16) -> Option<Vec<u64>> {
    let family = u32::from(family);
    let mut size = 0u32;
    unsafe {
        GetExtendedTcpTable(
            std::ptr::null_mut(),
            &mut size,
            0,
            family,
            TCP_TABLE_OWNER_PID_ALL,
            0,
        )
    };
    if size == 0 {
        return None;
    }
    let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
    let status = unsafe {
        GetExtendedTcpTable(
            buffer.as_mut_ptr().cast(),
            &mut size,
            0,
            family,
            TCP_TABLE_OWNER_PID_ALL,
            0,
        )
    };
    (status == 0).then_some(buffer)
}

fn add_tcp_row(ports: &mut HashMap<u32, TcpUse>, pid: u32, state: u32, local_port: u32) {
    let entry = ports.entry(pid).or_default();
    if state == MIB_TCP_STATE_LISTEN as u32 {
        // The low 16 bits hold the port in network byte order.
        let port = u16::from_be((local_port & 0xFFFF) as u16);
        if !entry.listening.contains(&port) {
            entry.listening.push(port);
        }
    } else if state == MIB_TCP_STATE_ESTABLISHED {
        entry.established += 1;
    }
}

/// TCP usage by PID across IPv4 and IPv6. Many local services listen only on `::1`.
pub fn tcp_table() -> HashMap<u32, TcpUse> {
    let mut ports: HashMap<u32, TcpUse> = HashMap::new();
    if let Some(buffer) = raw_tcp_table(AF_INET) {
        let table = buffer.as_ptr().cast::<MIB_TCPTABLE_OWNER_PID>();
        let rows = unsafe {
            std::slice::from_raw_parts(
                (&raw const (*table).table).cast::<MIB_TCPROW_OWNER_PID>(),
                (*table).dwNumEntries as usize,
            )
        };
        for row in rows {
            add_tcp_row(&mut ports, row.dwOwningPid, row.dwState, row.dwLocalPort);
        }
    }
    if let Some(buffer) = raw_tcp_table(AF_INET6) {
        let table = buffer.as_ptr().cast::<MIB_TCP6TABLE_OWNER_PID>();
        let rows = unsafe {
            std::slice::from_raw_parts(
                (&raw const (*table).table).cast::<MIB_TCP6ROW_OWNER_PID>(),
                (*table).dwNumEntries as usize,
            )
        };
        for row in rows {
            add_tcp_row(&mut ports, row.dwOwningPid, row.dwState, row.dwLocalPort);
        }
    }
    ports
}

#[cfg(test)]
mod tests {
    use super::{command_line, image_path, is_same_process, sequence_number, tcp_table};
    use mon_model::ProcKey;

    #[test]
    fn reads_own_command_line() {
        let line = command_line(std::process::id()).expect("eigene Kommandozeile");
        assert!(
            line.to_lowercase().contains("mon_platform_windows"),
            "{line}"
        );
    }

    #[test]
    fn reads_own_image_path() {
        let path = image_path(std::process::id()).expect("eigener Pfad");
        assert!(path.to_lowercase().ends_with(".exe"), "{path}");
        assert!(std::path::Path::new(&path).is_absolute(), "{path}");
    }

    #[test]
    fn finds_ports_that_listen_on_ipv6_only() {
        let Ok(listener) = std::net::TcpListener::bind("[::1]:0") else {
            return; // IPv6 is unavailable on this host.
        };
        let port = listener.local_addr().expect("Adresse").port();
        let table = tcp_table();
        let own = table.get(&std::process::id()).expect("eigener Eintrag");
        assert!(own.listening.contains(&port), "{:?}", own.listening);
    }

    #[test]
    fn sequence_numbers_count_process_starts_system_wide() {
        use std::os::windows::process::CommandExt;
        let start = || {
            std::process::Command::new("cmd")
                .args(["/c", "ping -n 2 127.0.0.1 >NUL"])
                .creation_flags(0x0800_0000)
                .spawn()
                .expect("Kind")
        };
        let mut first = start();
        // Five short-lived processes start and exit between polls.
        for _ in 0..5 {
            let mut short = std::process::Command::new("cmd")
                .args(["/c", "exit"])
                .creation_flags(0x0800_0000)
                .spawn()
                .expect("Kind");
            let _ = short.wait();
        }
        let mut last = start();
        let (a, b) = (sequence_number(first.id()), sequence_number(last.id()));
        let _ = first.kill();
        let _ = last.kill();
        let _ = first.wait();
        let _ = last.wait();
        let (a, b) = (a.expect("Nummer"), b.expect("Nummer"));
        assert!(b >= a + 6, "{a} -> {b}");
    }

    #[test]
    fn identity_check_rejects_wrong_start_time() {
        assert!(!is_same_process(ProcKey {
            pid: std::process::id(),
            start_time: 1,
        }));
    }

    #[test]
    fn finds_a_listening_port_of_this_process() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("Adresse").port();
        let table = tcp_table();
        let own = table.get(&std::process::id()).expect("eigene Ports");
        assert!(
            own.listening.contains(&port),
            "{own:?} enthält {port} nicht"
        );
    }

    #[test]
    fn reads_the_working_directory_of_another_process() {
        let dir = std::env::temp_dir().join(format!("mon-cwd-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("Ordner");
        let mut child = std::process::Command::new("cmd.exe")
            .args(["/c", "ping -n 4 127.0.0.1 >nul"])
            .current_dir(&dir)
            .spawn()
            .expect("Kindprozess");
        let mut read = None;
        for _ in 0..50 {
            read = super::working_directory(child.id());
            if read.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let _ = child.kill();
        let _ = child.wait();
        let read = read.expect("lesbar");
        assert_eq!(
            std::path::Path::new(&read).canonicalize().ok(),
            dir.canonicalize().ok()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reads_the_own_working_directory() {
        let expected = std::env::current_dir().expect("Arbeitsverzeichnis");
        let read = super::working_directory(std::process::id()).expect("lesbar");
        assert_eq!(
            std::path::Path::new(&read).canonicalize().ok(),
            expected.canonicalize().ok()
        );
    }
}
