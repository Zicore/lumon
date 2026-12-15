//! Startup entries shown in Task Manager, plus scheduled tasks triggered at logon or boot.
//!
//! Sources include the per-user and machine-wide `Run` and `RunOnce` registry keys (including the
//! 32-bit view), startup folders and Task Scheduler. For `Run` and startup folder entries,
//! toggling updates `Explorer\StartupApproved` and leaves the entry intact. Task Manager reflects
//! the same setting. Task Scheduler enables and disables tasks. Machine-wide changes require
//! administrator privileges. Without them, the UI keeps entries visible and explains why the
//! toggle is locked.
//!
//! Exclude built-in tasks under `\Microsoft\Windows\`, as Autoruns does when hiding Windows
//! entries. This keeps hundreds of system tasks out of the list.

use std::path::Path;

use mon_model::autostart::{Autostart, AutostartKind};
use windows::Win32::Foundation::{VARIANT_FALSE, VARIANT_TRUE};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, IPersistFile, STGM_READ,
};
use windows::Win32::System::TaskScheduler::{
    IExecAction, IRegisteredTask, ITaskFolder, ITaskService, TASK_ACTION_EXEC, TASK_ACTION_TYPE,
    TASK_ENUM_HIDDEN, TASK_TRIGGER_BOOT, TASK_TRIGGER_LOGON, TASK_TRIGGER_TYPE2, TaskScheduler,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Shell::{
    FOLDERID_CommonStartup, FOLDERID_Startup, IShellLinkW, KF_FLAG_DEFAULT, SHGetKnownFolderPath,
    ShellLink,
};
use windows::core::{BSTR, Interface, PCWSTR};
use windows_sys::Win32::Foundation::{ERROR_SUCCESS, FILETIME};
use windows_sys::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY, REG_BINARY,
    REG_EXPAND_SZ, REG_SZ, RRF_RT_REG_BINARY, RegCloseKey, RegEnumValueW, RegGetValueW,
    RegOpenKeyExW, RegSetKeyValueW,
};
use windows_sys::Win32::System::SystemInformation::GetSystemTimeAsFileTime;

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_ONCE: &str = r"Software\Microsoft\Windows\CurrentVersion\RunOnce";
const RUN_32: &str = r"Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Run";
const RUN_ONCE_32: &str = r"Software\WOW6432Node\Microsoft\Windows\CurrentVersion\RunOnce";
const APPROVED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved";
/// Built-in Windows tasks.
const WINDOWS_TASKS: &str = r"\Microsoft\Windows\";

const NEEDS_ADMIN: &str = "Needs administrator rights";
const RUNS_ONCE: &str = "Runs once at the next sign-in; Windows has no switch for it";
const NOT_FOUND: &str = "Its program was not found";

/// An enabled entry cannot run if its executable is missing. Check absolute paths only because
/// Windows resolves bare names through the search path.
fn missing(program: Option<&str>) -> Option<String> {
    let program = Path::new(program?);
    (program.is_absolute() && !program.exists()).then(|| NOT_FOUND.to_string())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hive {
    User,
    Machine,
}

impl Hive {
    fn key(self) -> HKEY {
        match self {
            Self::User => HKEY_CURRENT_USER,
            Self::Machine => HKEY_LOCAL_MACHINE,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::User => "HKCU",
            Self::Machine => "HKLM",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "HKCU" => Some(Self::User),
            "HKLM" => Some(Self::Machine),
            _ => None,
        }
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

fn from_wide(units: &[u16]) -> String {
    let end = units
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(units.len());
    String::from_utf16_lossy(&units[..end])
}

/// Expands environment variables such as `%ProgramFiles%`.
fn expand(text: &str) -> String {
    let source = wide(text);
    let mut buffer = vec![0u16; 1024];
    loop {
        let needed = unsafe {
            ExpandEnvironmentStringsW(source.as_ptr(), buffer.as_mut_ptr(), buffer.len() as u32)
        } as usize;
        if needed == 0 {
            return text.to_string();
        }
        if needed <= buffer.len() {
            return from_wide(&buffer);
        }
        buffer.resize(needed, 0);
    }
}

/// Extracts the executable from the start of a command. Use the quoted path if present, otherwise
/// read through `.exe` or stop at the first space if there is no extension.
pub fn program_of(command: &str) -> Option<String> {
    let command = command.trim();
    let program = if let Some(rest) = command.strip_prefix('"') {
        rest.split('"').next()?
    } else if let Some(end) = command.to_ascii_lowercase().find(".exe") {
        &command[..end + 4]
    } else {
        command.split(' ').next()?
    };
    (!program.is_empty()).then(|| program.to_string())
}

/// String values of a registry key in the 64-bit view.
fn values(hive: Hive, path: &str) -> Vec<(String, String)> {
    let mut key: HKEY = std::ptr::null_mut();
    let wide_path = wide(path);
    if unsafe {
        RegOpenKeyExW(
            hive.key(),
            wide_path.as_ptr(),
            0,
            KEY_READ | KEY_WOW64_64KEY,
            &mut key,
        )
    } != ERROR_SUCCESS
    {
        return Vec::new();
    }
    let mut found = Vec::new();
    for index in 0.. {
        let mut name = vec![0u16; 16_384];
        let mut name_length = name.len() as u32;
        let mut kind = 0u32;
        let mut data = vec![0u8; 64 * 1024];
        let mut data_length = data.len() as u32;
        let status = unsafe {
            RegEnumValueW(
                key,
                index,
                name.as_mut_ptr(),
                &mut name_length,
                std::ptr::null(),
                &mut kind,
                data.as_mut_ptr(),
                &mut data_length,
            )
        };
        if status != ERROR_SUCCESS {
            break;
        }
        if kind != REG_SZ && kind != REG_EXPAND_SZ {
            continue;
        }
        let units: Vec<u16> = data[..data_length as usize]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .collect();
        let name = String::from_utf16_lossy(&name[..name_length as usize]);
        let value = from_wide(&units);
        let value = if kind == REG_EXPAND_SZ {
            expand(&value)
        } else {
            value
        };
        // The unnamed default value is never a startup entry.
        if !name.is_empty() {
            found.push((name, value));
        }
    }
    unsafe { RegCloseKey(key) };
    found
}

/// Reads the `StartupApproved` state. As in Task Manager, a missing value means enabled. An even
/// first byte (2 or 6) means enabled and an odd one (3 or 7) means disabled.
fn approved_on(bytes: &[u8]) -> bool {
    bytes.first().is_none_or(|first| first % 2 == 0)
}

/// `StartupApproved` value. Only disabled entries include the time they were disabled.
fn approved_value(on: bool, now: FILETIME) -> [u8; 12] {
    let mut bytes = [0u8; 12];
    if on {
        bytes[0] = 2;
    } else {
        bytes[0] = 3;
        bytes[4..8].copy_from_slice(&now.dwLowDateTime.to_le_bytes());
        bytes[8..12].copy_from_slice(&now.dwHighDateTime.to_le_bytes());
    }
    bytes
}

fn read_approved(hive: Hive, path: &str, name: &str) -> bool {
    let path = wide(path);
    let name = wide(name);
    let mut bytes = [0u8; 64];
    let mut size = bytes.len() as u32;
    let status = unsafe {
        RegGetValueW(
            hive.key(),
            path.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_BINARY,
            std::ptr::null_mut(),
            bytes.as_mut_ptr().cast(),
            &mut size,
        )
    };
    status != ERROR_SUCCESS || approved_on(&bytes[..size as usize])
}

fn write_approved(hive: Hive, path: &str, name: &str, on: bool) -> Result<(), String> {
    let mut now = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    unsafe { GetSystemTimeAsFileTime(&mut now) };
    let bytes = approved_value(on, now);
    let path = wide(path);
    let name = wide(name);
    let status = unsafe {
        RegSetKeyValueW(
            hive.key(),
            path.as_ptr(),
            name.as_ptr(),
            REG_BINARY,
            bytes.as_ptr().cast(),
            bytes.len() as u32,
        )
    };
    match status {
        ERROR_SUCCESS => Ok(()),
        // ERROR_ACCESS_DENIED
        5 => Err(NEEDS_ADMIN.to_string()),
        other => Err(format!("Registry error {other}")),
    }
}

/// Publisher from the executable's version information.
fn publisher(program: Option<&str>) -> Option<String> {
    crate::file_info::load(program?).and_then(|info| info.company)
}

fn admin_lock(all_users: bool, elevated: bool) -> Option<String> {
    (all_users && !elevated).then(|| NEEDS_ADMIN.to_string())
}

fn registry(elevated: bool, found: &mut Vec<Autostart>) {
    let sources = [
        (Hive::User, RUN, Some("Run"), AutostartKind::Registry),
        (Hive::Machine, RUN, Some("Run"), AutostartKind::Registry),
        (
            Hive::Machine,
            RUN_32,
            Some("Run32"),
            AutostartKind::Registry,
        ),
        (Hive::User, RUN_ONCE, None, AutostartKind::RunOnce),
        (Hive::Machine, RUN_ONCE, None, AutostartKind::RunOnce),
        (Hive::Machine, RUN_ONCE_32, None, AutostartKind::RunOnce),
    ];
    for (hive, path, approved, kind) in sources {
        for (name, command) in values(hive, path) {
            let program = program_of(&command);
            let all_users = hive == Hive::Machine;
            let (id, enabled, locked) = match approved {
                Some(list) => (
                    format!("run|{}|{list}|{name}", hive.name()),
                    read_approved(hive, &format!(r"{APPROVED}\{list}"), &name),
                    admin_lock(all_users, elevated),
                ),
                None => (
                    format!("once|{}|{path}|{name}", hive.name()),
                    true,
                    Some(RUNS_ONCE.to_string()),
                ),
            };
            found.push(Autostart {
                id,
                publisher: publisher(program.as_deref()),
                inactive: missing(program.as_deref()),
                program,
                name,
                kind,
                command,
                location: format!(r"{}\{path}", hive.name()),
                all_users,
                enabled,
                locked,
            });
        }
    }
}

fn known_folder(id: &windows::core::GUID) -> Option<String> {
    let path = unsafe { SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None) }.ok()?;
    let text = unsafe { path.to_string() }.ok();
    unsafe { CoTaskMemFree(Some(path.as_ptr().cast())) };
    text
}

/// Shortcut target and arguments.
fn shortcut(path: &Path) -> Option<(String, String)> {
    let link: IShellLinkW =
        unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }.ok()?;
    let file: IPersistFile = link.cast().ok()?;
    let name = wide(&path.to_string_lossy());
    unsafe { file.Load(PCWSTR(name.as_ptr()), STGM_READ) }.ok()?;
    let mut target = vec![0u16; 1024];
    unsafe { link.GetPath(&mut target, std::ptr::null_mut(), 0) }.ok()?;
    let mut arguments = vec![0u16; 4096];
    let _ = unsafe { link.GetArguments(&mut arguments) };
    let target = from_wide(&target);
    (!target.is_empty()).then(|| (target, from_wide(&arguments)))
}

fn folders(elevated: bool, found: &mut Vec<Autostart>) {
    for (hive, folder) in [
        (Hive::User, &FOLDERID_Startup),
        (Hive::Machine, &FOLDERID_CommonStartup),
    ] {
        let Some(folder) = known_folder(folder) else {
            continue;
        };
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let file = entry.file_name().to_string_lossy().into_owned();
            if file.eq_ignore_ascii_case("desktop.ini") || !path.is_file() {
                continue;
            }
            let is_link = path
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("lnk"));
            let (program, command) = match is_link.then(|| shortcut(&path)).flatten() {
                Some((target, arguments)) if arguments.is_empty() => (target.clone(), target),
                Some((target, arguments)) => (target.clone(), format!("\"{target}\" {arguments}")),
                None => {
                    let path = path.to_string_lossy().into_owned();
                    (path.clone(), path)
                }
            };
            let all_users = hive == Hive::Machine;
            found.push(Autostart {
                id: format!("folder|{}|{file}", hive.name()),
                name: path
                    .file_stem()
                    .map_or_else(|| file.clone(), |stem| stem.to_string_lossy().into_owned()),
                kind: AutostartKind::Folder,
                command,
                publisher: publisher(Some(&program)),
                inactive: missing(Some(&program)),
                program: Some(program),
                location: path.to_string_lossy().into_owned(),
                all_users,
                enabled: read_approved(hive, &format!(r"{APPROVED}\StartupFolder"), &file),
                locked: admin_lock(all_users, elevated),
            });
        }
    }
}

/// COM initialization for the duration of a call on this thread.
struct Com;

impl Com {
    fn start() -> Option<Self> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .is_ok()
            .then_some(Self)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

fn task_service() -> Option<ITaskService> {
    let service: ITaskService =
        unsafe { CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER) }.ok()?;
    let none = VARIANT::default();
    unsafe { service.Connect(&none, &none, &none, &none) }.ok()?;
    Some(service)
}

fn text(read: impl FnOnce(*mut BSTR) -> windows::core::Result<()>) -> String {
    let mut value = BSTR::new();
    read(&mut value).map_or_else(|_| String::new(), |()| value.to_string())
}

/// Whether the task runs at logon or boot.
fn starts_with_session(task: &IRegisteredTask) -> Option<bool> {
    let triggers = unsafe { task.Definition().ok()?.Triggers().ok()? };
    let mut count = 0;
    unsafe { triggers.Count(&mut count) }.ok()?;
    Some((1..=count).any(|index| {
        let mut kind = TASK_TRIGGER_TYPE2::default();
        unsafe { triggers.get_Item(index) }
            .and_then(|trigger| unsafe { trigger.Type(&mut kind) })
            .is_ok()
            && (kind == TASK_TRIGGER_LOGON || kind == TASK_TRIGGER_BOOT)
    }))
}

/// First program the task launches, including arguments.
fn task_command(task: &IRegisteredTask) -> Option<(String, String)> {
    let actions = unsafe { task.Definition().ok()?.Actions().ok()? };
    let mut count = 0;
    unsafe { actions.Count(&mut count) }.ok()?;
    (1..=count).find_map(|index| {
        let action = unsafe { actions.get_Item(index) }.ok()?;
        let mut kind = TASK_ACTION_TYPE::default();
        unsafe { action.Type(&mut kind) }.ok()?;
        if kind != TASK_ACTION_EXEC {
            return None;
        }
        let exec: IExecAction = action.cast().ok()?;
        let path = expand(text(|value| unsafe { exec.Path(value) }).trim_matches('"'));
        let arguments = text(|value| unsafe { exec.Arguments(value) });
        Some((path, arguments))
    })
}

/// Only tasks running as the current user can be toggled without administrator privileges.
fn own_task(task: &IRegisteredTask, user: &str) -> bool {
    let Some(principal) = (unsafe {
        task.Definition()
            .and_then(|definition| definition.Principal())
    })
    .ok() else {
        return false;
    };
    let owner = text(|value| unsafe { principal.UserId(value) });
    let owner = owner.rsplit('\\').next().unwrap_or_default();
    !user.is_empty() && owner.eq_ignore_ascii_case(user)
}

fn collect_tasks(folder: &ITaskFolder, elevated: bool, user: &str, found: &mut Vec<Autostart>) {
    if let Ok(tasks) = unsafe { folder.GetTasks(TASK_ENUM_HIDDEN.0) } {
        let count = unsafe { tasks.Count() }.unwrap_or(0);
        for index in 1..=count {
            let Ok(task) = (unsafe { tasks.get_Item(&VARIANT::from(index)) }) else {
                continue;
            };
            if starts_with_session(&task) != Some(true) {
                continue;
            }
            let path = unsafe { task.Path() }
                .map(|path| path.to_string())
                .unwrap_or_default();
            let (program, arguments) = task_command(&task).unwrap_or_default();
            let program = (!program.is_empty()).then_some(program);
            let author = unsafe {
                task.Definition()
                    .and_then(|definition| definition.RegistrationInfo())
            }
            .ok()
            .map(|info| text(|value| unsafe { info.Author(value) }))
            .filter(|author| !author.is_empty() && !author.starts_with('$'));
            let own = own_task(&task, user);
            found.push(Autostart {
                id: format!("task|{path}"),
                name: unsafe { task.Name() }
                    .map(|name| name.to_string())
                    .unwrap_or_default(),
                kind: AutostartKind::Task,
                command: match &program {
                    Some(program) if arguments.is_empty() => program.clone(),
                    Some(program) => format!("\"{program}\" {arguments}"),
                    None => String::new(),
                },
                publisher: publisher(program.as_deref()).or(author),
                inactive: missing(program.as_deref()),
                program,
                location: path,
                all_users: !own,
                enabled: unsafe { task.Enabled() }.is_ok_and(|on| on.as_bool()),
                locked: admin_lock(!own, elevated),
            });
        }
    }
    if let Ok(folders) = unsafe { folder.GetFolders(0) } {
        let count = unsafe { folders.Count() }.unwrap_or(0);
        for index in 1..=count {
            let Ok(child) = (unsafe { folders.get_Item(&VARIANT::from(index)) }) else {
                continue;
            };
            let path = unsafe { child.Path() }
                .map(|path| path.to_string())
                .unwrap_or_default();
            if format!("{path}\\").eq_ignore_ascii_case(WINDOWS_TASKS) {
                continue;
            }
            collect_tasks(&child, elevated, user, found);
        }
    }
}

fn tasks(elevated: bool, found: &mut Vec<Autostart>) {
    let Some(service) = task_service() else {
        return;
    };
    let Ok(root) = (unsafe { service.GetFolder(&BSTR::from("\\")) }) else {
        return;
    };
    let user = std::env::var("USERNAME").unwrap_or_default();
    collect_tasks(&root, elevated, &user, found);
}

/// All startup entries on this computer. Enumeration can take several hundred milliseconds, so
/// keep it out of the render loop.
pub fn list() -> Vec<Autostart> {
    let _com = Com::start();
    let elevated = crate::is_elevated();
    let mut found = Vec::new();
    registry(elevated, &mut found);
    folders(elevated, &mut found);
    tasks(elevated, &mut found);
    found
}

/// Enables or disables an entry from [`list`]. Errors are English UI strings.
pub fn set_enabled(id: &str, on: bool) -> Result<(), String> {
    let mut parts = id.splitn(4, '|');
    match parts.next() {
        Some("run") => {
            let hive = parts.next().and_then(Hive::parse).ok_or("unknown entry")?;
            let list = parts.next().filter(|list| ["Run", "Run32"].contains(list));
            let name = parts.next().ok_or("unknown entry")?;
            let list = list.ok_or("unknown entry")?;
            write_approved(hive, &format!(r"{APPROVED}\{list}"), name, on)
        }
        Some("folder") => {
            let hive = parts.next().and_then(Hive::parse).ok_or("unknown entry")?;
            let rest: Vec<&str> = parts.collect();
            let file = rest.join("|");
            write_approved(hive, &format!(r"{APPROVED}\StartupFolder"), &file, on)
        }
        Some("task") => {
            let path = &id["task|".len()..];
            let _com = Com::start();
            let service = task_service().ok_or("Task Scheduler is not available")?;
            let root =
                unsafe { service.GetFolder(&BSTR::from("\\")) }.map_err(|error| error.message())?;
            let task =
                unsafe { root.GetTask(&BSTR::from(path)) }.map_err(|error| error.message())?;
            unsafe { task.SetEnabled(if on { VARIANT_TRUE } else { VARIANT_FALSE }) }.map_err(
                |error| {
                    if error.code().0 as u32 == 0x8007_0005 {
                        NEEDS_ADMIN.to_string()
                    } else {
                        error.message()
                    }
                },
            )
        }
        Some("once") => Err(RUNS_ONCE.to_string()),
        _ => Err("unknown entry".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_approved_flag_reads_and_writes_like_task_manager() {
        assert!(approved_on(&[]));
        assert!(approved_on(&[2, 0, 0, 0]));
        assert!(approved_on(&[6, 0, 0, 0]));
        assert!(!approved_on(&[3, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8]));
        assert!(!approved_on(&[7]));
        let now = FILETIME {
            dwLowDateTime: 0x0403_0201,
            dwHighDateTime: 0x0807_0605,
        };
        assert_eq!(
            approved_value(true, now),
            [2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
        );
        assert_eq!(
            approved_value(false, now),
            [3, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8]
        );
    }

    /// Read and write only a dedicated test key to preserve actual startup entries.
    #[test]
    fn a_switched_entry_reads_back_and_the_registry_value_stays() {
        let path = format!(r"Software\Lumon-test-autostart-{}", std::process::id());
        assert!(read_approved(Hive::User, &path, "Example"), "ohne Wert an");
        write_approved(Hive::User, &path, "Example", false).unwrap();
        assert!(!read_approved(Hive::User, &path, "Example"));
        write_approved(Hive::User, &path, "Example", true).unwrap();
        assert!(read_approved(Hive::User, &path, "Example"));
        let wide_path = wide(&path);
        unsafe {
            windows_sys::Win32::System::Registry::RegDeleteTreeW(
                HKEY_CURRENT_USER,
                wide_path.as_ptr(),
            )
        };
    }

    #[test]
    fn the_program_is_read_from_the_command() {
        assert_eq!(
            program_of(r#""C:\Program Files\App\app.exe" --background"#).as_deref(),
            Some(r"C:\Program Files\App\app.exe")
        );
        assert_eq!(
            program_of(r"C:\Program Files\App\app.exe /min").as_deref(),
            Some(r"C:\Program Files\App\app.exe")
        );
        assert_eq!(
            program_of(r"rundll32 shell32.dll").as_deref(),
            Some("rundll32")
        );
        assert_eq!(program_of("  "), None);
    }

    fn task_enabled(path: &str) -> Option<bool> {
        let _com = Com::start();
        let root = unsafe { task_service()?.GetFolder(&BSTR::from("\\")) }.ok()?;
        let task = unsafe { root.GetTask(&BSTR::from(path)) }.ok()?;
        unsafe { task.Enabled() }.ok().map(|on| on.as_bool())
    }

    /// Create a task for the current user and delete it after the test.
    #[test]
    fn an_own_task_is_switched_off_and_on() {
        let name = format!("Lumon-test-autostart-{}", std::process::id());
        let created = std::process::Command::new("schtasks")
            .args(["/Create", "/F", "/TN", &name, "/TR", "cmd.exe /c exit"])
            .args(["/SC", "ONCE", "/ST", "23:59"])
            .output()
            .unwrap();
        assert!(created.status.success(), "{created:?}");
        let path = format!(r"\{name}");
        let id = format!("task|{path}");
        let result = (|| {
            set_enabled(&id, false)?;
            let off = task_enabled(&path);
            set_enabled(&id, true)?;
            Ok::<_, String>((off, task_enabled(&path)))
        })();
        let _ = std::process::Command::new("schtasks")
            .args(["/Delete", "/F", "/TN", &name])
            .output();
        assert_eq!(result, Ok((Some(false), Some(true))));
    }

    /// Listing works without elevation. Each entry is unique and has a name.
    #[test]
    fn every_entry_has_a_unique_id_and_a_name() {
        let entries = list();
        let mut ids: Vec<&str> = entries.iter().map(|entry| entry.id.as_str()).collect();
        ids.sort_unstable();
        let count = ids.len();
        ids.dedup();
        assert_eq!(ids.len(), count, "{entries:#?}");
        for entry in &entries {
            assert!(!entry.name.is_empty(), "{entry:?}");
            assert!(
                entry.kind != AutostartKind::Task || !entry.location.starts_with(WINDOWS_TASKS),
                "{entry:?}"
            );
        }
    }
}
