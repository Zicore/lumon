//! Cross-platform rules for including processes in a frame. Recording and diagnostics use the same
//! thresholds.

use mon_model::ProcUsage;

/// Treat processes below these thresholds as idle to keep the active set small.
const ACTIVE_CPU_PERCENT: f32 = 0.02;
const ACTIVE_IO_BYTES_PER_S: f32 = 64.0 * 1024.0;
const ACTIVE_PRIVATE_BYTES: u64 = 512 * 1024 * 1024;

pub fn is_active(usage: &ProcUsage) -> bool {
    usage.cpu_percent >= ACTIVE_CPU_PERCENT
        || usage.net_received_per_s + usage.net_sent_per_s >= ACTIVE_IO_BYTES_PER_S
        || usage.read_bytes_per_s + usage.write_bytes_per_s >= ACTIVE_IO_BYTES_PER_S
        || usage.private_bytes >= ACTIVE_PRIVATE_BYTES
        || usage.ready_threads > 0
        || usage.gpu_percent >= 0.5
}
