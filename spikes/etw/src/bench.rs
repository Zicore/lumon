//! Fixed workloads for comparing costs with and without an ETW session.
//!
//! The consumer measures only its own CPU time. Timing the same workload in both
//! configurations also captures logging overhead on other threads.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Threading::{
    CreateEventW, INFINITE, SetEvent, WaitForSingleObject,
};

use crate::storm::{self, Load};

const PAIRS: usize = 8;
const HANDOFFS: u32 = 40_000;
const SPAWNS: usize = 400;
const SPAWN_WORKERS: usize = 16;
const COMPUTE_ROUNDS: u64 = 400_000_000;

struct Event(HANDLE);

// Kernel events can be shared across threads.
unsafe impl Send for Event {}
unsafe impl Sync for Event {}

impl Event {
    fn new() -> Self {
        Self(unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) })
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

/// Force context switches by waiting on kernel events instead of spinning on locks.
pub fn ping_pong() -> Duration {
    let begin = Instant::now();
    let mut threads = Vec::new();
    for _ in 0..PAIRS {
        let first = Arc::new(Event::new());
        let second = Arc::new(Event::new());
        for (wait, signal, starts) in [
            (Arc::clone(&first), Arc::clone(&second), true),
            (Arc::clone(&second), Arc::clone(&first), false),
        ] {
            threads.push(std::thread::spawn(move || {
                if starts {
                    unsafe { SetEvent(signal.0) };
                }
                for _ in 0..HANDOFFS {
                    unsafe { WaitForSingleObject(wait.0, INFINITE) };
                    unsafe { SetEvent(signal.0) };
                }
            }));
        }
    }
    for thread in threads {
        let _ = thread.join();
    }
    begin.elapsed()
}

/// Generate lifecycle events by starting many processes.
pub fn spawn_batch(noop: &Path) -> Duration {
    let begin = Instant::now();
    let _ = storm::run(
        noop,
        Load::Count {
            children: SPAWNS,
            workers: SPAWN_WORKERS,
        },
        Duration::from_secs(60),
    );
    begin.elapsed()
}

/// Use a compute-only control workload that logging should barely affect.
pub fn compute() -> Duration {
    let begin = Instant::now();
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    for _ in 0..COMPUTE_ROUNDS {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
    }
    std::hint::black_box(state);
    begin.elapsed()
}
