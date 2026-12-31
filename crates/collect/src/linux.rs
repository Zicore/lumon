//! Linux samples `/proc` once per tick using the same data model as Windows.
//!
//! Polling misses processes that start and exit between ticks, so starts are a sample
//! (`starts_exact = false`). GPU and sensor readings depend on drivers and permissions. See ADR
//! 0005, section 5.

use std::collections::{HashMap, HashSet};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use mon_model::{ChurnGroup, Frame, ProcKey, ProcSample, ProcUsage};
use mon_platform_linux::reader::Reader;
use mon_platform_linux::snapshot::{SystemRaw, cpu_percent, system_metric};

use crate::activity::is_active;
use crate::catalog::{Catalog, Details, agent_name, display_name};

struct Previous {
    ticks: u64,
    read_bytes: u64,
    write_bytes: u64,
    hard_faults: u32,
}

pub struct Collector {
    reader: Reader,
    /// Local GPU, absent in test fixtures.
    gpu: Option<mon_platform_linux::gpu::Gpu>,
    sensors: mon_platform_linux::sensors::Sensors,
    samples: Vec<ProcSample>,
    system: Option<SystemRaw>,
    previous: HashMap<ProcKey, Previous>,
    last_tick: Instant,
    known_live: HashSet<ProcKey>,
    pub catalog: Catalog,
    /// Latest usage for each live process.
    pub live_usage: HashMap<ProcKey, ProcUsage>,
    pub live: Vec<ProcKey>,
}

#[cfg(target_os = "linux")]
impl Default for Collector {
    fn default() -> Self {
        Self::new()
    }
}

impl Collector {
    /// The local `/proc` filesystem.
    #[cfg(target_os = "linux")]
    pub fn new() -> Self {
        let mut collector = Self::with_reader(Reader::new());
        collector.gpu = mon_platform_linux::gpu::Gpu::detect(collector.reader.sys());
        collector
    }

    pub fn with_reader(reader: Reader) -> Self {
        Self {
            gpu: None,
            sensors: mon_platform_linux::sensors::Sensors::at(reader.sys().join("class/hwmon")),
            reader,
            samples: Vec::new(),
            system: None,
            previous: HashMap::new(),
            last_tick: Instant::now(),
            known_live: HashSet::new(),
            catalog: Catalog::for_platform(crate::catalog::Platform::Linux),
            live_usage: HashMap::new(),
            live: Vec::new(),
        }
    }

    pub fn reader(&self) -> &Reader {
        &self.reader
    }

    /// GPU names indexed as in `SystemMetric::gpus`. Linux currently reports at most one GPU. An
    /// unknown name leaves the entry empty.
    pub fn gpu_names(&self) -> Vec<String> {
        self.gpu
            .iter()
            .map(|gpu| gpu.name().unwrap_or_default().to_string())
            .collect()
    }

    pub fn has_gpu(&self) -> bool {
        self.gpu.is_some()
    }

    /// Does this host report temperatures or fan speeds?
    pub fn has_sensors(&self) -> bool {
        self.sensors.any()
    }

    pub fn tick(&mut self) -> Result<Frame, String> {
        let interval = self.last_tick.elapsed().as_secs_f32().max(0.001);
        self.last_tick = Instant::now();
        let system_now = self.reader.system()?;
        self.reader.processes(&mut self.samples)?;
        let reader = &self.reader;
        let added = self.catalog.observe(&self.samples, |key| Details {
            command: reader.command_line(key.pid),
            inherited: reader.inherited(key.pid),
        });
        // The directory of an agent names the project it works on.
        for key in &added {
            let directory = self
                .catalog
                .get(key)
                .filter(|meta| agent_name(&meta.name, meta.command.as_deref()).is_some())
                .and_then(|_| reader.working_directory(key.pid));
            if let Some(directory) = directory {
                self.catalog.set_directory(key, directory);
            }
        }
        let mut system = match &self.system {
            Some(before) => system_metric(before, &system_now, interval),
            // The first tick has no baseline. Usage is zero, but memory and CPU count are accurate.
            None => system_metric(&system_now, &system_now, interval),
        };
        self.system = Some(system_now);

        let constants = self.reader.constants();
        let cpus = system.logical_cpus;
        // Leave unknown frequencies at zero so the app omits them.
        system.cpu_mhz = self.reader.cpu_mhz(cpus as usize).unwrap_or(0.0);
        system.sensors = self.sensors.read();
        system.gpus = self
            .gpu
            .as_mut()
            .and_then(mon_platform_linux::gpu::Gpu::read)
            .into_iter()
            .collect();
        let own_pid = std::process::id();
        let mut usage_rows = Vec::with_capacity(64);
        let mut live = HashSet::with_capacity(self.samples.len());
        let mut live_keys = Vec::with_capacity(self.samples.len());
        let mut live_usage = HashMap::with_capacity(self.samples.len());
        let mut previous = HashMap::with_capacity(self.samples.len());
        for sample in &self.samples {
            live.insert(sample.key);
            live_keys.push(sample.key);
            let base = ProcUsage {
                private_bytes: sample.private_bytes,
                threads: sample.threads,
                ..ProcUsage::default()
            };
            let usage = match self.previous.get(&sample.key) {
                Some(before) => ProcUsage {
                    cpu_percent: cpu_percent(
                        sample.cycles.saturating_sub(before.ticks),
                        interval,
                        cpus,
                        constants,
                    ),
                    read_bytes_per_s: sample.read_bytes.saturating_sub(before.read_bytes) as f32
                        / interval,
                    write_bytes_per_s: sample.write_bytes.saturating_sub(before.write_bytes) as f32
                        / interval,
                    hard_faults_per_s: sample.hard_faults.saturating_sub(before.hard_faults) as f32
                        / interval,
                    ..base
                },
                None => base,
            };
            // Always show the collector so its own overhead stays visible.
            if is_active(&usage) || sample.key.pid == own_pid {
                usage_rows.push((sample.key, usage));
            }
            live_usage.insert(sample.key, usage);
            previous.insert(
                sample.key,
                Previous {
                    ticks: sample.cycles,
                    read_bytes: sample.read_bytes,
                    write_bytes: sample.write_bytes,
                    hard_faults: sample.hard_faults,
                },
            );
        }
        self.previous = previous;

        let first_tick = self.known_live.is_empty();
        let churn = if first_tick {
            Vec::new()
        } else {
            system.process_starts_per_s = added.len() as f32 / interval;
            self.group_new_processes(&added)
        };
        system.starts_exact = false;
        self.known_live = live;
        self.live_usage = live_usage;
        self.live = live_keys;

        let time_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_millis() as u64);
        Ok(Frame {
            time_ms,
            interval_s: interval,
            system,
            usage: usage_rows,
            churn,
            gpu_loads: Vec::new(),
        })
    }

    /// Group newly observed processes by name and parent. The rows already include their usage.
    fn group_new_processes(&self, added: &[ProcKey]) -> Vec<ChurnGroup> {
        let mut groups: HashMap<(Option<ProcKey>, String), u32> = HashMap::new();
        for key in added {
            if let Some(meta) = self.catalog.get(key) {
                *groups
                    .entry((meta.parent, display_name(&meta.name).to_string()))
                    .or_default() += 1;
            }
        }
        groups
            .into_iter()
            .map(|((parent, name), count)| ChurnGroup {
                parent,
                name,
                count,
                cpu_percent: 0.0,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use mon_platform_linux::snapshot::Constants;

    use super::*;

    const STAT: &str = "cpu  100 0 100 800 0 0 0 0 0 0\n\
        cpu0 50 0 50 400 0 0 0 0 0 0\n\
        cpu1 50 0 50 400 0 0 0 0 0 0\n\
        processes 1000\nprocs_running 1\nbtime 1700000000\n";

    fn write(root: &Path, path: &str, text: &str) {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn process(root: &Path, pid: u32, parent: u32, name: &str, ticks: u64, start: u64) {
        // Field numbers from proc(5) are utime = 14, stime = 15, threads = 20, starttime = 22 and
        // rss = 24.
        let stat = format!(
            "{pid} ({name}) S {parent} 1 1 0 -1 0 0 0 3 0 {ticks} 0 0 0 20 0 1 0 {start} 1000 50 0"
        );
        write(root, &format!("{pid}/stat"), &stat);
        write(root, &format!("{pid}/statm"), "1000 50 20 1 0 30 0\n");
        write(
            root,
            &format!("{pid}/cmdline"),
            &format!("/usr/bin/{name}\0--token=geheim\0"),
        );
    }

    fn fake_proc(tag: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("mon-linux-collect-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        write(&root, "stat", STAT);
        write(
            &root,
            "meminfo",
            "MemTotal: 1000 kB\nMemAvailable: 250 kB\n",
        );
        root
    }

    #[cfg(unix)]
    #[test]
    fn only_agents_carry_their_working_directory() {
        let root = fake_proc("directories");
        for (pid, name) in [(100, "claude"), (101, "bash")] {
            process(&root, pid, 1, name, 0, 500);
            std::os::unix::fs::symlink("/work/web-shop", root.join(format!("{pid}/cwd"))).unwrap();
        }
        let mut collector = Collector::with_reader(Reader::at(&root, Constants::default()));
        collector.tick().unwrap();
        let directory = |pid| {
            let key = ProcKey {
                pid,
                start_time: 500,
            };
            collector.catalog.get(&key).unwrap().directory.clone()
        };
        assert_eq!(directory(100).as_deref(), Some("/work/web-shop"));
        assert_eq!(directory(101), None);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_frame_carries_cpu_from_tick_differences_and_new_processes() {
        let root = fake_proc("frames");
        process(&root, 1, 0, "systemd", 10, 1);
        process(&root, 200, 1, "postgres", 0, 500);
        let mut collector = Collector::with_reader(Reader::at(&root, Constants::default()));
        let first = collector.tick().unwrap();
        assert_eq!(first.system.logical_cpus, 2);
        assert_eq!(first.system.memory_used_percent(), 75.0);
        assert!(
            first.churn.is_empty(),
            "der erste Takt kennt noch keine Starts"
        );
        assert_eq!(collector.live.len(), 2);
        let postgres = ProcKey {
            pid: 200,
            start_time: 500,
        };
        let meta = collector.catalog.get(&postgres).unwrap();
        assert_eq!(meta.parent.map(|parent| parent.pid), Some(1));
        let command = meta.command.as_deref().unwrap();
        assert!(
            !command.contains("geheim"),
            "Kommandozeile bereinigt: {command}"
        );

        // Heavy CPU use by postgres, one new process and an idle PID 1.
        process(&root, 200, 1, "postgres", 1_000, 500);
        process(&root, 300, 200, "worker", 0, 900);
        let second = collector.tick().unwrap();
        let usage = collector.live_usage[&postgres];
        assert!(usage.cpu_percent > 0.0);
        assert!(second.usage.iter().any(|(key, _)| *key == postgres));
        assert_eq!(second.churn.len(), 1);
        assert_eq!(second.churn[0].name, "worker");
        assert!(second.system.process_starts_per_s > 0.0);
        assert!(!second.system.starts_exact);

        // A new start time identifies a different process with the same PID. Its usage starts
        // fresh.
        fs::remove_dir_all(root.join("200")).unwrap();
        process(&root, 200, 1, "postgres", 5_000, 1_200);
        collector.tick().unwrap();
        let reused = ProcKey {
            pid: 200,
            start_time: 1_200,
        };
        assert_eq!(collector.live_usage[&reused].cpu_percent, 0.0);
        assert!(!collector.live_usage.contains_key(&postgres));
        fs::remove_dir_all(root).unwrap();
    }
}
