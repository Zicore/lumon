//! Programs launched at login or boot, collected from all startup sources on a host.

/// Origin of a startup entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum AutostartKind {
    /// Windows registry `Run` key.
    Registry,
    /// Windows registry `RunOnce` key. Runs once at the next login.
    RunOnce,
    /// Windows Startup folder.
    Folder,
    /// Windows scheduled task triggered at login or boot.
    Task,
    /// XDG autostart on Linux (`autostart/*.desktop`).
    Xdg,
    /// systemd service in the user's session.
    Systemd,
}

/// A single startup entry.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Autostart {
    /// Host-local unique ID used to enable or disable this entry.
    pub id: String,
    pub name: String,
    pub kind: AutostartKind,
    /// Command as launched.
    pub command: String,
    /// Executable path, if it can be inferred from the command.
    pub program: Option<String>,
    /// Publisher from the executable or entry, if known.
    pub publisher: Option<String>,
    /// Registry key, file or task path containing this entry.
    pub location: String,
    /// Applies to all users on this host.
    pub all_users: bool,
    pub enabled: bool,
    /// English UI text explaining what prevents this entry from running when enabled, e.g. a
    /// missing executable. `None` if no issue is known.
    pub inactive: Option<String>,
    /// English UI text explaining why this entry cannot be toggled here. `None` if it can.
    pub locked: Option<String>,
}
