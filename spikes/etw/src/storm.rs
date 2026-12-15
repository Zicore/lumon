//! Load generator that records each PID it starts for comparison with captured events.

use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::collector::TOKEN;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// Cap the number of processes per scenario to prevent overload.
const MAX_CHILDREN: usize = 30_000;
/// Give every nth child a long command line.
const LONG_CMDLINE_EVERY: usize = 100;
const LONG_CMDLINE_CHARS: usize = 8_000;
const PACED_WORKERS: usize = 16;

#[derive(Clone, Copy)]
pub enum Load {
    /// Wait without launching processes.
    Idle,
    /// Launch at a steady rate in processes per second.
    Paced(usize),
    /// Run workers at full speed. Each worker waits for its own child.
    Unlimited { workers: usize },
    /// Start a fixed number of processes as fast as possible.
    Count { children: usize, workers: usize },
}

pub struct Outcome {
    pub pids: Vec<u32>,
    pub elapsed: Duration,
    pub spawn_errors: usize,
}

pub fn run(noop: &Path, load: Load, duration: Duration) -> Outcome {
    let begin = Instant::now();
    let (workers, rate, limit) = match load {
        Load::Idle => {
            std::thread::sleep(duration);
            return Outcome {
                pids: Vec::new(),
                elapsed: begin.elapsed(),
                spawn_errors: 0,
            };
        }
        Load::Paced(rate) => (PACED_WORKERS, Some(rate), MAX_CHILDREN),
        Load::Unlimited { workers } => (workers, None, MAX_CHILDREN),
        Load::Count { children, workers } => (workers, None, children.min(MAX_CHILDREN)),
    };

    let next = Arc::new(AtomicUsize::new(0));
    let results = Arc::new(Mutex::new((Vec::with_capacity(limit), 0usize)));
    let padding = "x".repeat(LONG_CMDLINE_CHARS);

    let handles: Vec<_> = (0..workers)
        .map(|_| {
            let noop = noop.to_path_buf();
            let next = Arc::clone(&next);
            let results = Arc::clone(&results);
            let padding = padding.clone();
            std::thread::spawn(move || {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    if index >= limit || begin.elapsed() >= duration {
                        return;
                    }
                    if let Some(rate) = rate {
                        let due = Duration::from_secs_f64(index as f64 / rate as f64);
                        if due >= duration {
                            return;
                        }
                        if let Some(wait) = due.checked_sub(begin.elapsed()) {
                            std::thread::sleep(wait);
                        }
                    }

                    let mut command = Command::new(&noop);
                    command
                        .arg(format!("{TOKEN}{index}"))
                        .creation_flags(CREATE_NO_WINDOW)
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null());
                    if index.is_multiple_of(LONG_CMDLINE_EVERY) {
                        command.arg(&padding);
                    }

                    match command.spawn() {
                        Ok(mut child) => {
                            let pid = child.id();
                            let _ = child.wait();
                            results.lock().unwrap().0.push(pid);
                        }
                        Err(_) => results.lock().unwrap().1 += 1,
                    }
                }
            })
        })
        .collect();

    for handle in handles {
        let _ = handle.join();
    }
    let elapsed = begin.elapsed();
    let (pids, spawn_errors) = std::mem::take(&mut *results.lock().unwrap());
    Outcome {
        pids,
        elapsed,
        spawn_errors,
    }
}
