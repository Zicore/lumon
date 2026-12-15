//! Process actions always run with the user's privileges.

use mon_model::ProcKey;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Threading::{
    IDLE_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS, OpenProcess,
    PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
    PROCESS_POWER_THROTTLING_STATE, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_INFORMATION,
    PROCESS_SUSPEND_RESUME, PROCESS_TERMINATE, ProcessPowerThrottling, SetPriorityClass,
    SetProcessInformation, TerminateProcess,
};

use crate::procinfo::is_same_process;

/// Exit code for processes terminated by the monitor. The name and value are arbitrary but fixed.
const TERMINATED_EXIT_CODE: u32 = 0xDEAD_0001;

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtSuspendProcess(process: HANDLE) -> i32;
    fn NtResumeProcess(process: HANDLE) -> i32;
}

/// Never act on these processes, even as part of a process tree.
const PROTECTED: &[&str] = &[
    "system",
    "registry",
    "smss.exe",
    "csrss.exe",
    "wininit.exe",
    "winlogon.exe",
    "services.exe",
    "lsass.exe",
    "svchost.exe",
    "dwm.exe",
    "fontdrvhost.exe",
    "memory compression",
    "leerlauf",
];

pub fn is_protected(name: &str, pid: u32) -> bool {
    if pid <= 4 || pid == std::process::id() {
        return true;
    }
    let name = name.to_lowercase();
    PROTECTED.contains(&name.as_str())
}

/// A handle to this specific process. Windows cannot reuse its PID while the handle remains open.
pub(crate) struct Target(HANDLE);

impl Target {
    /// Opens the process only if its identity still matches.
    pub(crate) fn open(key: ProcKey, access: u32) -> Result<Self, String> {
        if !is_same_process(key) {
            return Err("Process no longer running".to_string());
        }
        let handle = unsafe { OpenProcess(access | PROCESS_QUERY_LIMITED_INFORMATION, 0, key.pid) };
        if handle.is_null() {
            return Err(format!(
                "Access denied: {}",
                std::io::Error::last_os_error()
            ));
        }
        let target = Self(handle);
        // Recheck the identity because the PID may have changed hands between the check and the
        // open.
        if is_same_process(key) {
            Ok(target)
        } else {
            Err("Process no longer running".to_string())
        }
    }
}

impl Drop for Target {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

fn set_throttle(handle: HANDLE, enabled: bool) -> Result<(), String> {
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: if enabled {
            PROCESS_POWER_THROTTLING_EXECUTION_SPEED
        } else {
            0
        },
    };
    let ok = unsafe {
        SetProcessInformation(
            handle,
            ProcessPowerThrottling,
            (&raw const state).cast(),
            size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    let priority = if enabled {
        IDLE_PRIORITY_CLASS
    } else {
        NORMAL_PRIORITY_CLASS
    };
    if unsafe { SetPriorityClass(handle, priority) } == 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    Ok(())
}

/// Throttles the process with EcoQoS and the lowest priority.
pub fn throttle(key: ProcKey) -> Result<(), String> {
    let target = Target::open(key, PROCESS_SET_INFORMATION)?;
    set_throttle(target.0, true)
}

pub fn unthrottle(key: ProcKey) -> Result<(), String> {
    let target = Target::open(key, PROCESS_SET_INFORMATION)?;
    set_throttle(target.0, false)
}

pub fn suspend(key: ProcKey) -> Result<(), String> {
    let target = Target::open(key, PROCESS_SUSPEND_RESUME)?;
    let status = unsafe { NtSuspendProcess(target.0) };
    if status < 0 {
        return Err(format!("NtSuspendProcess: 0x{:08X}", status as u32));
    }
    Ok(())
}

pub fn resume(key: ProcKey) -> Result<(), String> {
    let target = Target::open(key, PROCESS_SUSPEND_RESUME)?;
    let status = unsafe { NtResumeProcess(target.0) };
    if status < 0 {
        return Err(format!("NtResumeProcess: 0x{:08X}", status as u32));
    }
    Ok(())
}

pub fn terminate(key: ProcKey) -> Result<(), String> {
    let target = Target::open(key, PROCESS_TERMINATE)?;
    if unsafe { TerminateProcess(target.0, TERMINATED_EXIT_CODE) } == 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{is_protected, resume, suspend, terminate, throttle, unthrottle};
    use crate::sampler::Sampler;
    use mon_model::ProcKey;
    use std::os::windows::process::CommandExt;
    use std::process::{Child, Command};
    use std::time::{Duration, Instant};

    fn spawn_sleeper() -> (Child, ProcKey) {
        let child = Command::new("cmd")
            .args(["/c", "ping -n 30 127.0.0.1 >NUL"])
            .creation_flags(0x0800_0000)
            .spawn()
            .expect("Kind starten");
        std::thread::sleep(Duration::from_millis(100));
        let mut sampler = Sampler::new();
        let mut samples = Vec::new();
        sampler.sample(&mut samples).expect("Sampling");
        let key = samples
            .iter()
            .find(|sample| sample.key.pid == child.id())
            .expect("Kind im Sampling")
            .key;
        (child, key)
    }

    #[test]
    fn protects_critical_processes_and_itself() {
        assert!(is_protected("csrss.exe", 700));
        assert!(is_protected("SVCHOST.EXE", 700));
        assert!(is_protected("irgendwas.exe", 4));
        assert!(is_protected("test.exe", std::process::id()));
        assert!(!is_protected("node.exe", 7000));
    }

    #[test]
    fn terminate_refuses_a_reused_pid() {
        let (mut child, key) = spawn_sleeper();
        let wrong = ProcKey {
            pid: key.pid,
            start_time: key.start_time + 1,
        };
        assert!(terminate(wrong).is_err());
        assert!(
            child.try_wait().expect("Status").is_none(),
            "darf nicht enden"
        );
        terminate(key).expect("beenden");
        let begin = Instant::now();
        while child.try_wait().expect("Status").is_none() {
            assert!(begin.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn suspend_resume_and_throttle_work_on_own_child() {
        let (mut child, key) = spawn_sleeper();
        suspend(key).expect("pausieren");
        resume(key).expect("fortsetzen");
        throttle(key).expect("drosseln");
        unthrottle(key).expect("Drosselung aufheben");
        let _ = child.kill();
        let _ = child.wait();
    }
}
