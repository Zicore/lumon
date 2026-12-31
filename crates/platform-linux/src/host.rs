//! Linux host services for the desktop app. The API uses the same names as on Windows for process
//! details, per-process TCP statistics, actions, local time, startup entries and the
//! single-instance lock. It reports unsupported features explicitly.

pub use crate::autostart;
pub use crate::cpu_detail;

/// Relaunch flag that tells the app to wait for the previous instance to release its lock.
pub const RELAUNCHED_ARG: &str = "--relaunched";

/// Local time as displayed in the UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    let seconds = libc::time_t::try_from(unix_ms / 1000).ok()?;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // `localtime_r` reads the time zone like `localtime` but writes only to `tm`.
    let result = unsafe { libc::localtime_r(&seconds, &mut tm) };
    if result.is_null() {
        return None;
    }
    Some(LocalTime {
        year: u16::try_from(tm.tm_year + 1900).ok()?,
        month: u16::try_from(tm.tm_mon + 1).ok()?,
        day: u16::try_from(tm.tm_mday).ok()?,
        hour: u16::try_from(tm.tm_hour).ok()?,
        minute: u16::try_from(tm.tm_min).ok()?,
        second: u16::try_from(tm.tm_sec).ok()?,
    })
}

/// Whether the app is running as root.
pub fn is_elevated() -> bool {
    unsafe { libc::geteuid() == 0 }
}

pub mod procinfo {
    use std::collections::HashMap;

    use mon_model::ProcKey;
    pub use mon_model::TcpUse;

    use crate::procfs::{parse_cmdline, parse_proc_stat};

    /// Start time in ticks since boot, as in [`ProcKey::start_time`].
    pub fn start_time(pid: u32) -> Option<u64> {
        let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        Some(parse_proc_stat(&text)?.start_ticks)
    }

    /// Whether the PID still refers to the same live process.
    pub fn is_same_process(key: ProcKey) -> bool {
        start_time(key.pid) == Some(key.start_time)
    }

    /// Executable path. Usually inaccessible for processes owned by other users.
    pub fn image_path(pid: u32) -> Option<String> {
        let path = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
        Some(path.to_string_lossy().into_owned())
    }

    pub fn working_directory(pid: u32) -> Option<String> {
        let path = std::fs::read_link(format!("/proc/{pid}/cwd")).ok()?;
        Some(path.to_string_lossy().into_owned())
    }

    pub fn command_line(pid: u32) -> Option<String> {
        parse_cmdline(&std::fs::read(format!("/proc/{pid}/cmdline")).ok()?)
    }

    /// Local port, state and socket inode from one entry in `/proc/net/tcp` or `tcp6`.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct TcpRow {
        pub port: u16,
        pub state: u8,
        pub inode: u64,
    }

    const LISTEN: u8 = 0x0A;
    const ESTABLISHED: u8 = 0x01;

    pub fn parse_tcp(text: &str) -> Vec<TcpRow> {
        text.lines()
            .skip(1)
            .filter_map(|line| {
                let fields: Vec<&str> = line.split_whitespace().collect();
                let port = fields.get(1)?.rsplit_once(':')?.1;
                Some(TcpRow {
                    port: u16::from_str_radix(port, 16).ok()?,
                    state: u8::from_str_radix(fields.get(3)?, 16).ok()?,
                    inode: fields.get(9)?.parse().ok()?,
                })
            })
            .collect()
    }

    /// Socket inodes by process from `/proc/<pid>/fd`. Omit processes whose files are
    /// inaccessible.
    fn sockets_by_pid() -> HashMap<u64, u32> {
        let mut owners = HashMap::new();
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return owners;
        };
        for entry in entries.flatten() {
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<u32>().ok())
            else {
                continue;
            };
            let Ok(fds) = std::fs::read_dir(entry.path().join("fd")) else {
                continue;
            };
            for fd in fds.flatten() {
                if let Ok(target) = std::fs::read_link(fd.path())
                    && let Some(inode) = target
                        .to_str()
                        .and_then(|text| text.strip_prefix("socket:["))
                        .and_then(|text| text.strip_suffix(']'))
                        .and_then(|text| text.parse::<u64>().ok())
                {
                    owners.insert(inode, pid);
                }
            }
        }
        owners
    }

    /// Listening ports and established connections by process.
    pub fn tcp_table() -> HashMap<u32, TcpUse> {
        let rows: Vec<TcpRow> = ["/proc/net/tcp", "/proc/net/tcp6"]
            .iter()
            .filter_map(|path| std::fs::read_to_string(path).ok())
            .flat_map(|text| parse_tcp(&text))
            .filter(|row| row.inode != 0 && (row.state == LISTEN || row.state == ESTABLISHED))
            .collect();
        if rows.is_empty() {
            return HashMap::new();
        }
        tcp_by_pid(&rows, &sockets_by_pid())
    }

    pub fn tcp_by_pid(rows: &[TcpRow], owners: &HashMap<u64, u32>) -> HashMap<u32, TcpUse> {
        let mut ports: HashMap<u32, TcpUse> = HashMap::new();
        for row in rows {
            let Some(pid) = owners.get(&row.inode) else {
                continue;
            };
            let entry = ports.entry(*pid).or_default();
            if row.state == LISTEN {
                if !entry.listening.contains(&row.port) {
                    entry.listening.push(row.port);
                }
            } else {
                entry.established += 1;
            }
        }
        for entry in ports.values_mut() {
            entry.listening.sort_unstable();
        }
        ports
    }
}

pub mod actions {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    use mon_model::ProcKey;

    use super::procinfo::is_same_process;

    /// Processes essential to the system.
    const PROTECTED: &[&str] = &[
        "systemd",
        "init",
        "kthreadd",
        "dbus-daemon",
        "Xorg",
        "Xwayland",
    ];

    pub fn is_protected(name: &str, pid: u32) -> bool {
        pid <= 2 || pid == std::process::id() || PROTECTED.contains(&name)
    }

    /// Acquire a stable reference before checking the process identity. If the process then
    /// exits, a signal cannot reach a new process that reuses its PID.
    fn reference(key: ProcKey) -> Result<OwnedFd, String> {
        let pid = libc::pid_t::try_from(key.pid).map_err(|error| error.to_string())?;
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
        if fd < 0 {
            let error = std::io::Error::last_os_error();
            return Err(match error.raw_os_error() {
                Some(libc::ESRCH) => "Process no longer running".to_string(),
                Some(libc::ENOSYS) => {
                    "This Linux kernel cannot address processes safely (pidfd)".to_string()
                }
                _ => format!("Access denied: {error}"),
            });
        }
        let fd = unsafe { OwnedFd::from_raw_fd(fd as libc::c_int) };
        if !is_same_process(key) {
            return Err("Process no longer running".to_string());
        }
        Ok(fd)
    }

    fn signal(key: ProcKey, signal: libc::c_int) -> Result<(), String> {
        let process = reference(key)?;
        let sent = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                process.as_raw_fd(),
                signal,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            )
        };
        if sent == 0 {
            Ok(())
        } else {
            let error = std::io::Error::last_os_error();
            Err(match error.raw_os_error() {
                Some(libc::ESRCH) => "Process no longer running".to_string(),
                _ => format!("Access denied: {error}"),
            })
        }
    }

    /// Unavailable on Linux. Setting priority requires a PID and cannot use a stable process
    /// reference. Restoring the original priority would require root.
    pub fn throttle(_: ProcKey) -> Result<(), String> {
        Err("Not available on Linux".to_string())
    }

    pub fn unthrottle(_: ProcKey) -> Result<(), String> {
        Err("Not available on Linux".to_string())
    }

    pub fn suspend(key: ProcKey) -> Result<(), String> {
        signal(key, libc::SIGSTOP)
    }

    pub fn resume(key: ProcKey) -> Result<(), String> {
        signal(key, libc::SIGCONT)
    }

    pub fn terminate(key: ProcKey) -> Result<(), String> {
        signal(key, libc::SIGTERM)
    }
}

pub mod system {
    /// Seconds since boot.
    pub fn uptime_seconds() -> u64 {
        std::fs::read_to_string("/proc/uptime")
            .ok()
            .and_then(|text| text.split_whitespace().next()?.parse::<f64>().ok())
            .map_or(0, |seconds| seconds as u64)
    }

    /// Time of the boot in milliseconds since the Unix epoch. Process start times count from there.
    pub fn boot_ms() -> Option<u64> {
        let text = std::fs::read_to_string("/proc/uptime").ok()?;
        let uptime: f64 = text.split_whitespace().next()?.parse().ok()?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?;
        (now.as_millis() as u64).checked_sub((uptime * 1000.0) as u64)
    }

    pub fn cpu_name() -> Option<String> {
        crate::reader::cpu_model(&std::fs::read_to_string("/proc/cpuinfo").ok()?)
    }

    /// Host name for display.
    pub fn host_name() -> Option<String> {
        let name = std::fs::read_to_string("/proc/sys/kernel/hostname").ok()?;
        let name = name.trim();
        (!name.is_empty()).then(|| name.to_string())
    }

    /// Mount points of physical disks for storage analysis, excluding Snap images. For multiple
    /// mounts of the same tree, keep the shortest path. Keep distinct trees on the same device,
    /// such as Btrfs subvolumes, separate.
    pub fn volumes() -> Vec<String> {
        volumes_in(&std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default())
    }

    const DATA_FILESYSTEMS: &[&str] = &[
        "ext2", "ext3", "ext4", "xfs", "btrfs", "f2fs", "vfat", "exfat", "ntfs", "ntfs3",
        "fuseblk", "zfs", "jfs", "bcachefs",
    ];

    /// Parses `/proc/self/mountinfo`. The device (`major:minor`) and filesystem root identify the
    /// mounted tree. The mount point specifies its location.
    pub fn volumes_in(mountinfo: &str) -> Vec<String> {
        let mut seen: Vec<((String, String), String)> = Vec::new();
        for line in mountinfo.lines() {
            let Some((mount, filesystem)) = line.split_once(" - ") else {
                continue;
            };
            let fields: Vec<&str> = mount.split_whitespace().collect();
            let (Some(device), Some(root), Some(point)) =
                (fields.get(2), fields.get(3), fields.get(4))
            else {
                continue;
            };
            let Some(kind) = filesystem.split_whitespace().next() else {
                continue;
            };
            let point = unescape(point);
            if !DATA_FILESYSTEMS.contains(&kind) || point.starts_with("/snap/") {
                continue;
            }
            let tree = (device.to_string(), unescape(root));
            match seen.iter_mut().find(|(known, _)| *known == tree) {
                Some((_, known)) if point.len() < known.len() => *known = point,
                Some(_) => {}
                None => seen.push((tree, point)),
            }
        }
        let mut points: Vec<String> = seen.into_iter().map(|(_, point)| point).collect();
        points.sort();
        points.dedup();
        points
    }

    /// `/proc/mounts` uses octal escapes for spaces (`\040`) and other special characters.
    fn unescape(text: &str) -> String {
        let bytes = text.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut index = 0;
        while index < bytes.len() {
            if bytes[index] == b'\\'
                && let Some(code) = text
                    .get(index + 1..index + 4)
                    .and_then(|digits| u8::from_str_radix(digits, 8).ok())
            {
                out.push(code);
                index += 4;
            } else {
                out.push(bytes[index]);
                index += 1;
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    /// Total size and space available to users, in bytes.
    pub fn volume_space(path: &std::path::Path) -> Option<(u64, u64)> {
        use std::os::unix::ffi::OsStrExt;
        let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
        let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(path.as_ptr(), &mut stat) } != 0 {
            return None;
        }
        let unit = stat.f_frsize as u64;
        Some((stat.f_blocks as u64 * unit, stat.f_bavail as u64 * unit))
    }

    /// GPU name, if a card provides metrics.
    pub fn gpu_name() -> Option<String> {
        crate::gpu::Gpu::detect(std::path::Path::new("/sys"))?
            .name()
            .map(str::to_string)
    }

    /// Whether `hwmon` reports temperatures or fan speeds.
    pub fn has_sensors() -> bool {
        crate::sensors::Sensors::at("/sys/class/hwmon").any()
    }

    /// System name from `os-release`, such as “Ubuntu 24.04 LTS”.
    pub fn os_name() -> String {
        let text = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
        text.lines()
            .find_map(|line| line.strip_prefix("PRETTY_NAME="))
            .map(|value| value.trim_matches('"').to_string())
            .unwrap_or_else(|| "Linux".to_string())
    }
}

/// Linux executables do not embed application icons.
pub mod app_icon {
    pub const SIZE: usize = 32;

    #[derive(Clone)]
    pub struct Image {
        /// Straight (unpremultiplied) RGBA, top row first.
        pub rgba: Vec<u8>,
    }

    pub fn load(_: &str) -> Option<Image> {
        None
    }
}

/// Linux executables do not store vendor and description metadata.
pub mod file_info {
    #[derive(Clone, Debug, Default, PartialEq, Eq)]
    pub struct Info {
        pub company: Option<String>,
        pub description: Option<String>,
    }

    pub fn load(_: &str) -> Option<Info> {
        None
    }
}

pub mod instance {
    use std::path::{Path, PathBuf};

    pub const WINDOW_TITLE: &str = "Lumon";
    const DESKTOP_FILE: &str = "lumon.desktop";
    /// Startup entry from before the app was renamed Lumon.
    const LEGACY_DESKTOP_FILE: &str = "process-monitor.desktop";

    fn config_dir() -> Option<PathBuf> {
        std::env::var_os("XDG_CONFIG_HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
    }

    fn autostart_dir() -> Option<PathBuf> {
        Some(config_dir()?.join("autostart"))
    }

    pub fn autostart_enabled() -> bool {
        autostart_dir().is_some_and(|dir| enabled_in(&dir))
    }

    /// XDG Autostart entry that lets the desktop environment launch the app at login.
    pub fn enable_autostart(executable: &Path) -> Result<(), String> {
        enable_in(&autostart_dir().ok_or("no home directory")?, executable)
    }

    pub fn disable_autostart() -> Result<(), String> {
        autostart_dir().map_or(Ok(()), |dir| disable_in(&dir))
    }

    /// An entry under the old name remains valid until replaced or removed.
    pub(crate) fn enabled_in(dir: &Path) -> bool {
        [DESKTOP_FILE, LEGACY_DESKTOP_FILE]
            .iter()
            .any(|name| dir.join(name).exists())
    }

    pub(crate) fn enable_in(dir: &Path, executable: &Path) -> Result<(), String> {
        std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
        std::fs::write(dir.join(DESKTOP_FILE), desktop_entry(executable))
            .map_err(|error| error.to_string())?;
        // Prevent the app from starting twice at login.
        remove(&dir.join(LEGACY_DESKTOP_FILE))
    }

    pub(crate) fn disable_in(dir: &Path) -> Result<(), String> {
        remove(&dir.join(DESKTOP_FILE))?;
        remove(&dir.join(LEGACY_DESKTOP_FILE))
    }

    fn remove(path: &Path) -> Result<(), String> {
        match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.to_string()),
        }
    }

    pub fn desktop_entry(executable: &Path) -> String {
        // Quote paths containing spaces as required by the specification.
        format!(
            "[Desktop Entry]\nType=Application\nName={WINDOW_TITLE}\nExec=\"{}\"\nTerminal=false\n\
             Categories=System;Monitor;\n",
            executable.display()
        )
    }

    /// One instance per user. The lock on a file in the data directory expires when the process
    /// exits.
    pub struct AppLock {
        _file: std::fs::File,
    }

    impl AppLock {
        pub fn try_acquire(dir: &Path) -> Option<Self> {
            use std::os::fd::AsRawFd;
            std::fs::create_dir_all(dir).ok()?;
            let file = std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(dir.join("app.lock"))
                .ok()?;
            let locked = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            (locked == 0).then_some(Self { _file: file })
        }

        /// Allow time for the previous instance to exit when switching builds.
        pub fn acquire_waiting(dir: &Path, timeout: std::time::Duration) -> Option<Self> {
            let begin = std::time::Instant::now();
            loop {
                if let Some(lock) = Self::try_acquire(dir) {
                    return Some(lock);
                }
                if begin.elapsed() >= timeout {
                    return None;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
    }

    static CLOSE_REQUESTED: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);

    extern "C" fn on_terminate(_: libc::c_int) {
        CLOSE_REQUESTED.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// SIGTERM requests the same graceful exit as the close button. A new build can then close
    /// the running app without truncating its recording.
    pub fn watch_close_requests() {
        let handler = on_terminate as extern "C" fn(libc::c_int);
        unsafe { libc::signal(libc::SIGTERM, handler as libc::sighandler_t) };
    }

    /// Whether the app has received a shutdown request since startup.
    pub fn close_requested() -> bool {
        CLOSE_REQUESTED.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The Linux app has no separate background process.
    pub fn background_running() -> bool {
        false
    }

    pub fn request_background_stop() {}

    /// The app records its own data, so no other writer needs to flush.
    pub fn request_flush() {}
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use mon_model::ProcKey;

    use super::*;

    #[test]
    fn tcp_rows_are_grouped_per_owning_process() {
        let text = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
   0: 00000000:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 5551 1 0\n\
   1: 0100007F:B6E2 0100007F:1F90 01 00000000:00000000 00:00000000 00000000  1000        0 5552 1 0\n\
   2: 0100007F:B6E3 0100007F:1F90 06 00000000:00000000 00:00000000 00000000  1000        0 0 1 0\n";
        let rows = procinfo::parse_tcp(text);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].port, 8080);
        let owners = std::collections::HashMap::from([(5551, 10), (5552, 10)]);
        let wanted: Vec<_> = rows.into_iter().filter(|row| row.inode != 0).collect();
        let table = procinfo::tcp_by_pid(&wanted, &owners);
        assert_eq!(table[&10].listening, vec![8080]);
        assert_eq!(table[&10].established, 1);
    }

    /// A call of an agent and the program it starts are matched by their times.
    #[test]
    fn the_start_of_a_program_is_known_to_the_moment() {
        let now = || {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as u64
        };
        let before = now();
        let mut child = std::process::Command::new("sleep")
            .arg("5")
            .spawn()
            .unwrap();
        let after = now();
        let stat = std::fs::read_to_string(format!("/proc/{}/stat", child.id())).unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        let ticks = crate::procfs::parse_proc_stat(&stat).unwrap().start_ticks;
        let started = system::boot_ms().unwrap() + ticks * 10;
        assert!(
            (before.saturating_sub(100)..=after + 100).contains(&started),
            "{before} <= {started} <= {after}"
        );
    }

    #[test]
    fn this_process_is_itself_and_readable() {
        let pid = std::process::id();
        let key = ProcKey {
            pid,
            start_time: procinfo::start_time(pid).unwrap(),
        };
        assert!(procinfo::is_same_process(key));
        assert!(!procinfo::is_same_process(ProcKey {
            pid,
            start_time: key.start_time + 1
        }));
        assert!(procinfo::image_path(pid).is_some());
        assert!(procinfo::command_line(pid).is_some());
        assert!(actions::is_protected("anything", pid));
        assert!(local_time(1_700_000_000_000).is_some_and(|time| time.year == 2023));
    }

    /// Reject exited processes and reused PIDs with a different start time so signals reach only
    /// the intended process.
    #[test]
    fn signals_reach_only_the_same_process() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let pid = child.id();
        let key = ProcKey {
            pid,
            start_time: procinfo::start_time(pid).unwrap(),
        };
        let other = ProcKey {
            pid,
            start_time: key.start_time + 1,
        };
        assert!(actions::terminate(other).is_err());
        assert!(
            child.try_wait().unwrap().is_none(),
            "falscher Schlüssel traf den Prozess"
        );
        actions::suspend(key).unwrap();
        actions::resume(key).unwrap();
        actions::terminate(key).unwrap();
        child.wait().unwrap();
        assert!(actions::terminate(key).is_err());
        assert!(actions::throttle(key).is_err());
    }

    #[test]
    fn data_volumes_are_listed_once_per_tree() {
        let mountinfo = "22 1 0:21 / /sys rw - sysfs sysfs rw\n\
30 1 259:2 / / rw,relatime - ext4 /dev/nvme0n1p2 rw\n\
31 30 259:1 / /boot/efi rw - vfat /dev/nvme0n1p1 rw\n\
32 30 8:1 / /mnt/my\\040data rw - ext4 /dev/sda1 rw\n\
33 30 8:2 /@home /home rw - btrfs /dev/sda2 rw,subvol=/@home\n\
34 30 8:2 /@ /srv rw - btrfs /dev/sda2 rw,subvol=/@\n\
35 30 8:2 /@home /home/again rw - btrfs /dev/sda2 rw,subvol=/@home\n\
36 30 7:3 / /snap/core/1 ro - squashfs /dev/loop3 ro\n\
37 30 0:25 / /run rw - tmpfs tmpfs rw\n";
        // Keep two subvolumes on the same device separate and count each tree once.
        assert_eq!(
            system::volumes_in(mountinfo),
            vec!["/", "/boot/efi", "/home", "/mnt/my data", "/srv"]
        );
    }

    #[test]
    fn autostart_entry_quotes_the_program() {
        let entry = instance::desktop_entry(Path::new("/opt/my apps/lumon"));
        assert!(entry.contains("Exec=\"/opt/my apps/lumon\""));
        assert!(entry.starts_with("[Desktop Entry]\n"));
    }

    #[test]
    fn an_autostart_entry_from_the_old_name_is_kept_until_replaced() {
        let dir = std::env::temp_dir().join(format!("mon-autostart-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (new, old) = (
            dir.join("lumon.desktop"),
            dir.join("process-monitor.desktop"),
        );
        assert!(!instance::enabled_in(&dir));
        std::fs::write(&old, "old").unwrap();
        assert!(instance::enabled_in(&dir));
        instance::enable_in(&dir, Path::new("/opt/lumon/lumon")).unwrap();
        assert!(new.exists());
        assert!(!old.exists(), "nur ein Start beim Anmelden");
        std::fs::write(&old, "old").unwrap();
        instance::disable_in(&dir).unwrap();
        assert!(!instance::enabled_in(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_second_lock_in_the_same_folder_is_refused() {
        let dir = std::env::temp_dir().join(format!("mon-lock-{}", std::process::id()));
        let first = instance::AppLock::try_acquire(&dir).expect("erste Sperre");
        assert!(instance::AppLock::try_acquire(&dir).is_none());
        drop(first);
        assert!(instance::AppLock::try_acquire(&dir).is_some());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn waiting_gets_the_lock_once_the_holder_leaves() {
        use std::time::Duration;
        let dir = std::env::temp_dir().join(format!("mon-lock-wait-{}", std::process::id()));
        let first = instance::AppLock::try_acquire(&dir).expect("erste Sperre");
        assert!(instance::AppLock::acquire_waiting(&dir, Duration::from_millis(200)).is_none());
        let waiter = {
            let dir = dir.clone();
            std::thread::spawn(move || {
                instance::AppLock::acquire_waiting(&dir, Duration::from_secs(20)).is_some()
            })
        };
        std::thread::sleep(Duration::from_millis(300));
        drop(first);
        assert!(waiter.join().unwrap(), "die neue App darf nicht aufgeben");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// SIGTERM requests a graceful shutdown.
    #[test]
    fn terminate_becomes_a_close_request() {
        instance::watch_close_requests();
        assert!(!instance::close_requested());
        unsafe { libc::raise(libc::SIGTERM) };
        assert!(instance::close_requested());
    }
}
