//! Analyze events independently of the ETW backend.

use std::collections::HashSet;
use std::fmt::Write as _;

use windows_sys::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;

/// Pass this argument to each child to identify its command line in events.
pub const TOKEN: &str = "--spike-token=";

const MAX_NOTES: usize = 24;

pub struct Record {
    pub pid: u32,
    /// Event timestamp as FILETIME (100 ns units).
    pub timestamp: i64,
    /// Delay from event to callback in 100 ns units.
    pub latency: i64,
}

pub struct Collector {
    parent: u32,
    live: HashSet<u32>,
    pub starts: Vec<Record>,
    pub ends: Vec<Record>,
    pub total_events: u64,
    pub parse_errors: u64,
    pub max_cmdline: usize,
    pub token_hits: u64,
    /// Sum of `CPUCycleCount` across child stop events.
    pub child_cycles: u64,
    /// Extra work per event for the slow-consumer control run.
    pub spin: std::time::Duration,
    pub notes: Vec<String>,
}

impl Collector {
    pub fn new(parent: u32) -> Self {
        Self {
            parent,
            live: HashSet::with_capacity(1024),
            starts: Vec::with_capacity(16 * 1024),
            ends: Vec::with_capacity(16 * 1024),
            total_events: 0,
            parse_errors: 0,
            max_cmdline: 0,
            token_hits: 0,
            child_cycles: 0,
            spin: std::time::Duration::ZERO,
            notes: Vec::new(),
        }
    }

    pub fn burn_spin(&self) {
        if self.spin.is_zero() {
            return;
        }
        let begin = std::time::Instant::now();
        while begin.elapsed() < self.spin {
            std::hint::spin_loop();
        }
    }

    pub fn is_child(&self, parent: u32) -> bool {
        parent == self.parent
    }

    pub fn on_start(&mut self, pid: u32, parent: u32, timestamp: i64) {
        if !self.is_child(parent) {
            return;
        }
        self.live.insert(pid);
        self.starts.push(Record {
            pid,
            timestamp,
            latency: latency_since(timestamp),
        });
    }

    /// Return whether a tracked child exited.
    pub fn on_end(&mut self, pid: u32, timestamp: i64) -> bool {
        let tracked = self.live.remove(&pid);
        if tracked {
            self.ends.push(Record {
                pid,
                timestamp,
                latency: latency_since(timestamp),
            });
        }
        tracked
    }

    pub fn on_cmdline(&mut self, chars: usize, has_token: bool) {
        self.max_cmdline = self.max_cmdline.max(chars);
        self.token_hits += u64::from(has_token);
    }

    pub fn note(&mut self, text: impl FnOnce() -> String) {
        if self.notes.len() < MAX_NOTES {
            self.notes.push(text());
        }
    }

    /// Line format for sending results to the orchestrator.
    pub fn serialize(&self, out: &mut String) {
        for (kind, records) in [("S", &self.starts), ("E", &self.ends)] {
            for record in records {
                let _ = writeln!(
                    out,
                    "{kind} {} {} {}",
                    record.pid, record.timestamp, record.latency
                );
            }
        }
        for note in &self.notes {
            let _ = writeln!(out, "N {note}");
        }
    }
}

fn latency_since(timestamp: i64) -> i64 {
    let mut now = unsafe { std::mem::zeroed() };
    unsafe { GetSystemTimePreciseAsFileTime(&mut now) };
    let now = (i64::from(now.dwHighDateTime) << 32) | i64::from(now.dwLowDateTime);
    now - timestamp
}
