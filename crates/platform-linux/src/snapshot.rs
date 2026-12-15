//! Converts two sets of raw readings into shared data models. Pure calculations let tests use the
//! same fixtures on every platform.

use mon_model::{Capabilities, ProcKey, ProcSample, SystemMetric};

use crate::procfs::{MemInfo, NetDev, ProcIo, ProcStat, ProcStatm, Stat};

/// Baseline Linux runner capabilities. Response times and hung windows require a desktop session.
/// These defaults also exclude GPU and sensor readings, per-process network traffic and the
/// Windows private working set.
pub const CAPABILITIES: Capabilities = Capabilities {
    response_time: false,
    gpu: false,
    sensors: false,
    net_per_process: false,
    private_working_set: false,
    storage_scan: false,
    recordings: true,
};

/// System constants for unit conversions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Constants {
    /// CPU ticks per second (`CLK_TCK`).
    pub clock_ticks: u64,
    pub page_size: u64,
}

impl Default for Constants {
    /// Typical x86_64 values for tests only.
    fn default() -> Self {
        Self {
            clock_ticks: 100,
            page_size: 4096,
        }
    }
}

/// Raw system-wide readings at one point in time.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SystemRaw {
    pub stat: Stat,
    pub memory: MemInfo,
    pub net: Vec<NetDev>,
    /// `vm.overcommit_memory`. Only strict mode (2) enforces `CommitLimit`.
    pub overcommit: Option<u8>,
    /// Whole disks, excluding partitions and virtual devices.
    pub disks: Vec<crate::procfs::DiskStat>,
}

/// Disk metrics over the sampling interval. A counter reset yields a zero delta. Free space stays
/// unknown because a whole disk can contain multiple filesystems.
fn disk_metric(
    before: &crate::procfs::DiskStat,
    after: &crate::procfs::DiskStat,
    interval_s: f32,
) -> mon_model::DiskMetric {
    use crate::procfs::SECTOR_BYTES;
    let delta = |now: u64, earlier: u64| now.saturating_sub(earlier);
    let operations = delta(after.reads, before.reads) + delta(after.writes, before.writes);
    let waited = delta(after.read_ms, before.read_ms) + delta(after.write_ms, before.write_ms);
    let interval_ms = interval_s * 1000.0;
    mon_model::DiskMetric {
        label: after.name.clone(),
        latency_ms: if operations > 0 {
            waited as f32 / operations as f32
        } else {
            0.0
        },
        queue: delta(after.weighted_ms, before.weighted_ms) as f32 / interval_ms,
        transfers_per_s: operations as f32 / interval_s,
        read_per_s: (delta(after.sectors_read, before.sectors_read) * SECTOR_BYTES) as f32
            / interval_s,
        write_per_s: (delta(after.sectors_written, before.sectors_written) * SECTOR_BYTES) as f32
            / interval_s,
        free_percent: None,
        busy_percent: (delta(after.io_ms, before.io_ms) as f32 / interval_ms * 100.0).min(100.0),
    }
}

/// Converts a process to the shared model. Store CPU time in ticks in `cycles` so the same
/// per-sample calculations apply on Linux and Windows.
///
/// Private memory here means anonymous resident memory (RSS excluding file-backed and shared
/// pages). Windows measures private bytes and the private working set differently.
pub fn process_sample(
    stat: &ProcStat,
    statm: Option<&ProcStatm>,
    io: Option<&ProcIo>,
    constants: Constants,
) -> ProcSample {
    let ticks = stat.utime + stat.stime;
    let page = constants.page_size;
    ProcSample {
        key: ProcKey {
            pid: stat.pid,
            start_time: stat.start_ticks,
        },
        parent_pid: stat.ppid,
        name: stat.name.clone(),
        session: 0,
        threads: stat.threads,
        ready_threads: 0,
        cycles: ticks,
        cpu_time_100ns: ticks.saturating_mul(10_000_000) / constants.clock_ticks.max(1),
        private_bytes: statm.map_or(0, |statm| statm.private_pages() * page),
        working_set: statm.map_or(stat.rss_pages, |statm| statm.resident) * page,
        working_set_private: 0,
        read_bytes: io.map_or(0, |io| io.read_bytes),
        write_bytes: io.map_or(0, |io| io.write_bytes),
        hard_faults: u32::try_from(stat.major_faults).unwrap_or(u32::MAX),
        handles: 0,
    }
}

/// Process share of total CPU capacity. 100% means all logical CPUs.
pub fn cpu_percent(ticks: u64, interval_s: f32, logical_cpus: u32, constants: Constants) -> f32 {
    let capacity = constants.clock_ticks as f32 * interval_s * logical_cpus.max(1) as f32;
    if capacity <= 0.0 {
        return 0.0;
    }
    ticks as f32 / capacity * 100.0
}

/// Exclude loopback traffic because it stays on the host.
fn external_bytes(net: &[NetDev]) -> (u64, u64) {
    net.iter()
        .filter(|device| device.name != "lo")
        .fold((0, 0), |(down, up), device| {
            (down + device.received_bytes, up + device.sent_bytes)
        })
}

/// System metrics between samples. These counters do not supply volume free space, CPU frequency,
/// DPC time or sensor readings.
pub fn system_metric(before: &SystemRaw, after: &SystemRaw, interval_s: f32) -> SystemMetric {
    let interval_s = interval_s.max(0.001);
    let cores: Vec<f32> = after
        .stat
        .cores
        .iter()
        .zip(&before.stat.cores)
        .map(|(now, earlier)| now.busy_percent_since(earlier))
        .collect();
    let logical_cpus = u32::try_from(after.stat.cores.len()).unwrap_or(u32::MAX);
    let (down_before, up_before) = external_bytes(&before.net);
    let (down_after, up_after) = external_bytes(&after.net);
    let memory = &after.memory;
    // Without `MemAvailable` (before Linux 3.14), report memory as unknown to avoid implying it
    // is full.
    let (memory_total_bytes, memory_available_bytes) = match (memory.total, memory.available) {
        (Some(total), Some(available)) => (total, available),
        _ => (0, 0),
    };
    // Only strict mode enforces `CommitLimit` like the Windows commit limit. In other modes,
    // `Committed_AS` can exceed it without a memory shortage.
    let (commit_used_bytes, commit_limit_bytes) = match (after.overcommit, memory.committed) {
        (Some(2), Some(committed)) => (committed, memory.commit_limit.unwrap_or(0)),
        _ => (0, 0),
    };
    SystemMetric {
        cpu_percent: after.stat.total.busy_percent_since(&before.stat.total),
        cpu_cores: cores,
        // No throttling information. A value of 100 means unthrottled.
        cpu_limit_percent: 100.0,
        logical_cpus,
        // Runnable tasks include both running and waiting tasks. Count only those beyond the CPU
        // count as waiting.
        ready_threads: after.stat.running.unwrap_or(0).saturating_sub(logical_cpus),
        memory_available_bytes,
        memory_total_bytes,
        commit_used_bytes,
        commit_limit_bytes,
        net_down_per_s: down_after.saturating_sub(down_before) as f32 / interval_s,
        net_up_per_s: up_after.saturating_sub(up_before) as f32 / interval_s,
        disks: after
            .disks
            .iter()
            .map(|now| {
                let earlier = before
                    .disks
                    .iter()
                    .find(|disk| disk.name == now.name)
                    .unwrap_or(now);
                disk_metric(earlier, now, interval_s)
            })
            .collect(),
        ..SystemMetric::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procfs::{CpuTimes, parse_meminfo, parse_net_dev, parse_proc_stat, parse_stat};

    const STAT: &str = include_str!("../fixtures/stat.txt");
    const MEMINFO: &str = include_str!("../fixtures/meminfo.txt");
    const NET_DEV: &str = include_str!("../fixtures/net_dev.txt");
    const PID1: &str = include_str!("../fixtures/pid1.txt");

    fn raw() -> SystemRaw {
        SystemRaw {
            stat: parse_stat(STAT).unwrap(),
            memory: parse_meminfo(MEMINFO),
            net: parse_net_dev(NET_DEV),
            overcommit: None,
            disks: Vec::new(),
        }
    }

    #[test]
    fn disks_come_from_counter_deltas_and_free_space_stays_unknown() {
        use crate::procfs::{DiskStat, parse_diskstats};
        let before = parse_diskstats(
            "259 0 nvme0n1 1000 0 8000 500 2000 0 16000 1500 0 900 2000 0 0 0 0 0 0\n",
        );
        let after = parse_diskstats(
            "259 0 nvme0n1 1100 0 10000 520 2100 0 20000 1580 1 1150 2400 0 0 0 0 0 0\n",
        );
        let mut earlier = raw();
        earlier.disks = before;
        let mut now = raw();
        now.disks = after.clone();
        let metric = system_metric(&earlier, &now, 1.0);
        let disk = &metric.disks[0];
        assert_eq!(disk.label, "nvme0n1");
        assert_eq!(disk.free_percent, None);
        assert_eq!(disk.transfers_per_s, 200.0);
        assert_eq!(disk.read_per_s, 2000.0 * 512.0);
        assert_eq!(disk.write_per_s, 4000.0 * 512.0);
        assert!((disk.latency_ms - 0.5).abs() < 1e-6, "{}", disk.latency_ms);
        assert!((disk.busy_percent - 25.0).abs() < 1e-3);
        assert!((disk.queue - 0.4).abs() < 1e-6);
        // The first tick reports the disk with no activity because there is no baseline.
        let first = system_metric(&now, &now, 1.0);
        assert_eq!(first.disks[0].busy_percent, 0.0);
        // Counter resets yield zero without wrapping.
        let mut reset = raw();
        reset.disks = vec![DiskStat {
            name: "nvme0n1".to_string(),
            ..DiskStat::default()
        }];
        let wrapped = system_metric(&now, &reset, 1.0);
        assert_eq!(wrapped.disks[0].read_per_s, 0.0);
        assert_eq!(wrapped.disks[0].busy_percent, 0.0);
    }

    #[test]
    fn a_process_keeps_pid_and_start_ticks_as_identity() {
        let stat = parse_proc_stat(PID1.lines().next().unwrap()).unwrap();
        assert_eq!(stat.start_ticks, 2142);
        let statm = ProcStatm {
            resident: 300,
            shared: 200,
        };
        let io = ProcIo {
            read_bytes: 4096,
            write_bytes: 8192,
        };
        let sample = process_sample(&stat, Some(&statm), Some(&io), Constants::default());
        assert_eq!(sample.key.pid, 1);
        assert_eq!(sample.key.start_time, stat.start_ticks);
        assert_eq!(sample.private_bytes, 100 * 4096);
        assert_eq!(sample.working_set, 300 * 4096);
        assert_eq!(sample.working_set_private, 0, "kein Windows-Wert");
        assert_eq!(sample.cycles, stat.utime + stat.stime);
        assert_eq!(sample.read_bytes, 4096);
        // The process remains visible even without permission to read `io` and `statm`.
        let bare = process_sample(&stat, None, None, Constants::default());
        assert_eq!(bare.read_bytes, 0);
        assert_eq!(bare.working_set, stat.rss_pages * 4096);
    }

    #[test]
    fn one_busy_core_of_four_is_a_quarter() {
        let constants = Constants::default();
        assert_eq!(cpu_percent(100, 1.0, 4, constants), 25.0);
        assert_eq!(cpu_percent(50, 0.5, 1, constants), 100.0);
        assert_eq!(cpu_percent(10, 0.0, 4, constants), 0.0);
    }

    #[test]
    fn system_values_come_from_the_difference() {
        let before = raw();
        let mut after = before.clone();
        let busy = |times: &mut CpuTimes| {
            times.user += 30;
            times.idle += 70;
        };
        busy(&mut after.stat.total);
        after.stat.cores.iter_mut().for_each(busy);
        after.stat.running = Some(after.stat.cores.len() as u32 + 3);
        for device in &mut after.net {
            device.received_bytes += 1000;
            device.sent_bytes += 500;
        }
        let system = system_metric(&before, &after, 2.0);
        assert!((system.cpu_percent - 30.0).abs() < 0.01);
        assert_eq!(system.cpu_cores.len(), before.stat.cores.len());
        assert_eq!(system.logical_cpus as usize, before.stat.cores.len());
        assert_eq!(system.ready_threads, 3);
        let external = before
            .net
            .iter()
            .filter(|device| device.name != "lo")
            .count() as f32;
        assert_eq!(system.net_down_per_s, 500.0 * external);
        assert_eq!(system.net_up_per_s, 250.0 * external);
        assert_eq!(system.memory_total_bytes, before.memory.total.unwrap());
        assert!(system.disks.is_empty() && system.gpus.is_empty());
        assert_eq!(
            system.commit_limit_bytes, 0,
            "ohne strikten Modus keine Grenze"
        );
    }

    #[test]
    fn memory_and_commit_are_unknown_rather_than_wrong() {
        let mut raw = raw();
        raw.memory.available = None;
        let system = system_metric(&raw, &raw, 1.0);
        assert_eq!(system.memory_total_bytes, 0);
        assert_eq!(system.memory_used_percent(), 0.0, "nicht 100 %");
        raw = super::tests::raw();
        raw.overcommit = Some(2);
        let strict = system_metric(&raw, &raw, 1.0);
        assert_eq!(strict.commit_used_bytes, raw.memory.committed.unwrap());
        assert_eq!(strict.commit_limit_bytes, raw.memory.commit_limit.unwrap());
        raw.overcommit = Some(0);
        assert_eq!(system_metric(&raw, &raw, 1.0).commit_used_bytes, 0);
    }
}
