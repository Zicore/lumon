//! Platform-independent data model.

pub mod agent_session;
pub mod autostart;
pub mod cpu_detail;

pub use agent_session::{AgentSession, Inherited};

/// A process's open TCP connections.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TcpUse {
    pub listening: Vec<u16>,
    pub established: u32,
}

/// Process identity. Pair the PID with the start time because the OS can reuse PIDs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ProcKey {
    pub pid: u32,
    /// Start time in the platform's native units.
    pub start_time: u64,
}

/// Cumulative process counters sampled directly from the OS at one point in time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcSample {
    pub key: ProcKey,
    pub parent_pid: u32,
    pub name: String,
    pub session: u32,
    pub threads: u32,
    /// Ready threads waiting only for an available CPU.
    pub ready_threads: u32,
    pub cycles: u64,
    pub cpu_time_100ns: u64,
    pub private_bytes: u64,
    pub working_set: u64,
    pub working_set_private: u64,
    pub read_bytes: u64,
    pub write_bytes: u64,
    pub hard_faults: u32,
    pub handles: u32,
}

/// Graphics cards told apart in the load of a process.
pub const GPU_CARDS: usize = 4;

/// Utilization of the busiest engine on each card, indexed as in [`SystemMetric::gpus`].
pub type GpuLoads = [f32; GPU_CARDS];

/// Sums the loads of some processes on each card.
pub fn gpu_loads(rows: &[(ProcKey, GpuLoads)], members: &[ProcKey]) -> GpuLoads {
    let mut sum = GpuLoads::default();
    for (_, loads) in rows.iter().filter(|(key, _)| members.contains(key)) {
        for (sum, load) in sum.iter_mut().zip(loads) {
            *sum += load;
        }
    }
    sum
}

/// Resource usage by one process over a sampling interval.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ProcUsage {
    /// Share of total system CPU capacity. 100 means all logical CPUs are fully occupied.
    pub cpu_percent: f32,
    pub read_bytes_per_s: f32,
    pub write_bytes_per_s: f32,
    pub hard_faults_per_s: f32,
    pub private_bytes: u64,
    /// Physical memory private to this process. Omitted from recordings and read back as zero.
    pub private_working_set: u64,
    pub ready_threads: u32,
    pub threads: u32,
    /// Utilization of the busiest GPU engine across all cards, as a percentage.
    pub gpu_percent: f32,
    pub gpu_memory_bytes: u64,
    /// Network traffic from kernel events in full mode, otherwise zero.
    pub net_received_per_s: f32,
    pub net_sent_per_s: f32,
}

/// Known process attributes that remain constant over its lifetime.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ProcMeta {
    pub key: ProcKey,
    pub parent: Option<ProcKey>,
    pub parent_pid: u32,
    pub name: String,
    pub session: u32,
    /// Redacted command line, if readable.
    pub command: Option<String>,
    /// Working directory when first detected, queried only for agents. It can be missing or change
    /// later, so it only hints at the project. Excluded from recordings.
    pub directory: Option<String>,
    /// Agent session this process was started from, read once from its environment.
    pub inherited: Inherited,
}

#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DiskMetric {
    /// Windows drive letter (`C`) or Linux device name (`nvme0n1`). Use this ID only for display
    /// and selection, never as a path.
    pub label: String,
    pub latency_ms: f32,
    pub queue: f32,
    pub transfers_per_s: f32,
    pub read_per_s: f32,
    pub write_per_s: f32,
    /// Free space as a percentage. Unknown for devices without a single filesystem, such as a Linux
    /// disk with multiple partitions.
    pub free_percent: Option<f32>,
    pub busy_percent: f32,
}

impl DiskMetric {
    /// Formats drive letters as `C:` and leaves other IDs such as `nvme0n1` unchanged.
    pub fn name(&self) -> String {
        Self::name_for_label(&self.label)
    }

    /// Format a drive selection even when the current sample lacks that drive.
    pub fn name_for_label(label: &str) -> String {
        let mut chars = label.chars();
        match (chars.next(), chars.next()) {
            (Some(letter), None) if letter.is_ascii_alphabetic() => format!("{letter}:"),
            _ => label.to_owned(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct GpuMetric {
    /// Each metric the driver omits stays absent. Zero is a valid reading.
    pub utilization_percent: Option<f32>,
    pub temperature_c: Option<f32>,
    /// Fan speed as a percentage of maximum speed.
    pub fan_percent: Option<f32>,
    pub power_w: Option<f32>,
    /// Dedicated video memory, which may be absent on integrated GPUs that use shared memory.
    pub memory_used_bytes: Option<u64>,
    pub memory_total_bytes: Option<u64>,
    /// System RAM used by the GPU (“Shared GPU memory” in Windows). This is the primary memory for
    /// integrated graphics.
    pub shared_used_bytes: Option<u64>,
}

impl GpuMetric {
    /// Percentage of dedicated video memory in use when both readings are available.
    pub fn memory_used_percent(&self) -> Option<f32> {
        match (self.memory_used_bytes, self.memory_total_bytes) {
            (Some(used), Some(total)) if total > 0 => Some(used as f32 / total as f32 * 100.0),
            _ => None,
        }
    }
}

/// A motherboard fan or pump.
#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FanMetric {
    /// Name reported by the sensor chip, e.g. `CPU Fan`.
    pub name: String,
    pub rpm: f32,
    /// Fan control percentage, if reported by the chip.
    pub percent: Option<f32>,
}

/// CPU and motherboard readings from the sensor sidecar. Absent if the sidecar is unconfigured.
#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SensorMetric {
    /// CPU control temperature (Tctl/Tdie or package).
    pub cpu_c: Option<f32>,
    /// Temperature per CCD on AMD CPUs only.
    pub ccd_c: Vec<f32>,
    pub cpu_power_w: Option<f32>,
    pub board_c: Option<f32>,
    pub fans: Vec<FanMetric>,
}

/// Active probes of system responsiveness.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ProbeMetric {
    /// Worst normal-priority timer delay during the interval.
    pub sched_normal_ms: f32,
    /// Worst high-priority timer delay. Delays at both priorities suggest kernel or driver
    /// activity.
    pub sched_high_ms: f32,
    /// Worst uncached read latency across all drives.
    pub io_ms: f32,
    /// Windows shell response time.
    pub ui_ms: f32,
    /// PID of the process that owns an unresponsive foreground window.
    pub hung_pid: Option<u32>,
    /// Process the unresponsive window is waiting for, according to the wait chain.
    pub blocked_by_pid: Option<u32>,
    pub foreground_pid: Option<u32>,
}

/// System-wide metrics for one interval.
#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SystemMetric {
    pub cpu_percent: f32,
    /// Utilization per logical CPU.
    pub cpu_cores: Vec<f32>,
    /// Current frequency derived from the base frequency and performance counter.
    pub cpu_mhz: f32,
    /// Below 100%, Windows is limiting CPU performance, e.g. due to heat.
    pub cpu_limit_percent: f32,
    /// ACPI thermal zone reading, if available. Often coarse and independent of core sensors.
    pub thermal_zone_c: Option<f32>,
    pub dpc_percent: f32,
    pub interrupt_percent: f32,
    pub logical_cpus: u32,
    pub ready_threads: u32,
    pub memory_available_bytes: u64,
    pub memory_total_bytes: u64,
    pub commit_used_bytes: u64,
    pub commit_limit_bytes: u64,
    pub pages_in_per_s: f32,
    pub pages_out_per_s: f32,
    pub net_down_per_s: f32,
    pub net_up_per_s: f32,
    pub disks: Vec<DiskMetric>,
    /// All GPUs in system order, e.g. GPU 0 and GPU 1 in Task Manager. Names use the same indices
    /// in [`SourceInfo::gpu_names`].
    pub gpus: Vec<GpuMetric>,
    /// `gpus` contains only the primary GPU from a legacy source (recording before format 6 or
    /// runner without a GPU list). Its index cannot identify a current adapter.
    pub gpu_main_only: bool,
    pub sensors: Option<SensorMetric>,
    pub probes: ProbeMetric,
    /// Process starts per second. With polling alone, Linux counts newly observed processes
    /// and Windows estimates the rate from process sequence numbers.
    pub process_starts_per_s: f32,
    /// True when the rate comes from kernel start events. It stays true even if events are lost.
    pub starts_exact: bool,
    /// Cumulative losses in the process tracing session. This sums lost ETW events and buffers
    /// plus events dropped when the collector's queue was full. Zero when polling only.
    pub events_lost: u32,
    /// Whether capture includes per-process network traffic. Available only in full mode.
    pub net_per_process: bool,
}

/// Processes grouped by name and parent for one interval. With polling alone, the collector
/// counts newly observed processes after the initial sample. In full mode it counts stop
/// events, including exits of processes that started in earlier intervals.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ChurnGroup {
    pub parent: Option<ProcKey>,
    pub name: String,
    pub count: u32,
    /// Share of CPU capacity based on exit cycles minus any cycles in the current sample
    /// for each process. Zero when polling only.
    pub cpu_percent: f32,
}

/// One sampling interval.
#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Frame {
    /// End of the interval in milliseconds since the Unix epoch.
    pub time_ms: u64,
    pub interval_s: f32,
    pub system: SystemMetric,
    /// Active processes plus the collector itself, so its overhead stays visible. On Windows, this
    /// includes processes that exited during the interval, with the processor load of their last
    /// moments.
    pub usage: Vec<(ProcKey, ProcUsage)>,
    pub churn: Vec<ChurnGroup>,
    /// Load of processes on each card of a computer with several. Processes without any are
    /// missing. Empty despite a load in [`ProcUsage::gpu_percent`] if the source does not tell the
    /// cards apart.
    pub gpu_loads: Vec<(ProcKey, GpuLoads)>,
}

impl SystemMetric {
    /// Index of the GPU with the most dedicated memory, taking the first on ties. This favors a
    /// dedicated GPU over integrated graphics.
    pub fn main_gpu_index(&self) -> Option<usize> {
        self.gpus
            .iter()
            .enumerate()
            .rev()
            .max_by_key(|(_, gpu)| gpu.memory_total_bytes.unwrap_or(0))
            .map(|(index, _)| index)
    }

    /// Primary GPU for the header, overview and other displays that show a single value.
    pub fn main_gpu(&self) -> Option<GpuMetric> {
        self.main_gpu_index().map(|index| self.gpus[index])
    }

    pub fn memory_used_percent(&self) -> f32 {
        if self.memory_total_bytes == 0 {
            return 0.0;
        }
        let used = self
            .memory_total_bytes
            .saturating_sub(self.memory_available_bytes);
        used as f32 / self.memory_total_bytes as f32 * 100.0
    }

    pub fn commit_used_percent(&self) -> f32 {
        if self.commit_limit_bytes == 0 {
            return 0.0;
        }
        self.commit_used_bytes as f32 / self.commit_limit_bytes as f32 * 100.0
    }

    /// Worst disk latency across all drives.
    pub fn worst_disk(&self) -> Option<DiskMetric> {
        self.disks
            .iter()
            .max_by(|left, right| left.latency_ms.total_cmp(&right.latency_ms))
            .cloned()
    }
}

/// Stable ID the hub assigns to the host supplying the readings. Its name and address are for
/// display only.
///
/// A [`ProcKey`] is unique only within a source. Two hosts can use the same PID and start time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SourceId(pub u64);

impl SourceId {
    /// The local host.
    pub const LOCAL: Self = Self(0);

    pub fn is_local(self) -> bool {
        self == Self::LOCAL
    }
}

/// A single boot of a source. PIDs and start times can repeat after a reboot. Linux measures start
/// times relative to boot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct BootId(pub u64);

/// Measurements a source can supply. Show missing metrics as unavailable and reserve zero for
/// actual readings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capabilities {
    /// Response times and unresponsive windows, measurable only in a desktop session.
    pub response_time: bool,
    pub gpu: bool,
    pub sensors: bool,
    pub net_per_process: bool,
    /// Physical memory private to the process as counted by Windows.
    pub private_working_set: bool,
    /// Drive scans for directory sizes.
    pub storage_scan: bool,
    /// Recordings the app can read directly.
    pub recordings: bool,
}

impl Capabilities {
    pub const ALL: Self = Self {
        response_time: true,
        gpu: true,
        sensors: true,
        net_per_process: true,
        private_working_set: true,
        storage_scan: true,
        recordings: true,
    };
}

/// Description of a data source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceInfo {
    pub id: SourceId,
    pub name: String,
    /// OS display name, e.g. “Windows 11” or “Ubuntu 24.04”.
    pub os: String,
    pub boot: BootId,
    pub capabilities: Capabilities,
    pub cpu_name: Option<String>,
    /// GPU names indexed as in [`SystemMetric::gpus`].
    pub gpu_names: Vec<String>,
}

impl SourceInfo {
    pub fn is_local(&self) -> bool {
        self.id.is_local()
    }

    /// Name of the GPU at this index, if known.
    pub fn gpu_name(&self, index: usize) -> Option<&str> {
        self.gpu_names
            .get(index)
            .map(String::as_str)
            .filter(|name| !name.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::{DiskMetric, ProcKey, SystemMetric};

    #[test]
    fn reused_pid_is_a_different_process() {
        let first = ProcKey {
            pid: 1234,
            start_time: 100,
        };
        let second = ProcKey {
            pid: 1234,
            start_time: 200,
        };

        assert_ne!(first, second);
    }

    #[test]
    fn memory_share_handles_missing_totals() {
        assert_eq!(SystemMetric::default().memory_used_percent(), 0.0);
        let system = SystemMetric {
            memory_total_bytes: 100,
            memory_available_bytes: 25,
            ..SystemMetric::default()
        };
        assert_eq!(system.memory_used_percent(), 75.0);
    }

    #[test]
    fn worst_disk_is_the_slowest() {
        let system = SystemMetric {
            disks: vec![
                DiskMetric {
                    label: "C".to_string(),
                    latency_ms: 1.0,
                    ..DiskMetric::default()
                },
                DiskMetric {
                    label: "nvme0n1".to_string(),
                    latency_ms: 9.0,
                    ..DiskMetric::default()
                },
            ],
            ..SystemMetric::default()
        };
        let worst = system.worst_disk().unwrap();
        assert_eq!(worst.label, "nvme0n1");
        assert_eq!(worst.name(), "nvme0n1");
        assert_eq!(system.disks[0].name(), "C:");
    }
}
