//! Windows data sources include the NT API, ETW, PDH, NVML and the sensor sidecar.
#![cfg(windows)]

pub mod actions;
pub mod app_icon;
pub mod autostart;
pub mod cpu_detail;
pub mod etw;
pub mod file_info;
pub mod gpu;
pub mod instance;
pub mod net;
pub mod probes;
pub mod procinfo;
pub mod sampler;
pub mod scan;
pub mod sensors;
pub mod system;
pub mod waitchain;

/// Tells the new process that the previous instance is still closing.
pub const RELAUNCHED_ARG: &str = "--relaunched";

/// Minimum working set that Windows keeps resident for this process.
const WORKING_SET_FLOOR: usize = 48 * 1024 * 1024;
const WORKING_SET_CEILING: usize = 1024 * 1024 * 1024;

/// Local time for display in the UI.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LocalTime {
    pub year: u16,
    pub month: u16,
    pub day: u16,
    pub hour: u16,
    pub minute: u16,
    pub second: u16,
}

/// Converts milliseconds since the Unix epoch (UTC) to local time, including daylight saving
/// time.
pub fn local_time(unix_ms: u64) -> Option<LocalTime> {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::Storage::FileSystem::FileTimeToLocalFileTime;
    use windows_sys::Win32::System::Time::FileTimeToSystemTime;
    // FILETIME counts 100 ns intervals since 1601.
    const UNIX_EPOCH_FILETIME: u64 = 116_444_736_000_000_000;
    let ticks = unix_ms
        .checked_mul(10_000)?
        .checked_add(UNIX_EPOCH_FILETIME)?;
    let utc = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let mut local = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut time: SYSTEMTIME = unsafe { std::mem::zeroed() };
    let ok = unsafe {
        FileTimeToLocalFileTime(&utc, &mut local) != 0
            && FileTimeToSystemTime(&local, &mut time) != 0
    };
    ok.then_some(LocalTime {
        year: time.wYear,
        month: time.wMonth,
        day: time.wDay,
        hour: time.wHour,
        minute: time.wMinute,
        second: time.wSecond,
    })
}

/// This process's committed memory, working set and private working set in bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OwnMemory {
    pub commit: usize,
    pub working_set: usize,
    pub private_working_set: usize,
}

pub fn own_memory() -> OwnMemory {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX2,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut counters: PROCESS_MEMORY_COUNTERS_EX2 = unsafe { std::mem::zeroed() };
    counters.cb = size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32;
    let ok = unsafe {
        K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut counters).cast(), counters.cb)
    };
    if ok == 0 {
        return OwnMemory::default();
    }
    OwnMemory {
        commit: counters.PrivateUsage,
        working_set: counters.WorkingSetSize,
        private_working_set: counters.PrivateWorkingSetSize,
    }
}

/// Trims unused pages from the process working set once.
///
/// For the background process after startup. `nvmlInit` allocates about 20 MB that the process
/// never reads again (ADR 0002). Windows retrieves needed pages from the standby list on the next
/// access. The minimum set by [`stay_responsive`] applies again after trimming.
pub fn trim_working_set() -> bool {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
    unsafe { SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX) != 0 }
}

/// Keeps the monitor responsive under heavy system load.
///
/// Runs the process at above-normal priority and keeps part of its working set resident. Neither
/// requires administrator privileges. Returns whether the minimum working set is active.
pub fn stay_responsive() -> bool {
    use windows_sys::Win32::System::Memory::{
        QUOTA_LIMITS_HARDWS_MAX_DISABLE, QUOTA_LIMITS_HARDWS_MIN_ENABLE, SetProcessWorkingSetSizeEx,
    };
    use windows_sys::Win32::System::Threading::{
        ABOVE_NORMAL_PRIORITY_CLASS, GetCurrentProcess, SetPriorityClass,
    };

    unsafe {
        let process = GetCurrentProcess();
        SetPriorityClass(process, ABOVE_NORMAL_PRIORITY_CLASS);
        SetProcessWorkingSetSizeEx(
            process,
            WORKING_SET_FLOOR,
            WORKING_SET_CEILING,
            QUOTA_LIMITS_HARDWS_MIN_ENABLE | QUOTA_LIMITS_HARDWS_MAX_DISABLE,
        ) != 0
    }
}

/// Raises the calling thread's priority above the other threads in this process.
pub fn raise_thread_priority() {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
    };

    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) };
}

/// Whether the process is elevated. Full mode requires elevation.
pub fn is_elevated() -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{
        GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    let mut token: HANDLE = std::ptr::null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return false;
    }
    let mut info = TOKEN_ELEVATION { TokenIsElevated: 0 };
    let mut written = 0;
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            (&raw mut info).cast(),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut written,
        )
    };
    unsafe { CloseHandle(token) };
    ok != 0 && info.TokenIsElevated != 0
}

/// Relaunches the same program with elevation. The user confirms the UAC prompt.
pub fn relaunch_elevated() -> Result<(), String> {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let exe = std::env::current_exe().map_err(|error| error.to_string())?;
    let file: Vec<u16> = exe
        .as_os_str()
        .to_string_lossy()
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let verb: Vec<u16> = "runas".encode_utf16().chain(Some(0)).collect();
    let parameters: Vec<u16> = RELAUNCHED_ARG.encode_utf16().chain(Some(0)).collect();
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            parameters.as_ptr(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    // The API defines values above 32 as success.
    if result as isize > 32 {
        Ok(())
    } else {
        Err("Restart as administrator was cancelled".to_string())
    }
}

#[cfg(test)]
mod tests {
    use windows_sys::Win32::System::Memory::{
        GetProcessWorkingSetSizeEx, QUOTA_LIMITS_HARDWS_MIN_ENABLE,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    #[test]
    fn working_set_floor_works_without_admin_rights() {
        assert!(super::stay_responsive());
        let (mut low, mut high, mut flags) = (0, 0, 0);
        let ok = unsafe {
            GetProcessWorkingSetSizeEx(GetCurrentProcess(), &mut low, &mut high, &mut flags)
        };
        assert_ne!(ok, 0);
        assert_eq!(low, super::WORKING_SET_FLOOR);
        assert_ne!(flags & QUOTA_LIMITS_HARDWS_MIN_ENABLE, 0);
    }
}
