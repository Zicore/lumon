//! On Windows, start the process suspended and resume it only inside a Job Object with resource
//! limits.

use std::fs::File;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command};
use std::time::Duration;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::Security::{
    GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
};
use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
    JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcessToken, WaitForSingleObject,
};

use super::COMMIT_LIMIT;

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtResumeProcess(process: HANDLE) -> i32;
}

const CREATE_SUSPENDED: u32 = 0x0000_0004;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub const ELEVATED: &str =
    "the app runs as administrator; extensions start only without administrator rights";

pub struct Contained(HANDLE);

impl Drop for Contained {
    fn drop(&mut self) {
        // Windows terminates all processes in the job when the last handle closes.
        unsafe { CloseHandle(self.0) };
    }
}

/// Whether this process is elevated. An error leaves elevation unknown.
pub fn is_elevated() -> Result<bool, String> {
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut size = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            (&raw mut elevation).cast(),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut size,
        );
        let error = std::io::Error::last_os_error();
        CloseHandle(token);
        if ok == 0 {
            return Err(error.to_string());
        }
        Ok(elevation.TokenIsElevated != 0)
    }
}

/// Opens the executable and prevents changes or replacement until after launch.
pub fn open_entry(path: &Path) -> std::io::Result<File> {
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(path)
}

pub fn spawn(mut command: Command) -> std::io::Result<Child> {
    command.spawn()
}

pub fn command(path: &Path, _: &File) -> Result<Command, String> {
    let mut command = Command::new(path);
    command.creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW);
    Ok(command)
}

/// Configure the Job Object limits and assign the suspended process before resuming it.
pub fn contain(child: &Child) -> Result<Contained, String> {
    let process = child.as_raw_handle() as HANDLE;
    let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if job.is_null() {
        return Err(format!("job: {}", std::io::Error::last_os_error()));
    }
    let job = Contained(job);
    let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
        | JOB_OBJECT_LIMIT_PROCESS_MEMORY
        | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION
        | JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
    // Allow exactly one process so no child can keep handles open.
    limits.BasicLimitInformation.ActiveProcessLimit = 1;
    limits.ProcessMemoryLimit = COMMIT_LIMIT;
    let ok = unsafe {
        SetInformationJobObject(
            job.0,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    };
    if ok == 0 {
        return Err(format!("job limits: {}", std::io::Error::last_os_error()));
    }
    if unsafe { AssignProcessToJobObject(job.0, process) } == 0 {
        return Err(format!("job: {}", std::io::Error::last_os_error()));
    }
    let status = unsafe { NtResumeProcess(process) };
    if status < 0 {
        return Err(format!("resume: 0x{:08X}", status as u32));
    }
    Ok(job)
}

/// Terminates the process via the Job Object without waiting.
pub fn end(contained: Contained, _: Child) {
    drop(contained);
}

/// Terminates the process and waits up to `wait` for it to exit.
pub fn end_and_wait(contained: Contained, child: Child, wait: Duration) {
    let process = child.as_raw_handle() as HANDLE;
    drop(contained);
    unsafe { WaitForSingleObject(process, wait.as_millis() as u32) };
}
