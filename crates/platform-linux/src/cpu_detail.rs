//! On-demand CPU time analysis by thread and logical processor. Reading `/proc` leaves no
//! persistent state.

use mon_model::ProcKey;
use mon_model::cpu_detail::{CoreTimes, CpuDetail, ThreadPlacement, ThreadTimes};

use crate::procfs::{parse_cpus_allowed, parse_proc_stat, parse_stat};

pub struct Reader {
    nanos_per_tick: u64,
}

impl Default for Reader {
    fn default() -> Self {
        Self::new()
    }
}

impl Reader {
    pub fn new() -> Self {
        let ticks = crate::reader::system_constants().clock_ticks.max(1);
        Self {
            nanos_per_tick: 1_000_000_000 / ticks,
        }
    }

    pub fn read(&mut self) -> Result<CpuDetail, String> {
        let stat = std::fs::read_to_string("/proc/stat").map_err(|error| error.to_string())?;
        let stat = parse_stat(&stat).ok_or("/proc/stat unlesbar")?;
        let ns = |ticks: u64| ticks.saturating_mul(self.nanos_per_tick);
        let cores = stat
            .cores
            .iter()
            .map(|core| CoreTimes {
                total_ns: ns(core.total()),
                busy_ns: ns(core.total().saturating_sub(core.idle_all())),
                interrupt_ns: ns(core.irq + core.softirq),
            })
            .collect();
        let mut threads = Vec::new();
        let processes = std::fs::read_dir("/proc").map_err(|error| error.to_string())?;
        for pid in processes
            .flatten()
            .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
        {
            // Skip processes that exit during the scan.
            let Some(process) = std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .ok()
                .and_then(|text| parse_proc_stat(&text))
            else {
                continue;
            };
            let Ok(tasks) = std::fs::read_dir(format!("/proc/{pid}/task")) else {
                continue;
            };
            for task in tasks.flatten() {
                let Some(thread) = std::fs::read_to_string(task.path().join("stat"))
                    .ok()
                    .and_then(|text| parse_proc_stat(&text))
                else {
                    continue;
                };
                threads.push(ThreadTimes {
                    process: ProcKey {
                        pid,
                        start_time: process.start_ticks,
                    },
                    process_name: process.name.clone(),
                    tid: thread.pid,
                    cpu_ns: ns(thread.utime + thread.stime),
                    last_cpu: thread.processor,
                });
            }
        }
        Ok(CpuDetail { cores, threads })
    }
}

/// Thread name and allowed CPUs. Linux has no preferred CPU setting.
pub fn placement(pid: u32, tid: u32) -> ThreadPlacement {
    let task = format!("/proc/{pid}/task/{tid}");
    ThreadPlacement {
        name: std::fs::read_to_string(format!("{task}/comm"))
            .ok()
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty()),
        allowed: std::fs::read_to_string(format!("{task}/status"))
            .ok()
            .and_then(|status| parse_cpus_allowed(&status)),
        ideal: None,
    }
}

/// CPU time of the calling thread, used to measure analysis overhead.
pub fn own_thread_cpu_ns() -> Option<u64> {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    if unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time) } != 0 {
        return None;
    }
    Some(u64::try_from(time.tv_sec).ok()? * 1_000_000_000 + u64::try_from(time.tv_nsec).ok()?)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::time::Duration;

    use super::{Reader, own_thread_cpu_ns, placement};

    #[test]
    fn a_busy_thread_shows_about_one_processor_and_where_it_ran() {
        let stop = Arc::new(AtomicBool::new(false));
        let tid = Arc::new(AtomicU32::new(0));
        let worker = {
            let (stop, tid) = (stop.clone(), tid.clone());
            std::thread::spawn(move || {
                tid.store(unsafe { libc::gettid() } as u32, Ordering::SeqCst);
                let mut state = 1u64;
                while !stop.load(Ordering::Relaxed) {
                    state = state.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(1);
                }
                std::hint::black_box(state);
            })
        };
        while tid.load(Ordering::SeqCst) == 0 {
            std::thread::yield_now();
        }
        let mut reader = Reader::new();
        let before = reader.read().expect("erster Stand");
        std::thread::sleep(Duration::from_millis(500));
        let after = reader.read().expect("zweiter Stand");
        let tid = tid.load(Ordering::SeqCst);
        let place = placement(std::process::id(), tid);
        stop.store(true, Ordering::Relaxed);
        worker.join().unwrap();

        let find = |detail: &mon_model::cpu_detail::CpuDetail| {
            detail
                .threads
                .iter()
                .find(|thread| thread.tid == tid)
                .cloned()
                .expect("Arbeits-Thread")
        };
        let share = (find(&after).cpu_ns - find(&before).cpu_ns) as f64 / 500e6;
        assert!(share > 0.6 && share < 1.2, "Anteil {share}");
        assert!(find(&after).last_cpu.is_some());
        assert_eq!(after.cores.len(), before.cores.len());
        assert!(!after.cores.is_empty());
        assert!(place.allowed.is_some_and(|cpus| !cpus.is_empty()));
        assert!(own_thread_cpu_ns().is_some());
    }
}
