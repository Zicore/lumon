//! Parsers for `/proc`. Tests use synthetic data from `fixtures/` on every platform.
//!
//! Missing fields stay `None`, distinct from zero. For details on the formats, see the
//! [kernel documentation](https://docs.kernel.org/filesystems/proc.html).

/// CPU time since boot in ticks (`CLK_TCK`, typically 100 per second).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CpuTimes {
    pub user: u64,
    pub nice: u64,
    pub system: u64,
    pub idle: u64,
    pub iowait: u64,
    pub irq: u64,
    pub softirq: u64,
    pub steal: u64,
}

impl CpuTimes {
    /// Idle time includes I/O wait because the CPU was available.
    pub fn idle_all(&self) -> u64 {
        self.idle + self.iowait
    }

    /// `user` and `nice` already include `guest` and `guest_nice`.
    pub fn total(&self) -> u64 {
        self.user
            + self.nice
            + self.system
            + self.idle
            + self.iowait
            + self.irq
            + self.softirq
            + self.steal
    }

    /// CPU utilization between samples as a percentage. Returns zero if no time elapsed.
    pub fn busy_percent_since(&self, earlier: &Self) -> f32 {
        let total = self.total().saturating_sub(earlier.total());
        if total == 0 {
            return 0.0;
        }
        let idle = self.idle_all().saturating_sub(earlier.idle_all());
        (total.saturating_sub(idle)) as f32 / total as f32 * 100.0
    }
}

fn cpu_times(fields: &[&str]) -> Option<CpuTimes> {
    let value = |index: usize| fields.get(index).and_then(|text| text.parse().ok());
    // Older kernels expose fewer columns. The first four are always present.
    Some(CpuTimes {
        user: value(0)?,
        nice: value(1)?,
        system: value(2)?,
        idle: value(3)?,
        iowait: value(4).unwrap_or(0),
        irq: value(5).unwrap_or(0),
        softirq: value(6).unwrap_or(0),
        steal: value(7).unwrap_or(0),
    })
}

/// `/proc/stat`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stat {
    pub total: CpuTimes,
    pub cores: Vec<CpuTimes>,
    /// Processes started since boot.
    pub processes_started: Option<u64>,
    /// Boot time in seconds since the Unix epoch.
    pub boot_time_s: Option<u64>,
    pub running: Option<u32>,
}

pub fn parse_stat(text: &str) -> Option<Stat> {
    let mut stat = Stat::default();
    let mut seen_total = false;
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let Some(label) = parts.next() else {
            continue;
        };
        let rest: Vec<&str> = parts.collect();
        match label {
            "cpu" => {
                stat.total = cpu_times(&rest)?;
                seen_total = true;
            }
            _ if label.starts_with("cpu") => stat.cores.push(cpu_times(&rest)?),
            "processes" => stat.processes_started = rest.first().and_then(|v| v.parse().ok()),
            "btime" => stat.boot_time_s = rest.first().and_then(|v| v.parse().ok()),
            "procs_running" => stat.running = rest.first().and_then(|v| v.parse().ok()),
            _ => {}
        }
    }
    seen_total.then_some(stat)
}

/// `/proc/meminfo` values in bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemInfo {
    pub total: Option<u64>,
    /// Available since Linux 3.14. Earlier kernels do not provide this estimate.
    pub available: Option<u64>,
    pub swap_total: Option<u64>,
    pub swap_free: Option<u64>,
    pub commit_limit: Option<u64>,
    pub committed: Option<u64>,
}

pub fn parse_meminfo(text: &str) -> MemInfo {
    let mut info = MemInfo::default();
    for line in text.lines() {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let mut parts = value.split_whitespace();
        let Some(number) = parts.next().and_then(|v| v.parse::<u64>().ok()) else {
            continue;
        };
        let bytes = match parts.next() {
            Some("kB") => number.saturating_mul(1024),
            _ => number,
        };
        let slot = match name {
            "MemTotal" => &mut info.total,
            "MemAvailable" => &mut info.available,
            "SwapTotal" => &mut info.swap_total,
            "SwapFree" => &mut info.swap_free,
            "CommitLimit" => &mut info.commit_limit,
            "Committed_AS" => &mut info.committed,
            _ => continue,
        };
        *slot = Some(bytes);
    }
    info
}

/// `/proc/<pid>/stat`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcStat {
    pub pid: u32,
    /// Short process name from the kernel, up to 15 characters. May contain spaces and
    /// parentheses.
    pub name: String,
    pub state: char,
    pub ppid: u32,
    pub major_faults: u64,
    /// CPU time in ticks.
    pub utime: u64,
    pub stime: u64,
    pub threads: u32,
    /// Start time in ticks since boot. Together with the PID, it identifies the process until
    /// reboot.
    pub start_ticks: u64,
    pub rss_pages: u64,
    /// Last CPU the process ran on. Available since Linux 2.2.8.
    pub processor: Option<u32>,
}

pub fn parse_proc_stat(text: &str) -> Option<ProcStat> {
    // The parenthesized name may contain parentheses, so use the last closing parenthesis.
    let open = text.find('(')?;
    let close = text.rfind(')')?;
    if close < open {
        return None;
    }
    let pid = text[..open].trim().parse().ok()?;
    let name = text[open + 1..close].to_string();
    let fields: Vec<&str> = text[close + 1..].split_whitespace().collect();
    // Follow proc(5) field numbers, with field 3 (state) at index 0.
    let field = |number: usize| fields.get(number - 3).copied();
    let number = |position: usize| field(position).and_then(|v| v.parse::<u64>().ok());
    Some(ProcStat {
        pid,
        name,
        state: field(3)?.chars().next()?,
        ppid: u32::try_from(number(4)?).ok()?,
        major_faults: number(12)?,
        utime: number(14)?,
        stime: number(15)?,
        threads: u32::try_from(number(20)?).ok()?,
        start_ticks: number(22)?,
        rss_pages: number(24)?,
        processor: number(39).and_then(|cpu| u32::try_from(cpu).ok()),
    })
}

/// Allowed CPUs from `Cpus_allowed_list` in `/proc/<pid>/task/<tid>/status`, e.g. `0-3,6`.
pub fn parse_cpus_allowed(status: &str) -> Option<Vec<u32>> {
    let list = status
        .lines()
        .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))?;
    let mut cpus = Vec::new();
    for part in list.trim().split(',').filter(|part| !part.is_empty()) {
        match part.split_once('-') {
            Some((first, last)) => cpus.extend(first.parse::<u32>().ok()?..=last.parse().ok()?),
            None => cpus.push(part.parse().ok()?),
        }
    }
    Some(cpus)
}

/// Selected fields from `/proc/<pid>/status`, with memory values in bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProcStatus {
    /// Real user ID.
    pub uid: Option<u32>,
    pub vm_rss: Option<u64>,
    /// Anonymous RSS, the closest approximation to private memory. Available since Linux 4.5.
    pub rss_anon: Option<u64>,
    pub threads: Option<u32>,
}

pub fn parse_proc_status(text: &str) -> ProcStatus {
    let mut status = ProcStatus::default();
    for line in text.lines() {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let first = value.split_whitespace().next();
        let kib = || first.and_then(|v| v.parse::<u64>().ok()).map(|v| v * 1024);
        match name {
            "Uid" => status.uid = first.and_then(|v| v.parse().ok()),
            "VmRSS" => status.vm_rss = kib(),
            "RssAnon" => status.rss_anon = kib(),
            "Threads" => status.threads = first.and_then(|v| v.parse().ok()),
            _ => {}
        }
    }
    status
}

/// `/proc/<pid>/io`. Requires kernel task I/O accounting and permission to read the process's
/// counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProcIo {
    /// Bytes read from storage, excluding cache hits.
    pub read_bytes: u64,
    pub write_bytes: u64,
}

pub fn parse_proc_io(text: &str) -> Option<ProcIo> {
    let mut read = None;
    let mut write = None;
    for line in text.lines() {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim().parse().ok();
        match name {
            "read_bytes" => read = value,
            "write_bytes" => write = value,
            _ => {}
        }
    }
    Some(ProcIo {
        read_bytes: read?,
        write_bytes: write?,
    })
}

/// NUL-separated arguments from `/proc/<pid>/cmdline`. Kernel threads have none.
pub fn parse_cmdline(bytes: &[u8]) -> Option<String> {
    let text: Vec<String> = bytes
        .split(|byte| *byte == 0)
        .filter(|part| !part.is_empty())
        .map(|part| String::from_utf8_lossy(part).into_owned())
        .collect();
    (!text.is_empty()).then(|| text.join(" "))
}

/// One row of `/proc/diskstats` with cumulative counters since boot.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiskStat {
    pub name: String,
    pub reads: u64,
    pub sectors_read: u64,
    /// Total wait time for all reads in milliseconds.
    pub read_ms: u64,
    pub writes: u64,
    pub sectors_written: u64,
    pub write_ms: u64,
    /// Time with I/O in progress in milliseconds, used to calculate utilization.
    pub io_ms: u64,
    /// Time weighted by the number of outstanding operations, used to calculate average queue
    /// length.
    pub weighted_ms: u64,
}

pub fn parse_diskstats(text: &str) -> Vec<DiskStat> {
    text.lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let number = |index: usize| fields.get(index)?.parse().ok();
            Some(DiskStat {
                name: fields.get(2)?.to_string(),
                reads: number(3)?,
                sectors_read: number(5)?,
                read_ms: number(6)?,
                writes: number(7)?,
                sectors_written: number(9)?,
                write_ms: number(10)?,
                io_ms: number(12)?,
                weighted_ms: number(13)?,
            })
        })
        .collect()
}

/// Whole disks, excluding partitions, RAM disks and loop devices. Each sector counts as 512
/// bytes.
pub fn is_whole_disk(name: &str) -> bool {
    let digits_tail = |prefix: &str| {
        name.strip_prefix(prefix)
            .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_lowercase()))
    };
    if name.starts_with("ram") || name.starts_with("loop") || name.starts_with("zram") {
        return false;
    }
    // Partition names include `nvme0n1p2` and `mmcblk0p1`.
    if name.starts_with("nvme") || name.starts_with("mmcblk") {
        return !name.contains('p');
    }
    digits_tail("sd") || digits_tail("vd") || digits_tail("xvd") || digits_tail("hd")
}

pub const SECTOR_BYTES: u64 = 512;

/// One interface from `/proc/net/dev`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetDev {
    pub name: String,
    pub received_bytes: u64,
    pub sent_bytes: u64,
}

pub fn parse_net_dev(text: &str) -> Vec<NetDev> {
    text.lines()
        .filter_map(|line| {
            let (name, values) = line.split_once(':')?;
            let fields: Vec<u64> = values
                .split_whitespace()
                .map(|v| v.parse().ok())
                .collect::<Option<_>>()?;
            Some(NetDev {
                name: name.trim().to_string(),
                received_bytes: *fields.first()?,
                sent_bytes: *fields.get(8)?,
            })
        })
        .collect()
}

/// PSI data from `/proc/pressure/{cpu,memory,io}`. Unavailable without `CONFIG_PSI` or with
/// `psi=0`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Pressure {
    /// Percentage of the last 10 seconds during which at least one task stalled.
    pub some_avg10: f32,
    /// Percentage of time all tasks stalled. Available for CPU since Linux 5.13.
    pub full_avg10: Option<f32>,
    /// Total stall time in microseconds.
    pub some_total_us: u64,
}

pub fn parse_pressure(text: &str) -> Option<Pressure> {
    let mut pressure = None;
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let kind = parts.next()?;
        let mut avg10 = None;
        let mut total = None;
        for part in parts {
            match part.split_once('=') {
                Some(("avg10", value)) => avg10 = value.parse::<f32>().ok(),
                Some(("total", value)) => total = value.parse::<u64>().ok(),
                _ => {}
            }
        }
        match kind {
            "some" => {
                pressure = Some(Pressure {
                    some_avg10: avg10?,
                    full_avg10: None,
                    some_total_us: total?,
                });
            }
            "full" => {
                if let Some(pressure) = &mut pressure {
                    pressure.full_avg10 = avg10;
                }
            }
            _ => {}
        }
    }
    pressure
}

/// `/proc/<pid>/statm` in pages. Reading it each tick costs less than reading `status`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProcStatm {
    pub resident: u64,
    /// File-backed or shared pages (`RssFile` + `RssShmem`). The remaining pages count as private
    /// anonymous memory.
    pub shared: u64,
}

impl ProcStatm {
    pub fn private_pages(&self) -> u64 {
        self.resident.saturating_sub(self.shared)
    }
}

pub fn parse_statm(text: &str) -> Option<ProcStatm> {
    let mut fields = text.split_whitespace().skip(1);
    Some(ProcStatm {
        resident: fields.next()?.parse().ok()?,
        shared: fields.next()?.parse().ok()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const STAT: &str = include_str!("../fixtures/stat.txt");
    const MEMINFO: &str = include_str!("../fixtures/meminfo.txt");
    const NET_DEV: &str = include_str!("../fixtures/net_dev.txt");
    const DISKSTATS: &str = include_str!("../fixtures/diskstats.txt");
    const PRESSURE: &str = include_str!("../fixtures/pressure_memory.txt");
    const PID1: &str = include_str!("../fixtures/pid1.txt");

    #[test]
    fn stat_has_totals_cores_and_boot_time() {
        let stat = parse_stat(STAT).unwrap();
        assert_eq!(stat.cores.len(), 4);
        assert_eq!(stat.total.total(), 4000);
        assert_eq!(stat.boot_time_s, Some(1_700_000_000));
        assert_eq!(stat.processes_started, Some(125));
        assert!(
            parse_stat("intr 1 2 3\n").is_none(),
            "ohne cpu-Zeile nichts"
        );
    }

    #[test]
    fn older_kernels_with_fewer_cpu_columns_still_parse() {
        let stat = parse_stat("cpu 10 0 5 100\ncpu0 10 0 5 100\n").unwrap();
        assert_eq!(stat.total.iowait, 0);
        assert_eq!(stat.cores.len(), 1);
    }

    #[test]
    fn busy_percent_counts_iowait_as_idle() {
        let before = CpuTimes {
            user: 100,
            idle: 100,
            ..CpuTimes::default()
        };
        let after = CpuTimes {
            user: 150,
            idle: 120,
            iowait: 30,
            ..CpuTimes::default()
        };
        assert_eq!(after.busy_percent_since(&before), 50.0);
        assert_eq!(before.busy_percent_since(&before), 0.0);
        // A counter reset cannot produce negative utilization.
        assert_eq!(before.busy_percent_since(&after), 0.0);
    }

    #[test]
    fn meminfo_in_bytes_and_missing_fields_stay_missing() {
        let info = parse_meminfo(MEMINFO);
        assert!(info.total.unwrap() > info.available.unwrap());
        assert_eq!(info.total.unwrap() % 1024, 0);
        assert!(info.commit_limit.is_some() && info.committed.is_some());
        let old = parse_meminfo("MemTotal: 1024 kB\nMemFree: 512 kB\n");
        assert_eq!(old.total, Some(1024 * 1024));
        assert_eq!(old.available, None, "ältere Kernel schätzen nicht selbst");
    }

    #[test]
    fn process_stat_with_spaces_and_parentheses_in_the_name() {
        let line = "4242 (Web (Content) x) S 1 4242 4242 0 -1 4194560 10 0 3 0 250 50 0 0 20 0 \
                    27 0 98765 1000000 2048 18446744073709551615";
        let stat = parse_proc_stat(line).unwrap();
        assert_eq!(stat.pid, 4242);
        assert_eq!(stat.name, "Web (Content) x");
        assert_eq!(stat.state, 'S');
        assert_eq!(stat.ppid, 1);
        assert_eq!(stat.major_faults, 3);
        assert_eq!((stat.utime, stat.stime), (250, 50));
        assert_eq!(stat.threads, 27);
        assert_eq!(stat.start_ticks, 98765);
        assert_eq!(stat.rss_pages, 2048);
        assert_eq!(stat.processor, None, "gekürzte Zeile ohne Feld 39");
        let init = parse_proc_stat(PID1.lines().next().unwrap()).unwrap();
        assert_eq!((init.pid, init.name.as_str(), init.ppid), (1, "systemd", 0));
        assert_eq!(init.processor, Some(2));
        assert!(parse_proc_stat("12 (cut").is_none());
        assert!(parse_proc_stat("12 (short) S 1").is_none());
    }

    #[test]
    fn allowed_processors_expand_ranges() {
        let status = "Name:	worker
Cpus_allowed:	4f
Cpus_allowed_list:	0-3,6
";
        assert_eq!(parse_cpus_allowed(status), Some(vec![0, 1, 2, 3, 6]));
        assert_eq!(
            parse_cpus_allowed(
                "Cpus_allowed_list:	5
"
            ),
            Some(vec![5])
        );
        assert_eq!(
            parse_cpus_allowed(PID1).map(|cpus| cpus.is_empty()),
            Some(false)
        );
        assert_eq!(
            parse_cpus_allowed(
                "Name:	x
"
            ),
            None
        );
    }

    #[test]
    fn process_status_reads_memory_and_owner() {
        let status = parse_proc_status(PID1);
        assert_eq!(status.uid, Some(0));
        assert!(status.vm_rss.unwrap() >= status.rss_anon.unwrap());
        assert!(status.threads.is_some());
        let kernel_thread =
            parse_proc_status("Name:\tkworker/0:0\nUid:\t0\t0\t0\t0\nThreads:\t1\n");
        assert_eq!(
            kernel_thread.vm_rss, None,
            "Kernel-Threads haben keinen RSS"
        );
    }

    #[test]
    fn process_io_is_optional() {
        let io = parse_proc_io(
            "rchar: 10\nwchar: 20\nsyscr: 1\nsyscw: 1\nread_bytes: 4096\nwrite_bytes: 8192\ncancelled_write_bytes: 0\n",
        )
        .unwrap();
        assert_eq!((io.read_bytes, io.write_bytes), (4096, 8192));
        assert_eq!(parse_proc_io(""), None);
    }

    #[test]
    fn command_line_joins_arguments_and_is_empty_for_kernel_threads() {
        assert_eq!(
            parse_cmdline(b"/usr/bin/python3\0-m\0http.server\0"),
            Some("/usr/bin/python3 -m http.server".to_string())
        );
        assert_eq!(parse_cmdline(b""), None);
    }

    #[test]
    fn disks_skip_partitions_ram_and_loop_devices() {
        let disks: Vec<DiskStat> = parse_diskstats(DISKSTATS)
            .into_iter()
            .filter(|disk| is_whole_disk(&disk.name))
            .collect();
        let names: Vec<_> = disks.iter().map(|disk| disk.name.as_str()).collect();
        assert_eq!(names, ["sda", "sdb"]);
        for (name, whole) in [
            ("sda", true),
            ("sda1", false),
            ("nvme0n1", true),
            ("nvme0n1p2", false),
            ("mmcblk0", true),
            ("mmcblk0p1", false),
            ("vdb", true),
            ("loop3", false),
            ("ram0", false),
            ("zram0", false),
        ] {
            assert_eq!(is_whole_disk(name), whole, "{name}");
        }
    }

    #[test]
    fn network_interfaces_with_received_and_sent_bytes() {
        let interfaces = parse_net_dev(NET_DEV);
        let names: Vec<&str> = interfaces.iter().map(|item| item.name.as_str()).collect();
        assert!(
            names.contains(&"lo") && names.contains(&"eth0"),
            "{names:?}"
        );
        let lo = &interfaces[names.iter().position(|name| *name == "lo").unwrap()];
        assert!(lo.received_bytes > 0 && lo.sent_bytes > 0);
    }

    #[test]
    fn pressure_some_and_full() {
        let memory = parse_pressure(PRESSURE).unwrap();
        assert_eq!(memory.some_avg10, 2.5);
        assert_eq!(memory.full_avg10, Some(0.5));
        let cpu_old =
            parse_pressure("some avg10=1.50 avg60=0.10 avg300=0.00 total=1234\n").unwrap();
        assert_eq!(cpu_old.some_avg10, 1.5);
        assert_eq!(cpu_old.full_avg10, None);
        assert_eq!(cpu_old.some_total_us, 1234);
        assert_eq!(parse_pressure(""), None);
    }

    #[test]
    fn statm_splits_private_from_shared_pages() {
        let statm = parse_statm("5602 3162 2130 286 0 607 0\n").unwrap();
        assert_eq!(statm.resident, 3162);
        assert_eq!(statm.private_pages(), 3162 - 2130);
        assert!(parse_statm("5602").is_none());
    }
}
