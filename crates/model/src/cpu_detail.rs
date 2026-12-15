//! On-demand snapshots of CPU time by thread and logical processor. They stay in memory only during
//! analysis and are never recorded.

use crate::ProcKey;

/// Snapshot of all threads and logical processors. Times are cumulative, in nanoseconds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CpuDetail {
    /// Index matching `SystemMetric::cpu_cores`.
    pub cores: Vec<CoreTimes>,
    pub threads: Vec<ThreadTimes>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CoreTimes {
    /// Total elapsed time for this processor, including idle time.
    pub total_ns: u64,
    /// Time spent busy.
    pub busy_ns: u64,
    /// Busy time spent handling interrupts and deferred work (DPCs on Windows, softirqs on Linux).
    pub interrupt_ns: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadTimes {
    pub process: ProcKey,
    pub process_name: String,
    pub tid: u32,
    /// User and kernel time.
    pub cpu_ns: u64,
    /// Last processor to run the thread, where available (Linux).
    pub last_cpu: Option<u32>,
}

/// Scheduling constraints queried individually for the few threads flagged by analysis.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ThreadPlacement {
    /// Thread name assigned by the program.
    pub name: Option<String>,
    /// Allowed logical processors, or `None` if the OS does not report them.
    pub allowed: Option<Vec<u32>>,
    /// Scheduler's preferred processor. The thread may run elsewhere.
    pub ideal: Option<u32>,
}
