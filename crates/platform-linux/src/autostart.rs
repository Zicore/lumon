//! Linux session startup entries from XDG Autostart (`autostart/*.desktop`) and systemd user
//! services.
//!
//! To disable an XDG entry, write a user copy with `Hidden=true` in the user's autostart
//! directory (by default `~/.config/autostart`). This leaves the system file intact and lets the
//! user reverse the change. Disable systemd services over D-Bus, as with
//! `systemctl --user disable`. Services enabled for all users require administrator privileges,
//! so the UI locks the toggle and explains why.
//!
//! File operations are platform independent. The tests also run on Windows.

use std::path::{Path, PathBuf};

use mon_model::autostart::{Autostart, AutostartKind};

const NEEDS_ADMIN: &str = "Enabled for all users; needs administrator rights";
const NOT_INSTALLED: &str = "Its program is not installed (TryExec)";
const OTHER_DESKTOPS: &str = "Starts only in other desktop environments (OnlyShowIn)";
const NOT_THIS_DESKTOP: &str = "Does not start in this desktop environment (NotShowIn)";

/// Session settings that determine whether an XDG entry runs.
#[derive(Clone, Debug, Default)]
pub struct Session {
    /// Desktop names from `XDG_CURRENT_DESKTOP`, such as `ubuntu` and `GNOME`.
    pub desktops: Vec<String>,
    /// Search path for programs specified by name.
    pub path: Vec<PathBuf>,
}

impl Session {
    pub fn current() -> Self {
        Self {
            desktops: std::env::var("XDG_CURRENT_DESKTOP")
                .unwrap_or_default()
                .split(':')
                .filter(|desktop| !desktop.is_empty())
                .map(str::to_string)
                .collect(),
            path: std::env::var_os("PATH")
                .map(|path| std::env::split_paths(&path).collect())
                .unwrap_or_default(),
        }
    }
}

/// Executable specified by path or found on the search path.
fn installed(program: &str, path: &[PathBuf]) -> bool {
    let executable = |file: &Path| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.metadata()
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        }
        #[cfg(not(unix))]
        {
            file.is_file()
        }
    };
    if program.contains('/') {
        executable(Path::new(program))
    } else {
        path.iter().any(|dir| executable(&dir.join(program)))
    }
}

/// Which XDG condition (`TryExec`, `OnlyShowIn` or `NotShowIn`) prevents an enabled entry from
/// running in this session.
fn start_condition(text: &str, session: &Session) -> Option<String> {
    let list = |key| -> Vec<String> {
        value(text, "Desktop Entry", key)
            .unwrap_or_default()
            .split(';')
            .filter(|desktop| !desktop.is_empty())
            .map(str::to_string)
            .collect()
    };
    let here = |desktops: &[String]| {
        desktops
            .iter()
            .any(|desktop| session.desktops.contains(desktop))
    };
    if let Some(program) = value(text, "Desktop Entry", "TryExec")
        && !installed(&program, &session.path)
    {
        return Some(NOT_INSTALLED.to_string());
    }
    let only = list("OnlyShowIn");
    if !only.is_empty() && !here(&only) {
        return Some(OTHER_DESKTOPS.to_string());
    }
    here(&list("NotShowIn")).then(|| NOT_THIS_DESKTOP.to_string())
}
/// Targets that start a user service at login.
const SESSION_TARGETS: [&str; 4] = [
    "default.target",
    "graphical-session-pre.target",
    "graphical-session.target",
    "xdg-desktop-autostart.target",
];

/// Values of a key in a `.desktop` or unit file section, in file order.
pub fn values(text: &str, section: &str, key: &str) -> Vec<String> {
    let mut inside = false;
    let mut found = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            inside = line == format!("[{section}]");
            continue;
        }
        if !inside || line.starts_with('#') {
            continue;
        }
        if let Some((name, value)) = line.split_once('=')
            && name.trim() == key
        {
            found.push(value.trim().to_string());
        }
    }
    found
}

fn value(text: &str, section: &str, key: &str) -> Option<String> {
    values(text, section, key).into_iter().next()
}

/// Sets a key in `[Desktop Entry]` and preserves all other lines.
pub fn with_value(text: &str, key: &str, new: &str) -> String {
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let mut inside = false;
    let mut end = None;
    let mut replaced = false;
    for (index, line) in lines.iter_mut().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            if inside && end.is_none() {
                end = Some(index);
            }
            inside = trimmed == "[Desktop Entry]";
            continue;
        }
        if inside
            && let Some((name, _)) = trimmed.split_once('=')
            && name.trim() == key
        {
            *line = format!("{key}={new}");
            replaced = true;
        }
    }
    if !replaced {
        let at = end.unwrap_or(lines.len());
        // Keep trailing blank lines after the new key.
        let at = (0..at)
            .rev()
            .find(|index| !lines[*index].trim().is_empty())
            .map_or(at, |index| index + 1);
        lines.insert(at, format!("{key}={new}"));
    }
    let mut result = lines.join("\n");
    result.push('\n');
    result
}

/// Command without file and URL placeholders (`%f`, `%U`, etc.).
fn command_of(exec: &str) -> String {
    exec.split_whitespace()
        .filter(|part| !(part.len() == 2 && part.starts_with('%')))
        .collect::<Vec<_>>()
        .join(" ")
}

fn program_of(command: &str) -> Option<String> {
    let command = command.trim();
    let program = match command.strip_prefix('"') {
        Some(rest) => rest.split('"').next()?,
        None => command.split_whitespace().next()?,
    };
    (!program.is_empty()).then(|| program.to_string())
}

fn desktop_files(dir: &Path) -> Vec<String> {
    let mut files: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".desktop"))
        .collect();
    files.sort();
    files
}

/// XDG startup entries for the current session. See [`xdg_entries_in`].
pub fn xdg_entries(user: &Path, system: &[PathBuf]) -> Vec<Autostart> {
    xdg_entries_in(user, system, &Session::current())
}

/// Reads XDG entries from user and system directories and evaluates startup conditions for
/// `session`. User files override system files with the same name.
pub fn xdg_entries_in(user: &Path, system: &[PathBuf], session: &Session) -> Vec<Autostart> {
    let mut names: Vec<String> = desktop_files(user);
    for dir in system {
        names.extend(desktop_files(dir));
    }
    names.sort();
    names.dedup();
    names
        .into_iter()
        .filter_map(|file| {
            let own = user.join(&file);
            let (path, all_users) = if own.is_file() {
                (own, false)
            } else {
                (
                    system
                        .iter()
                        .map(|dir| dir.join(&file))
                        .find(|path| path.is_file())?,
                    true,
                )
            };
            let text = std::fs::read_to_string(&path).ok()?;
            let entry = |key| value(&text, "Desktop Entry", key);
            let hidden = entry("Hidden").is_some_and(|hidden| hidden == "true");
            let off = entry("X-GNOME-Autostart-enabled").is_some_and(|on| on == "false");
            let command = command_of(&entry("Exec").unwrap_or_default());
            Some(Autostart {
                id: format!("xdg|{file}"),
                name: entry("Name")
                    .unwrap_or_else(|| file.trim_end_matches(".desktop").to_string()),
                kind: AutostartKind::Xdg,
                program: program_of(&command),
                command,
                publisher: None,
                location: path.to_string_lossy().into_owned(),
                all_users,
                enabled: !hidden && !off,
                inactive: start_condition(&text, session),
                locked: None,
            })
        })
        .collect()
}

/// Maximum number of temporary filenames to try when toggling an entry.
const TEMPORARY_ATTEMPTS: u32 = 16;

/// Process-specific temporary filename. Skip names already in use.
fn temporary_name(file: &str, attempt: u32) -> String {
    format!(".{file}.{}-{attempt}.lumon", std::process::id())
}

/// Toggles an XDG entry for the current user via the copy in `user`.
pub fn xdg_set(user: &Path, system: &[PathBuf], file: &str, on: bool) -> Result<(), String> {
    if file.contains('/') || !file.ends_with(".desktop") {
        return Err("unknown entry".to_string());
    }
    let own = user.join(file);
    let source = if own.is_file() {
        own.clone()
    } else {
        system
            .iter()
            .map(|dir| dir.join(file))
            .find(|path| path.is_file())
            .ok_or("unknown entry")?
    };
    let text = std::fs::read_to_string(&source).map_err(|error| error.to_string())?;
    let mut text = with_value(&text, "Hidden", if on { "false" } else { "true" });
    if value(&text, "Desktop Entry", "X-GNOME-Autostart-enabled").is_some() {
        text = with_value(
            &text,
            "X-GNOME-Autostart-enabled",
            if on { "true" } else { "false" },
        );
    }
    std::fs::create_dir_all(user).map_err(|error| error.to_string())?;
    // Write a new file and rename it over the user file. This replaces a symlink without
    // modifying its target, such as a system file or a file in a dotfiles directory. Exclusive
    // creation prevents following a symlink at the temporary path.
    let (temporary, mut written) = (0..TEMPORARY_ATTEMPTS)
        .find_map(|attempt| {
            let path = user.join(temporary_name(file, attempt));
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .ok()
                .map(|handle| (path, handle))
        })
        .ok_or("could not create a temporary file")?;
    let stored = std::io::Write::write_all(&mut written, text.as_bytes())
        .and_then(|()| written.sync_all())
        .and_then(|()| {
            drop(written);
            std::fs::rename(&temporary, &own)
        });
    stored.map_err(|error| {
        let _ = std::fs::remove_file(&temporary);
        error.to_string()
    })
}

/// Whether enabling this user service starts it at login.
pub fn starts_with_session(unit: &str) -> bool {
    values(unit, "Install", "WantedBy")
        .iter()
        .chain(&values(unit, "Install", "RequiredBy"))
        .flat_map(|targets| targets.split_whitespace())
        .any(|target| SESSION_TARGETS.contains(&target))
}

/// Startup entry derived from a systemd service's unit file and state.
pub fn systemd_entry(unit: &str, path: &str, text: &str, enabled: bool, global: bool) -> Autostart {
    let command = value(text, "Service", "ExecStart")
        .map(|exec| {
            exec.trim_start_matches(['-', '@', '+', '!', ':'])
                .to_string()
        })
        .unwrap_or_default();
    Autostart {
        id: format!("systemd|{unit}"),
        name: value(text, "Unit", "Description").unwrap_or_else(|| unit.to_string()),
        kind: AutostartKind::Systemd,
        program: program_of(&command),
        command,
        publisher: None,
        location: path.to_string(),
        all_users: global,
        enabled,
        inactive: None,
        locked: (global && enabled).then(|| NEEDS_ADMIN.to_string()),
    }
}

#[cfg(target_os = "linux")]
fn config_home() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
}

#[cfg(target_os = "linux")]
fn xdg_dirs() -> Option<(PathBuf, Vec<PathBuf>)> {
    let system = std::env::var("XDG_CONFIG_DIRS")
        .ok()
        .filter(|dirs| !dirs.is_empty())
        .unwrap_or_else(|| "/etc/xdg".to_string());
    Some((
        config_home()?.join("autostart"),
        system
            .split(':')
            .filter(|dir| dir.starts_with('/'))
            .map(|dir| PathBuf::from(dir).join("autostart"))
            .collect(),
    ))
}

#[cfg(all(target_os = "linux", feature = "session"))]
mod systemd {
    use zbus::blocking::{Connection, Proxy};

    use super::{Autostart, starts_with_session, systemd_entry};

    fn manager(connection: &Connection) -> zbus::Result<Proxy<'_>> {
        Proxy::new(
            connection,
            "org.freedesktop.systemd1",
            "/org/freedesktop/systemd1",
            "org.freedesktop.systemd1.Manager",
        )
    }

    /// Enabled for all users, as with `systemctl --global enable`.
    fn global(unit: &str) -> bool {
        super::SESSION_TARGETS.iter().any(|target| {
            ["/etc/systemd/user", "/usr/lib/systemd/user"]
                .iter()
                .any(|dir| std::path::Path::new(&format!("{dir}/{target}.wants/{unit}")).exists())
        })
    }

    pub fn list() -> Vec<Autostart> {
        let Ok(connection) = Connection::session() else {
            return Vec::new();
        };
        let Ok(manager) = manager(&connection) else {
            return Vec::new();
        };
        let Ok(files) = manager.call::<_, _, Vec<(String, String)>>("ListUnitFiles", &()) else {
            return Vec::new();
        };
        let mut found: Vec<Autostart> = files
            .into_iter()
            .filter(|(path, state)| {
                path.ends_with(".service") && (state == "enabled" || state == "disabled")
            })
            .filter_map(|(path, state)| {
                let unit = path.rsplit('/').next()?.to_string();
                let text = std::fs::read_to_string(&path).ok()?;
                starts_with_session(&text)
                    .then(|| systemd_entry(&unit, &path, &text, state == "enabled", global(&unit)))
            })
            .collect();
        found.sort_by(|left, right| left.id.cmp(&right.id));
        found.dedup_by(|left, right| left.id == right.id);
        found
    }

    pub fn set_enabled(unit: &str, on: bool) -> Result<(), String> {
        let connection = Connection::session().map_err(|error| error.to_string())?;
        let manager = manager(&connection).map_err(|error| error.to_string())?;
        let units = vec![unit.to_string()];
        let changes = if on {
            manager
                .call::<_, _, (bool, Vec<(String, String, String)>)>(
                    "EnableUnitFiles",
                    &(units, false, false),
                )
                .map(|(_, changes)| changes)
        } else {
            manager.call::<_, _, Vec<(String, String, String)>>("DisableUnitFiles", &(units, false))
        }
        .map_err(|error| error.to_string())?;
        manager
            .call::<_, _, ()>("Reload", &())
            .map_err(|error| error.to_string())?;
        if changes.is_empty() && !on && global(unit) {
            return Err(super::NEEDS_ADMIN.to_string());
        }
        Ok(())
    }
}

/// All startup entries for this session.
#[cfg(target_os = "linux")]
pub fn list() -> Vec<Autostart> {
    let mut found = xdg_dirs()
        .map(|(user, system)| xdg_entries(&user, &system))
        .unwrap_or_default();
    #[cfg(feature = "session")]
    found.extend(systemd::list());
    found
}

/// Enables or disables an entry from [`list`]. Errors are English UI strings.
#[cfg(target_os = "linux")]
pub fn set_enabled(id: &str, on: bool) -> Result<(), String> {
    match id.split_once('|') {
        Some(("xdg", file)) => {
            let (user, system) = xdg_dirs().ok_or("no home directory")?;
            xdg_set(&user, &system, file, on)
        }
        #[cfg(feature = "session")]
        Some(("systemd", unit)) => systemd::set_enabled(unit, on),
        _ => Err("unknown entry".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("lumon-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const SYSTEM_ENTRY: &str = "[Desktop Entry]\nType=Application\nName=Sync\nName[de]=Abgleich\nExec=/usr/bin/sync-agent --tray %U\n\n[Desktop Action New]\nName=New\n";

    #[test]
    fn a_system_entry_is_switched_off_with_a_user_copy_and_back_on() {
        let root = Dir::new("xdg");
        let user = root.0.join("user");
        let system = vec![root.0.join("system")];
        std::fs::create_dir_all(&system[0]).unwrap();
        std::fs::write(system[0].join("sync.desktop"), SYSTEM_ENTRY).unwrap();

        let entries = xdg_entries(&user, &system);
        assert_eq!(entries.len(), 1);
        let entry = &entries[0];
        assert_eq!(entry.name, "Sync");
        assert_eq!(entry.command, "/usr/bin/sync-agent --tray");
        assert_eq!(entry.program.as_deref(), Some("/usr/bin/sync-agent"));
        assert!(entry.enabled && entry.all_users);

        xdg_set(&user, &system, "sync.desktop", false).unwrap();
        // The system file stays intact.
        assert_eq!(
            std::fs::read_to_string(system[0].join("sync.desktop")).unwrap(),
            SYSTEM_ENTRY
        );
        let copy = std::fs::read_to_string(user.join("sync.desktop")).unwrap();
        assert!(
            copy.contains(
                "Exec=/usr/bin/sync-agent --tray %U\nHidden=true\n\n[Desktop Action New]"
            ),
            "{copy}"
        );
        let entry = &xdg_entries(&user, &system)[0];
        assert!(!entry.enabled && !entry.all_users);

        xdg_set(&user, &system, "sync.desktop", true).unwrap();
        assert!(xdg_entries(&user, &system)[0].enabled);
        assert!(xdg_set(&user, &system, "../escape.desktop", false).is_err());
        assert!(xdg_set(&user, &system, "missing.desktop", false).is_err());
    }

    /// Toggling replaces the user's symlink with a local copy and leaves the target intact.
    #[cfg(unix)]
    #[test]
    fn a_linked_user_entry_is_replaced_and_its_target_left_alone() {
        let root = Dir::new("xdg-link");
        let user = root.0.join("user");
        std::fs::create_dir_all(&user).unwrap();
        let target = root.0.join("dotfiles-sync.desktop");
        std::fs::write(&target, SYSTEM_ENTRY).unwrap();
        std::os::unix::fs::symlink(&target, user.join("sync.desktop")).unwrap();

        xdg_set(&user, &[], "sync.desktop", false).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), SYSTEM_ENTRY);
        let own = user.join("sync.desktop");
        assert!(
            !std::fs::symlink_metadata(&own)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(!xdg_entries(&user, &[])[0].enabled);
        assert_eq!(std::fs::read_dir(&user).unwrap().count(), 1, "keine Reste");
    }

    /// Never write through a symlink at a candidate temporary path.
    #[cfg(unix)]
    #[test]
    fn a_link_in_the_way_of_the_temporary_file_is_not_followed() {
        let root = Dir::new("xdg-temp");
        let user = root.0.join("user");
        std::fs::create_dir_all(&user).unwrap();
        std::fs::write(user.join("sync.desktop"), SYSTEM_ENTRY).unwrap();
        let unrelated = root.0.join("unrelated.txt");
        std::fs::write(&unrelated, "keep this data").unwrap();
        let link = |attempt| {
            std::os::unix::fs::symlink(
                &unrelated,
                user.join(temporary_name("sync.desktop", attempt)),
            )
            .unwrap();
        };
        // Skip occupied names and leave the symlinks intact.
        (0..3).for_each(link);
        xdg_set(&user, &[], "sync.desktop", false).unwrap();
        assert_eq!(
            std::fs::read_to_string(&unrelated).unwrap(),
            "keep this data"
        );
        assert!(!xdg_entries(&user, &[])[0].enabled);
        // If every name is taken, fail without writing anything.
        (3..TEMPORARY_ATTEMPTS).for_each(link);
        assert!(xdg_set(&user, &[], "sync.desktop", true).is_err());
        assert_eq!(
            std::fs::read_to_string(&unrelated).unwrap(),
            "keep this data"
        );
        assert!(!xdg_entries(&user, &[])[0].enabled);
    }

    /// An enabled entry can still fail to start. Report a missing program or a desktop mismatch.
    #[test]
    fn start_conditions_of_the_specification_are_shown() {
        let root = Dir::new("xdg-conditions");
        let bin = root.0.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let tool = bin.join("tool");
        std::fs::write(&tool, "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let write = |name: &str, extra: &str| {
            std::fs::write(
                root.0.join(format!("{name}.desktop")),
                format!("[Desktop Entry]\nName={name}\nExec=tool\n{extra}"),
            )
            .unwrap();
        };
        write("installed", "TryExec=tool\n");
        write(
            "missing",
            &format!("TryExec={}\n", root.0.join("gone").display()),
        );
        write("kde", "OnlyShowIn=KDE;\n");
        write("gnome", "OnlyShowIn=KDE;GNOME;\n");
        write("hidden-here", "NotShowIn=GNOME;\n");
        let session = Session {
            desktops: vec!["ubuntu".into(), "GNOME".into()],
            path: vec![bin],
        };
        let entries = xdg_entries_in(&root.0, &[], &session);
        let reason = |name: &str| {
            entries
                .iter()
                .find(|entry| entry.name == name)
                .unwrap()
                .inactive
                .clone()
        };
        assert_eq!(reason("installed"), None);
        assert_eq!(reason("gnome"), None);
        assert_eq!(reason("missing").as_deref(), Some(NOT_INSTALLED));
        assert_eq!(reason("kde").as_deref(), Some(OTHER_DESKTOPS));
        assert_eq!(reason("hidden-here").as_deref(), Some(NOT_THIS_DESKTOP));
        // Keep the toggle available so the user can disable a stale entry.
        assert!(
            entries
                .iter()
                .all(|entry| entry.locked.is_none() && entry.enabled)
        );
    }

    #[test]
    fn the_gnome_switch_counts_and_is_kept_in_step() {
        let root = Dir::new("gnome");
        let user = root.0.clone();
        std::fs::write(
            user.join("tray.desktop"),
            "[Desktop Entry]\nExec=tray\nX-GNOME-Autostart-enabled=false\n",
        )
        .unwrap();
        assert!(!xdg_entries(&user, &[])[0].enabled);
        xdg_set(&user, &[], "tray.desktop", true).unwrap();
        let text = std::fs::read_to_string(user.join("tray.desktop")).unwrap();
        assert!(text.contains("X-GNOME-Autostart-enabled=true"), "{text}");
        assert!(xdg_entries(&user, &[])[0].enabled);
    }

    /// Listing works on Linux even without a session bus. Each entry is unique and has a name.
    #[cfg(target_os = "linux")]
    #[test]
    fn every_entry_of_this_session_has_a_unique_id_and_a_name() {
        let entries = list();
        let mut ids: Vec<&str> = entries.iter().map(|entry| entry.id.as_str()).collect();
        ids.sort_unstable();
        let count = ids.len();
        ids.dedup();
        assert_eq!(ids.len(), count, "{entries:#?}");
        for entry in &entries {
            assert!(!entry.name.is_empty(), "{entry:?}");
        }
    }

    #[test]
    fn only_services_wanted_by_the_session_start_with_it() {
        let unit = "[Unit]\nDescription=Sync daemon\n\n[Service]\nExecStart=-/usr/bin/syncd --user\n\n[Install]\nWantedBy=default.target\n";
        assert!(starts_with_session(unit));
        assert!(!starts_with_session(
            "[Install]\nWantedBy=sockets.target timers.target\n"
        ));
        assert!(starts_with_session(
            "[Install]\nWantedBy=sockets.target graphical-session.target\n"
        ));
        let entry = systemd_entry(
            "syncd.service",
            "/usr/lib/systemd/user/syncd.service",
            unit,
            true,
            false,
        );
        assert_eq!(entry.name, "Sync daemon");
        assert_eq!(entry.command, "/usr/bin/syncd --user");
        assert_eq!(entry.locked, None);
        let global = systemd_entry("syncd.service", "", unit, true, true);
        assert!(global.locked.is_some() && global.all_users);
    }
}
