//! The runner keeps recent frames and its own resource usage on both Linux and Windows. The
//! collector owns the process metadata.

use std::collections::{HashSet, VecDeque};

use mon_collect::catalog::Catalog;
use mon_diagnose::Report;
use mon_model::{Frame, ProcKey, ProcUsage};

/// Maximum history in seconds needed for diagnosis.
const KEEP_FRAMES: usize = 130;

#[derive(Default)]
pub struct Window {
    pub frames: VecDeque<Frame>,
    pub budget: Budget,
}

impl Window {
    pub fn push(&mut self, frame: Frame) {
        self.frames.push_back(frame);
        while self.frames.len() > KEEP_FRAMES {
            self.frames.pop_front();
        }
    }

    /// Drops metadata for exited processes, except those in retained frames or needed to tell where
    /// the others came from.
    pub fn prune(&self, catalog: &mut Catalog, live: &[ProcKey]) {
        let mut keep: HashSet<ProcKey> = live.iter().copied().collect();
        for frame in &self.frames {
            keep.extend(frame.usage.iter().map(|(key, _)| *key));
            keep.extend(frame.churn.iter().filter_map(|group| group.parent));
        }
        let keep = catalog.with_evidence(keep);
        catalog.retain(|key| keep.contains(key));
    }

    pub fn report(&mut self, catalog: &Catalog) -> Report {
        mon_diagnose::analyze(self.frames.make_contiguous(), catalog)
    }

    /// Formats a status line with load, memory, processes and diagnostic findings. The headline
    /// depends on response times that some machines cannot measure, so it is omitted. `note`
    /// appends details such as stale data or capture errors.
    pub fn summary(&mut self, catalog: &Catalog, processes: usize, note: Option<&str>) -> String {
        let report = self.report(catalog);
        let Some(frame) = self.frames.back() else {
            return note.unwrap_or("no measurement yet").to_string();
        };
        let system = &frame.system;
        let memory = if system.memory_total_bytes == 0 {
            "RAM   n/a".to_string()
        } else {
            format!("RAM {:>5.1} %", system.memory_used_percent())
        };
        let findings = match report.findings.as_slice() {
            [] => "no findings".to_string(),
            findings => {
                let mut titles: Vec<&str> = findings
                    .iter()
                    .take(3)
                    .map(|finding| finding.title.as_str())
                    .collect();
                let more = findings.len().saturating_sub(titles.len());
                let more = (more > 0).then(|| format!("+{more} more"));
                titles.extend(more.as_deref());
                titles.join("; ")
            }
        };
        let top = frame
            .usage
            .iter()
            .max_by(|left, right| left.1.cpu_percent.total_cmp(&right.1.cpu_percent))
            .and_then(|(key, usage)| {
                let name = catalog.get(key)?.name.as_str();
                Some(format!("{name} {:.1} %", usage.cpu_percent))
            })
            .unwrap_or_else(|| "-".to_string());
        let mut line = format!(
            "CPU {:>5.1} % | {memory} | {processes} processes | top: {top} | {findings}",
            system.cpu_percent,
        );
        if let Some(note) = note {
            line.push_str(" | ");
            line.push_str(note);
        }
        line
    }
}

/// Tracks the runner's resource usage against the ADR 0005 targets of under 30 MiB of private
/// resident memory and under 1% of one logical CPU on average.
#[derive(Default)]
pub struct Budget {
    samples: u32,
    /// Sum of CPU percentages relative to one core.
    core_percent_sum: f64,
    pub peak_private_bytes: u64,
    pub last_private_bytes: u64,
}

impl Budget {
    /// Records a tick for the runner itself. `cpu_percent` is relative to the whole machine.
    pub fn observe(&mut self, usage: &ProcUsage, logical_cpus: u32) {
        self.samples += 1;
        self.core_percent_sum += f64::from(usage.cpu_percent) * f64::from(logical_cpus.max(1));
        self.peak_private_bytes = self.peak_private_bytes.max(usage.private_bytes);
        self.last_private_bytes = usage.private_bytes;
    }

    pub fn mean_core_percent(&self) -> f64 {
        if self.samples == 0 {
            return 0.0;
        }
        self.core_percent_sum / f64::from(self.samples)
    }

    pub fn text(&self) -> String {
        let mib = |bytes: u64| bytes as f64 / (1024.0 * 1024.0);
        format!(
            "Own usage over {} ticks: {:.2} % of one core on average, private resident {:.1} MiB (peak {:.1} MiB)",
            self.samples,
            self.mean_core_percent(),
            mib(self.last_private_bytes),
            mib(self.peak_private_bytes),
        )
    }
}

#[cfg(test)]
mod tests {
    use mon_model::{ProcMeta, SystemMetric};

    use super::*;

    fn key(pid: u32) -> ProcKey {
        ProcKey { pid, start_time: 1 }
    }

    fn meta(pid: u32, name: &str) -> ProcMeta {
        ProcMeta {
            key: key(pid),
            parent: None,
            parent_pid: 0,
            name: name.to_string(),
            session: 0,
            command: None,
            directory: None,
            inherited: Default::default(),
        }
    }

    #[test]
    fn the_window_keeps_recent_frames_and_their_processes() {
        let mut window = Window::default();
        let mut catalog = Catalog::default();
        catalog.insert(meta(1, "init"));
        catalog.insert(meta(2, "gone"));
        catalog.insert(meta(3, "busy"));
        for second in 0..200 {
            window.push(Frame {
                time_ms: second * 1000,
                interval_s: 1.0,
                system: SystemMetric {
                    cpu_percent: 40.0,
                    memory_total_bytes: 100,
                    memory_available_bytes: 50,
                    ..SystemMetric::default()
                },
                usage: vec![(
                    key(3),
                    ProcUsage {
                        cpu_percent: 25.0,
                        ..ProcUsage::default()
                    },
                )],
                churn: Vec::new(),
                gpu_loads: Vec::new(),
            });
        }
        assert_eq!(window.frames.len(), KEEP_FRAMES);
        window.prune(&mut catalog, &[key(1)]);
        assert!(catalog.contains(&key(1)) && catalog.contains(&key(3)));
        assert!(!catalog.contains(&key(2)));
        let summary = window.summary(&catalog, 2, None);
        assert!(summary.contains("busy 25.0 %"), "{summary}");
        assert!(summary.contains("RAM  50.0 %"), "{summary}");
        let summary = window.summary(&catalog, 2, Some("capture silent for 9 s"));
        assert!(summary.ends_with("| capture silent for 9 s"), "{summary}");
    }

    #[test]
    fn findings_show_even_without_response_time_probes() {
        let mut window = Window::default();
        let catalog = Catalog::default();
        for second in 0..60 {
            window.push(Frame {
                time_ms: second * 1000,
                interval_s: 1.0,
                system: SystemMetric {
                    memory_total_bytes: 100 << 30,
                    memory_available_bytes: 1 << 30,
                    logical_cpus: 4,
                    ..SystemMetric::default()
                },
                ..Frame::default()
            });
        }
        assert!(
            !window.report(&catalog).hang_active,
            "ohne Probes kein Hänger"
        );
        let summary = window.summary(&catalog, 1, None);
        assert!(summary.contains("Memory low"), "{summary}");
        // Missing memory data must not imply full memory usage.
        window.push(Frame {
            time_ms: 60_000,
            ..Frame::default()
        });
        assert!(window.summary(&catalog, 1, None).contains("RAM   n/a"));
    }

    #[test]
    fn the_budget_counts_shares_of_one_core() {
        let mut budget = Budget::default();
        let usage = |cpu_percent, private_bytes| ProcUsage {
            cpu_percent,
            private_bytes,
            ..ProcUsage::default()
        };
        budget.observe(&usage(0.1, 10 << 20), 8);
        budget.observe(&usage(0.0, 12 << 20), 8);
        assert!((budget.mean_core_percent() - 0.4).abs() < 1e-6);
        assert_eq!(budget.peak_private_bytes, 12 << 20);
        assert!(budget.text().contains("12.0 MiB"));
    }
}
