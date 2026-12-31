//! Reads `/proc` on a live system. A configurable root lets tests exercise the same code against
//! a synthetic directory tree on any platform.
//!
//! Processes may exit during a read or have inaccessible files. Skip those processes or omit the
//! unavailable values.

use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use mon_model::{Inherited, ProcKey, ProcSample};

use crate::procfs::{
    ProcStatm, parse_cmdline, parse_meminfo, parse_net_dev, parse_proc_io, parse_proc_stat,
    parse_stat, parse_statm,
};
use crate::snapshot::{Constants, SystemRaw, process_sample};

/// Ticks to cache the private/shared split while RSS stays constant. Refresh periodically because
/// the split can change independently of RSS.
const STATM_REFRESH_TICKS: u64 = 10;
/// Ticks to wait before retrying `io` after a permission error.
const IO_RETRY_TICKS: u64 = 60;

pub struct Reader {
    root: PathBuf,
    /// The `sysfs` tree next to `/proc`, used for CPU frequencies.
    sys: PathBuf,
    constants: Constants,
    /// Reuse buffers to minimize allocations when sampling hundreds of processes.
    text: String,
    /// State from the previous tick reduces the cost of sampling idle processes.
    known: HashMap<ProcKey, Known>,
    seen: HashMap<ProcKey, Known>,
    /// Command lines collected with processes first seen this tick.
    commands: HashMap<u32, String>,
    /// Agent sessions of the same processes, if any.
    inherited: HashMap<u32, Inherited>,
    tick: u64,
    /// Test hook that runs between the first `stat` read and the remaining process files.
    #[cfg(test)]
    between: Option<Box<dyn FnMut(u32)>>,
}

/// Per-process data worth caching across ticks.
#[derive(Clone, Copy)]
struct Known {
    rss_pages: u64,
    statm: Option<ProcStatm>,
    statm_tick: u64,
    /// Next tick to read `io`. Retry less often when access to another user's process is denied.
    io_from_tick: u64,
}

#[cfg(target_os = "linux")]
impl Default for Reader {
    fn default() -> Self {
        Self::new()
    }
}

impl Reader {
    /// The live system's `/proc`.
    #[cfg(target_os = "linux")]
    pub fn new() -> Self {
        Self::at("/proc", system_constants())
    }

    pub fn at(root: impl Into<PathBuf>, constants: Constants) -> Self {
        let root = root.into();
        // Map `/proc` to `/sys`. Tests use the `sys` directory next to the fixture root.
        let sys = root
            .parent()
            .map_or_else(|| PathBuf::from("/sys"), |parent| parent.join("sys"));
        Self {
            sys,
            root,
            constants,
            text: String::with_capacity(4096),
            known: HashMap::new(),
            seen: HashMap::new(),
            commands: HashMap::new(),
            inherited: HashMap::new(),
            tick: 0,
            #[cfg(test)]
            between: None,
        }
    }

    pub fn constants(&self) -> Constants {
        self.constants
    }

    /// This reader's `sysfs` root, normally `/sys`.
    pub fn sys(&self) -> &Path {
        &self.sys
    }

    fn read(&mut self, path: &Path) -> std::io::Result<()> {
        self.text.clear();
        fs::File::open(path)
            .and_then(|mut file| file.read_to_string(&mut self.text))
            .map(|_| ())
    }

    fn read_in(&mut self, directory: &mut PathBuf, file: &str) -> std::io::Result<()> {
        directory.push(file);
        let result = self.read(directory);
        directory.pop();
        result
    }

    /// System-wide readings. Only `/proc/stat` is required for a sample.
    pub fn system(&mut self) -> Result<SystemRaw, String> {
        let root = self.root.clone();
        if self.read(&root.join("stat")).is_err() {
            return Err(format!("{} nicht lesbar", root.join("stat").display()));
        }
        let stat = parse_stat(&self.text).ok_or("/proc/stat unbekanntes Format")?;
        let memory = if self.read(&root.join("meminfo")).is_ok() {
            parse_meminfo(&self.text)
        } else {
            Default::default()
        };
        let net = if self.read(&root.join("net/dev")).is_ok() {
            parse_net_dev(&self.text)
        } else {
            Vec::new()
        };
        let overcommit = match self.read(&root.join("sys/vm/overcommit_memory")) {
            Ok(()) => self.text.trim().parse().ok(),
            Err(_) => None,
        };
        let disks = if self.read(&root.join("diskstats")).is_ok() {
            crate::procfs::parse_diskstats(&self.text)
                .into_iter()
                .filter(|disk| crate::procfs::is_whole_disk(&disk.name))
                .collect()
        } else {
            Vec::new()
        };
        Ok(SystemRaw {
            stat,
            memory,
            net,
            overcommit,
            disks,
        })
    }

    /// All readable processes. The root directory lists processes only, excluding individual
    /// threads.
    pub fn processes(&mut self, samples: &mut Vec<ProcSample>) -> Result<(), String> {
        samples.clear();
        self.commands.clear();
        self.inherited.clear();
        self.tick += 1;
        let entries = fs::read_dir(&self.root)
            .map_err(|error| format!("{}: {error}", self.root.display()))?;
        let mut directory = self.root.clone();
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(pid) = name.to_str().and_then(|name| name.parse::<u32>().ok()) else {
                continue;
            };
            directory.push(pid.to_string());
            if let Some(sample) = self.process(&mut directory) {
                samples.push(sample);
            }
            directory.pop();
        }
        // Retain cached state only for live processes.
        std::mem::swap(&mut self.known, &mut self.seen);
        self.seen.clear();
        Ok(())
    }

    /// Reads several files for one process. A PID can change hands between reads, so reread
    /// `stat` at the end and accept the intervening values only if the start time matches.
    fn process(&mut self, directory: &mut PathBuf) -> Option<ProcSample> {
        // A process may exit between listing the directory and opening the file. Skip it.
        self.read_in(directory, "stat").ok()?;
        let stat = parse_proc_stat(&self.text)?;
        let key = ProcKey {
            pid: stat.pid,
            start_time: stat.start_ticks,
        };
        #[cfg(test)]
        if let Some(between) = &mut self.between {
            between(key.pid);
        }
        let tick = self.tick;
        let known = self.known.get(&key).copied();
        // Only reads beyond `stat` can mix data from different processes.
        let mut more = false;
        let (statm, statm_tick) = match known {
            Some(known)
                if known.rss_pages == stat.rss_pages
                    && known.statm.is_some()
                    && tick - known.statm_tick < STATM_REFRESH_TICKS =>
            {
                (known.statm, known.statm_tick)
            }
            _ => {
                more = true;
                let statm = self
                    .read_in(directory, "statm")
                    .ok()
                    .and_then(|()| parse_statm(&self.text));
                (statm, tick)
            }
        };
        let (io, io_from_tick) = match known {
            Some(known) if known.io_from_tick > tick => (None, known.io_from_tick),
            _ => match self.read_in(directory, "io").inspect(|()| more = true) {
                Ok(()) => (parse_proc_io(&self.text), tick),
                // Retry permission errors less often because access rights rarely change.
                Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                    (None, tick + IO_RETRY_TICKS)
                }
                Err(_) => (None, tick),
            },
        };
        // For new processes, include the command line in the same identity check.
        let (command, inherited) = if known.is_none() {
            more = true;
            directory.push("cmdline");
            let bytes = fs::read(&*directory).ok();
            directory.pop();
            (
                bytes.and_then(|bytes| parse_cmdline(&bytes)),
                read_inherited(directory),
            )
        } else {
            (None, None)
        };
        if more {
            self.read_in(directory, "stat").ok()?;
            if parse_proc_stat(&self.text).map(|again| again.start_ticks) != Some(key.start_time) {
                return None;
            }
        }
        if let Some(command) = command {
            self.commands.insert(key.pid, command);
        }
        if let Some(inherited) = inherited {
            self.inherited.insert(key.pid, inherited);
        }
        self.seen.insert(
            key,
            Known {
                rss_pages: stat.rss_pages,
                statm,
                statm_tick,
                io_from_tick,
            },
        );
        Some(process_sample(
            &stat,
            statm.as_ref(),
            io.as_ref(),
            self.constants,
        ))
    }

    /// Full command line collected with a process first seen on the last tick. Kernel threads
    /// have none.
    pub fn command_line(&self, pid: u32) -> Option<String> {
        self.commands.get(&pid).cloned()
    }

    /// Agent session a process first seen on the last tick was started from. Unknown for other
    /// users' processes.
    pub fn inherited(&self, pid: u32) -> Inherited {
        self.inherited.get(&pid).cloned().unwrap_or_default()
    }

    /// Working directory, readable for the user's own processes.
    pub fn working_directory(&self, pid: u32) -> Option<String> {
        let link = fs::read_link(self.root.join(format!("{pid}/cwd"))).ok()?;
        link.into_os_string().into_string().ok()
    }

    /// Boot ID. It changes on every reboot and remains stable across clock adjustments that can
    /// shift the reported boot time.
    pub fn boot_id(&self) -> Option<String> {
        let text = fs::read_to_string(self.root.join("sys/kernel/random/boot_id")).ok()?;
        let id = text.trim();
        (!id.is_empty()).then(|| id.to_string())
    }

    /// CPU model from `cpuinfo`, if the kernel reports one.
    pub fn cpu_model(&self) -> Option<String> {
        cpu_model(&fs::read_to_string(self.root.join("cpuinfo")).ok()?)
    }

    /// Mean current frequency in MHz across the first `cpus` CPUs, from `cpufreq`. Unknown on
    /// systems without frequency scaling, including some VMs.
    pub fn cpu_mhz(&mut self, cpus: usize) -> Option<f32> {
        let mut total = 0.0f64;
        let mut counted = 0u32;
        let mut path = self.sys.join("devices/system/cpu");
        for cpu in 0..cpus {
            path.push(format!("cpu{cpu}/cpufreq/scaling_cur_freq"));
            let read = self.read(&path);
            path.pop();
            path.pop();
            path.pop();
            if read.is_ok()
                && let Ok(khz) = self.text.trim().parse::<f64>()
            {
                total += khz / 1000.0;
                counted += 1;
            }
        }
        (counted > 0).then(|| (total / f64::from(counted)) as f32)
    }
}

/// Finds the agent session in `environ`. The file also holds credentials, so the copy is wiped and
/// only the session ID is kept.
fn read_inherited(directory: &mut PathBuf) -> Option<Inherited> {
    directory.push("environ");
    let bytes = fs::read(&*directory).ok();
    directory.pop();
    let mut bytes = bytes?;
    let found = Inherited::from_environment(&bytes);
    bytes.fill(0);
    // Keep the compiler from dropping the wipe before the buffer is freed.
    std::hint::black_box(&bytes);
    // Only Windows hides the environment of MSYS programs. Here a short one is complete.
    Some(Inherited {
        partial: false,
        ..found
    })
}

/// CPU model from the x86 `model name` field, with repeated spaces collapsed. ARM kernels often
/// report only the board (`Model`) or SoC (`Hardware`). In that case the CPU model remains
/// unknown.
pub fn cpu_model(cpuinfo: &str) -> Option<String> {
    cpuinfo
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            (name.trim() == "model name")
                .then(|| value.split_whitespace().collect::<Vec<_>>().join(" "))
        })
        .filter(|model| !model.is_empty())
}

/// Constants from the running system.
#[cfg(target_os = "linux")]
pub fn system_constants() -> Constants {
    // SAFETY: sysconf only reads configuration.
    let (ticks, page) = unsafe {
        (
            libc::sysconf(libc::_SC_CLK_TCK),
            libc::sysconf(libc::_SC_PAGESIZE),
        )
    };
    let fallback = Constants::default();
    Constants {
        clock_ticks: u64::try_from(ticks)
            .ok()
            .filter(|ticks| *ticks > 0)
            .unwrap_or(fallback.clock_ticks),
        page_size: u64::try_from(page)
            .ok()
            .filter(|page| *page > 0)
            .unwrap_or(fallback.page_size),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STAT: &str = include_str!("../fixtures/stat.txt");
    const MEMINFO: &str = include_str!("../fixtures/meminfo.txt");
    const NET_DEV: &str = include_str!("../fixtures/net_dev.txt");
    const PID1: &str = include_str!("../fixtures/pid1.txt");

    /// Synthetic `/proc` tree in a dedicated temporary directory.
    fn fake_proc(tag: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("mon-linux-proc-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let write = |path: &str, text: &str| {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        write("stat", STAT);
        write("meminfo", MEMINFO);
        write("net/dev", NET_DEV);
        write(
            "sys/kernel/random/boot_id",
            "6f1c3d1e-0000-4000-8000-000000000001\n",
        );
        write("1/stat", PID1.lines().next().unwrap());
        write("1/statm", "5602 3162 2130 286 0 607 0\n");
        write("1/cmdline", "/sbin/init\0splash\0");
        write(
            "1/environ",
            "HOME=/\0CLAUDE_CODE_MESSAGING_TOKEN=secret\0CLAUDE_CODE_SESSION_ID=session-0001\0",
        );
        // Only the process directory remains.
        fs::create_dir_all(root.join("4711")).unwrap();
        // This entry is unrelated to any process.
        write("self-test/stat", PID1.lines().next().unwrap());
        write("sys/vm/overcommit_memory", "0\n");
        root
    }

    #[test]
    fn reads_processes_and_skips_vanished_ones() {
        let root = fake_proc("processes");
        let mut reader = Reader::at(&root, Constants::default());
        let mut samples = Vec::new();
        reader.processes(&mut samples).unwrap();
        assert_eq!(samples.len(), 1, "nur PID 1; 4711 ist schon weg");
        let init = &samples[0];
        assert_eq!(init.key.pid, 1);
        assert_eq!(init.private_bytes, (3162 - 2130) * 4096);
        assert_eq!(init.read_bytes, 0, "io nicht lesbar");
        assert_eq!(reader.command_line(1).as_deref(), Some("/sbin/init splash"));
        assert_eq!(reader.command_line(4711), None);
        let inherited = reader.inherited(1);
        assert_eq!(inherited.sessions.len(), 1);
        assert_eq!(inherited.sessions[0].id, "session-0001");
        assert!(!inherited.partial);
        assert_eq!(reader.inherited(4711), Inherited::default());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_quiet_process_is_not_read_in_full_every_tick() {
        let root = fake_proc("known");
        let mut reader = Reader::at(&root, Constants::default());
        let mut samples = Vec::new();
        reader.processes(&mut samples).unwrap();
        let first = samples[0].private_bytes;
        // Unchanged RSS in `stat` lets us reuse the cached split and skip `statm` for a few
        // ticks.
        fs::write(root.join("1/statm"), "5602 3162 100 286 0 607 0\n").unwrap();
        reader.processes(&mut samples).unwrap();
        assert_eq!(samples[0].private_bytes, first);
        // After a few ticks, refresh the split.
        for _ in 0..STATM_REFRESH_TICKS {
            reader.processes(&mut samples).unwrap();
        }
        assert_eq!(samples[0].private_bytes, (3162 - 100) * 4096);
        // Discard the cached state when the process exits.
        fs::write(root.join("1/statm"), "5602 3162 3000 286 0 607 0\n").unwrap();
        fs::rename(root.join("1"), root.join("gone")).unwrap();
        reader.processes(&mut samples).unwrap();
        assert!(samples.is_empty());
        fs::rename(root.join("gone"), root.join("1")).unwrap();
        reader.processes(&mut samples).unwrap();
        assert_eq!(samples[0].private_bytes, (3162 - 3000) * 4096);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn io_that_was_missing_is_read_again() {
        let root = fake_proc("io");
        let mut reader = Reader::at(&root, Constants::default());
        let mut samples = Vec::new();
        reader.processes(&mut samples).unwrap();
        assert_eq!(samples[0].read_bytes, 0);
        // A transient error still allows another `io` read.
        fs::write(root.join("1/io"), "read_bytes: 4096\nwrite_bytes: 0\n").unwrap();
        reader.processes(&mut samples).unwrap();
        assert_eq!(samples[0].read_bytes, 4096);
        // Read `io` every tick even if CPU time is unchanged. A short write often takes less than
        // one CPU tick.
        fs::write(root.join("1/io"), "read_bytes: 8192\nwrite_bytes: 4096\n").unwrap();
        reader.processes(&mut samples).unwrap();
        assert_eq!(
            (samples[0].read_bytes, samples[0].write_bytes),
            (8192, 4096)
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_pid_taken_over_while_reading_gives_no_mixed_sample() {
        let root = fake_proc("race");
        let mut reader = Reader::at(&root, Constants::default());
        // PID 1 exits between reading `stat` and the remaining files. A new process takes its
        // PID.
        let swap_root = root.clone();
        let mut swapped = false;
        reader.between = Some(Box::new(move |pid| {
            if pid == 1 && !swapped {
                swapped = true;
                let line = PID1.lines().next().unwrap().replace(" 2142 ", " 9999 ");
                fs::write(swap_root.join("1/stat"), line).unwrap();
                fs::write(swap_root.join("1/statm"), "100 90 10 1 0 5 0\n").unwrap();
                fs::write(
                    swap_root.join("1/io"),
                    "read_bytes: 99000000\nwrite_bytes: 0\n",
                )
                .unwrap();
                fs::write(swap_root.join("1/cmdline"), "/usr/bin/other\0").unwrap();
            }
        }));
        let mut samples = Vec::new();
        reader.processes(&mut samples).unwrap();
        assert!(samples.is_empty(), "weder alter noch Mischstand");
        assert_eq!(reader.command_line(1), None);
        // The next tick reports the new process with its own values.
        reader.processes(&mut samples).unwrap();
        assert_eq!(samples[0].key.start_time, 9999);
        assert_eq!(samples[0].read_bytes, 99_000_000);
        assert_eq!(reader.command_line(1).as_deref(), Some("/usr/bin/other"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn system_needs_stat_and_tolerates_the_rest_missing() {
        let root = fake_proc("system");
        let mut reader = Reader::at(&root, Constants::default());
        let system = reader.system().unwrap();
        assert!(!system.stat.cores.is_empty());
        assert!(system.memory.total.is_some());
        assert!(!system.net.is_empty());
        assert!(reader.boot_id().is_some());
        fs::remove_file(root.join("meminfo")).unwrap();
        fs::remove_dir_all(root.join("net")).unwrap();
        let reduced = reader.system().unwrap();
        assert_eq!(reduced.memory.total, None);
        assert!(reduced.net.is_empty());
        fs::remove_file(root.join("stat")).unwrap();
        assert!(reader.system().is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_live_system_lists_this_process() {
        let mut reader = Reader::new();
        let mut samples = Vec::new();
        reader.processes(&mut samples).unwrap();
        let own = std::process::id();
        let me = samples.iter().find(|sample| sample.key.pid == own).unwrap();
        assert!(me.working_set > 0);
        assert!(me.threads >= 1);
        assert!(reader.system().unwrap().memory.total.is_some());
        assert!(reader.boot_id().is_some());
        let constants = reader.constants();
        assert!(constants.clock_ticks > 0 && constants.page_size >= 4096);
    }

    #[test]
    fn the_cpu_model_comes_from_cpuinfo_on_x86_and_arm() {
        use super::cpu_model;
        let x86 = "processor\t: 0\nvendor_id\t: AuthenticAMD\nmodel name\t: AMD Ryzen 9 5950X 16-Core Processor\nprocessor\t: 1\nmodel name\t: AMD Ryzen 9 5950X 16-Core Processor\n";
        assert_eq!(
            cpu_model(x86).as_deref(),
            Some("AMD Ryzen 9 5950X 16-Core Processor")
        );
        // Neither the board nor the SoC identifies the CPU model.
        let arm = "processor\t: 0\nBogoMIPS\t: 108.00\n\nHardware\t: BCM2835\nModel\t\t: Raspberry Pi 4 Model B Rev 1.4\n";
        assert_eq!(cpu_model(arm), None);
        assert_eq!(cpu_model("processor\t: 0\nmodel name\t:   \n"), None);
        assert_eq!(cpu_model(""), None);
    }

    #[test]
    fn the_clock_is_the_mean_of_cpufreq_and_unknown_without_it() {
        let base = std::env::temp_dir().join(format!("mon-cpufreq-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let proc_root = base.join("proc");
        fs::create_dir_all(&proc_root).unwrap();
        let constants = Constants {
            clock_ticks: 100,
            page_size: 4096,
        };
        let mut reader = Reader::at(&proc_root, constants);
        assert_eq!(reader.cpu_mhz(2), None, "ohne cpufreq unbekannt");
        for (cpu, khz) in [(0, "3600000\n"), (1, "2400000\n")] {
            let dir = base.join(format!("sys/devices/system/cpu/cpu{cpu}/cpufreq"));
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("scaling_cur_freq"), khz).unwrap();
        }
        assert_eq!(reader.cpu_mhz(2), Some(3000.0));
        assert_eq!(
            reader.cpu_mhz(4),
            Some(3000.0),
            "fehlende CPUs zählen nicht"
        );
        fs::remove_dir_all(base).unwrap();
    }
}
