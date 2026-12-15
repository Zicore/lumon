//! Collects one frame per second with processes, system counters, GPU data, probes and, in full
//! mode, kernel events.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use mon_model::{ChurnGroup, Frame, ProcKey, ProcSample, ProcUsage};
use mon_platform_windows::etw::{self, ProcessEvent};
use mon_platform_windows::gpu::{Adapters, Nvml};
use mon_platform_windows::net::NetSession;
use mon_platform_windows::probes::Probes;
use mon_platform_windows::sampler::Sampler;
use mon_platform_windows::sensors::SensorFeed;
use mon_platform_windows::system::{GpuProcessReader, GpuReading, SystemReader, fixed_drives};
use mon_platform_windows::{is_elevated, procinfo};

use crate::activity::is_active;
use crate::catalog::{Catalog, display_name};

/// Duration of the cycle counter calibration loop.
const CALIBRATION_MS: u64 = 50;
const GPU_MIN_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);
/// Observed process sequence number increment in basic mode (ADR 0002).
const SEQUENCE_STEP: f32 = 2.0;
const START_RATE_WINDOW: std::time::Duration = std::time::Duration::from_secs(3);

pub use crate::{Mode, data_dir};

/// Measures the frequency of the `CycleTime` counter with a short calibration loop.
fn cycle_counter_hz(sampler: &mut Sampler) -> f64 {
    let own = std::process::id();
    let mut samples = Vec::new();
    let read = |sampler: &mut Sampler, samples: &mut Vec<ProcSample>| -> Option<(u64, u64)> {
        sampler.sample(samples).ok()?;
        let me = samples.iter().find(|sample| sample.key.pid == own)?;
        Some((me.cycles, me.cpu_time_100ns))
    };
    let Some((cycles_before, _)) = read(sampler, &mut samples) else {
        return 4.0e9;
    };
    let begin = Instant::now();
    while begin.elapsed().as_millis() < u128::from(CALIBRATION_MS) {
        std::hint::spin_loop();
    }
    let elapsed = begin.elapsed().as_secs_f64();
    let Some((cycles_after, _)) = read(sampler, &mut samples) else {
        return 4.0e9;
    };
    let hz = (cycles_after.saturating_sub(cycles_before)) as f64 / elapsed;
    if hz > 1.0e8 { hz } else { 4.0e9 }
}

struct Previous {
    cycles: u64,
    read_bytes: u64,
    write_bytes: u64,
    hard_faults: u32,
}

const MAX_DIRECTORY_CHECKS: usize = 4096;

/// Processes seen in kernel events and tracked until exit.
struct Lifecycle {
    events: Receiver<ProcessEvent>,
    session: etw::Session,
    /// Map sequence numbers to process identities to preserve parent links across PID reuse.
    by_sequence: HashMap<u64, ProcKey>,
    commands: HashMap<u32, (String, String)>,
}

pub struct Collector {
    sampler: Sampler,
    reader: SystemReader,
    /// Adds temperature, fan speed and power readings for the NVIDIA GPU.
    nvml: Option<Nvml>,
    /// All adapters numbered GPU 0, GPU 1, etc. as in Task Manager.
    adapters: Adapters,
    probes: Probes,
    lifecycle: Option<Lifecycle>,
    /// Per-process network bytes from a separate session in full mode only.
    net: Option<NetSession>,
    mode: Mode,
    cycle_hz: f64,
    previous: HashMap<ProcKey, Previous>,
    samples: Vec<ProcSample>,
    last_tick: Instant,
    known_live: HashSet<ProcKey>,
    /// Tracks the highest sequence number, when it was seen and the last measured start rate.
    start_rate: StartRate,
    pub catalog: Catalog,
    /// Latest usage for each live process.
    pub live_usage: HashMap<ProcKey, ProcUsage>,
    pub live: Vec<ProcKey>,
    pub elevated: bool,
    gpu_reading: Arc<Mutex<GpuReading>>,
    gpu_stop: Arc<AtomicBool>,
    gpu_thread: Option<std::thread::JoinHandle<()>>,
    sensors: SensorFeed,
    /// Agents whose working directory we have already tried to read.
    directory_checked: HashSet<ProcKey>,
}

impl Drop for Collector {
    fn drop(&mut self) {
        self.gpu_stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.gpu_thread.take() {
            let _ = thread.join();
        }
    }
}

/// Read expensive per-process GPU counters on a separate thread at a lower frequency.
fn start_gpu_thread(
    target: Arc<Mutex<GpuReading>>,
    stop: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let Some(mut reader) = GpuProcessReader::new() else {
            return;
        };
        while !stop.load(Ordering::Relaxed) {
            let begin = Instant::now();
            let values = reader.read();
            if let Ok(mut shared) = target.lock() {
                *shared = values;
            }
            // Scale the delay to the read time to use at most 5% of one core.
            let pause = (begin.elapsed() * 20).max(GPU_MIN_INTERVAL);
            let slice = std::time::Duration::from_millis(100);
            let rest = Instant::now();
            while rest.elapsed() < pause && !stop.load(Ordering::Relaxed) {
                std::thread::sleep(slice);
            }
        }
    })
}

/// Estimates the start rate from sequence numbers of newly observed processes.
///
/// Short-lived processes often fall between polls. A poll with no new processes can still miss
/// starts.
#[derive(Default)]
struct StartRate {
    last: Option<(u64, Instant)>,
    rate: f32,
}

impl StartRate {
    fn update(&mut self, newest: Option<u64>, now: Instant) -> f32 {
        match (newest, self.last) {
            (Some(sequence), Some((previous, when))) if sequence > previous => {
                // After a lull, use only recent time so the quiet period doesn't mask the start of
                // a burst.
                let seconds = now
                    .duration_since(when)
                    .min(START_RATE_WINDOW)
                    .as_secs_f32()
                    .max(0.001);
                self.rate = (sequence - previous) as f32 / SEQUENCE_STEP / seconds;
                self.last = Some((sequence, now));
            }
            (Some(sequence), None) => self.last = Some((sequence, now)),
            (None, Some((_, when))) => {
                // Let the estimate decay after a long gap with no new observations.
                let quiet = now.duration_since(when);
                if quiet >= START_RATE_WINDOW {
                    self.rate = self.rate.min(1.0 / quiet.as_secs_f32());
                }
            }
            _ => {}
        }
        self.rate
    }
}

/// One I/O probe directory per writable fixed drive. On the drive that holds recordings, use
/// the application's data directory.
fn probe_dirs() -> Vec<PathBuf> {
    let main = data_dir().join("probe");
    let main_drive = main
        .to_string_lossy()
        .chars()
        .next()
        .map(|drive| drive.to_ascii_uppercase());
    let mut dirs = vec![main];
    for drive in fixed_drives() {
        if Some(drive) != main_drive {
            let dir = PathBuf::from(format!("{drive}:\\ProgramData\\monitor-app\\probe"));
            // Skip the I/O probe on drives where we cannot write.
            if std::fs::create_dir_all(&dir).is_ok() {
                dirs.push(dir);
            }
        }
    }
    dirs
}

impl Collector {
    pub fn new() -> Result<Self, String> {
        let mut sampler = Sampler::new();
        let cycle_hz = cycle_counter_hz(&mut sampler);
        let reader = SystemReader::new()?;
        let elevated = is_elevated();

        let (lifecycle, mode) = if elevated {
            match etw::Session::start() {
                Ok((session, events)) => (
                    Some(Lifecycle {
                        events,
                        session,
                        by_sequence: HashMap::new(),
                        commands: HashMap::new(),
                    }),
                    Mode::Full,
                ),
                Err(error) => (None, Mode::FullFailed(error)),
            }
        } else {
            (None, Mode::Basic)
        };

        let gpu_reading = Arc::new(Mutex::new(GpuReading::default()));
        let gpu_stop = Arc::new(AtomicBool::new(false));
        let gpu_thread = start_gpu_thread(Arc::clone(&gpu_reading), Arc::clone(&gpu_stop));
        let mut collector = Self {
            sampler,
            reader,
            nvml: Nvml::open(),
            adapters: Adapters::open(),
            probes: Probes::start(probe_dirs()),
            // Without a process session, full mode and per-process network data are unavailable.
            net: if mode == Mode::Full {
                NetSession::start().ok()
            } else {
                None
            },
            lifecycle,
            mode,
            cycle_hz,
            previous: HashMap::new(),
            samples: Vec::with_capacity(1024),
            last_tick: Instant::now(),
            known_live: HashSet::new(),
            start_rate: StartRate::default(),
            catalog: Catalog::default(),
            live_usage: HashMap::new(),
            live: Vec::new(),
            elevated,
            gpu_reading,
            gpu_stop,
            gpu_thread: Some(gpu_thread),
            sensors: SensorFeed::start(),
            directory_checked: HashSet::new(),
        };
        // Establish a baseline for the first delta. Count other processes' starts from here on.
        collector.tick()?;
        Ok(collector)
    }

    /// Read each new agent's working directory once, on the same tick as its catalog entry so both
    /// reach the UI together.
    fn read_agent_directories(&mut self) {
        for sample in &self.samples {
            let Some(meta) = self.catalog.get(&sample.key) else {
                continue;
            };
            if meta.directory.is_some()
                || crate::catalog::agent_name(&meta.name, meta.command.as_deref()).is_none()
                || !self.directory_checked.insert(sample.key)
            {
                continue;
            }
            if let Some(directory) = procinfo::working_directory(sample.key.pid) {
                self.catalog.set_directory(&sample.key, directory);
            }
        }
        if self.directory_checked.len() > MAX_DIRECTORY_CHECKS {
            let live: HashSet<ProcKey> = self.samples.iter().map(|sample| sample.key).collect();
            self.directory_checked.retain(|key| live.contains(key));
        }
    }

    pub fn mode(&self) -> &Mode {
        &self.mode
    }

    /// Collects one frame at the caller's sampling interval.
    pub fn tick(&mut self) -> Result<Frame, String> {
        let interval = self.last_tick.elapsed().as_secs_f32().max(0.001);
        self.last_tick = Instant::now();

        self.sampler.sample(&mut self.samples)?;
        let added = self.catalog.observe(&self.samples, procinfo::command_line);
        self.read_agent_directories();

        let mut system = self.reader.read();
        system.probes = self.probes.read();
        system.sensors = self.sensors.read();

        let capacity = self.cycle_hz * f64::from(interval) * f64::from(system.logical_cpus.max(1));
        let mut usage_rows = Vec::with_capacity(128);
        let mut live = HashSet::with_capacity(self.samples.len());
        let mut live_keys = Vec::with_capacity(self.samples.len());
        let mut live_usage = HashMap::with_capacity(self.samples.len());
        let mut ready_total = 0;
        let mut previous = HashMap::with_capacity(self.samples.len());
        let own_pid = std::process::id();
        let GpuReading {
            processes: gpu_processes,
            adapters: gpu_adapters,
        } = self
            .gpu_reading
            .lock()
            .map(|shared| shared.clone())
            .unwrap_or_default();
        system.gpus = self.adapters.read(&gpu_adapters, self.nvml.as_ref());

        let net = self.net.as_ref().map(NetSession::take).unwrap_or_default();
        system.net_per_process = self.net.is_some();
        for sample in &self.samples {
            live.insert(sample.key);
            live_keys.push(sample.key);
            ready_total += sample.ready_threads;
            let gpu = gpu_processes
                .get(&sample.key.pid)
                .copied()
                .unwrap_or_default();
            let traffic = net.get(&sample.key.pid).copied().unwrap_or_default();
            let net_received_per_s = traffic.received as f32 / interval;
            let net_sent_per_s = traffic.sent as f32 / interval;
            let usage = match self.previous.get(&sample.key) {
                // PID 0 represents system idle time and contributes no usage.
                Some(before) if sample.key.pid != 0 => ProcUsage {
                    cpu_percent: (sample.cycles.saturating_sub(before.cycles) as f64 / capacity
                        * 100.0) as f32,
                    read_bytes_per_s: sample.read_bytes.saturating_sub(before.read_bytes) as f32
                        / interval,
                    write_bytes_per_s: sample.write_bytes.saturating_sub(before.write_bytes) as f32
                        / interval,
                    hard_faults_per_s: sample.hard_faults.saturating_sub(before.hard_faults) as f32
                        / interval,
                    private_bytes: sample.private_bytes,
                    private_working_set: sample.working_set_private,
                    ready_threads: sample.ready_threads,
                    threads: sample.threads,
                    gpu_percent: gpu.percent,
                    gpu_memory_bytes: gpu.memory_bytes,
                    net_received_per_s,
                    net_sent_per_s,
                },
                _ => ProcUsage {
                    private_bytes: sample.private_bytes,
                    private_working_set: sample.working_set_private,
                    ready_threads: sample.ready_threads,
                    threads: sample.threads,
                    gpu_percent: gpu.percent,
                    gpu_memory_bytes: gpu.memory_bytes,
                    net_received_per_s,
                    net_sent_per_s,
                    ..ProcUsage::default()
                },
            };
            // Always show the collector so its own overhead stays visible.
            if is_active(&usage) || sample.key.pid == own_pid {
                usage_rows.push((sample.key, usage));
            }
            live_usage.insert(sample.key, usage);
            previous.insert(
                sample.key,
                Previous {
                    cycles: sample.cycles,
                    read_bytes: sample.read_bytes,
                    write_bytes: sample.write_bytes,
                    hard_faults: sample.hard_faults,
                },
            );
        }
        self.previous = previous;
        system.ready_threads = ready_total;

        let polled_rate = self.update_start_rate(&added);
        let first_tick = self.known_live.is_empty();
        let seen_churn = if first_tick {
            Vec::new()
        } else {
            self.group_new_processes(&added)
        };
        self.known_live = live;
        self.live_usage = live_usage;
        self.live = live_keys;

        let churn;
        if self.lifecycle.is_some() {
            let (starts, groups) = self.drain_events(capacity);
            system.process_starts_per_s = starts as f32 / interval;
            system.starts_exact = true;
            churn = groups;
            if let Some(lifecycle) = &self.lifecycle {
                system.events_lost = lifecycle.session.events_lost()
                    + lifecycle.session.dropped.load(Ordering::Relaxed);
            }
        } else {
            system.process_starts_per_s = polled_rate;
            churn = seen_churn;
        }

        let time_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_millis() as u64);
        Ok(Frame {
            time_ms,
            interval_s: interval,
            system,
            usage: usage_rows,
            churn,
        })
    }

    /// Groups newly observed processes by name and parent. Their usage is already in the regular
    /// rows. Observed processes represent only a sample of actual starts.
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

    /// Estimates the start rate in basic mode. The sequence number advances for every system-wide
    /// start, even for processes we miss. Only newly observed processes provide new numbers.
    fn update_start_rate(&mut self, added: &[ProcKey]) -> f32 {
        let newest = added
            .iter()
            .filter_map(|key| procinfo::sequence_number(key.pid))
            .max();
        self.start_rate.update(newest, Instant::now())
    }

    /// Counts start events and groups stop events by name and parent. Exit counters supply CPU
    /// cycles even for processes that ran entirely between polls.
    fn drain_events(&mut self, capacity: f64) -> (u32, Vec<ChurnGroup>) {
        let Some(lifecycle) = &mut self.lifecycle else {
            return (0, Vec::new());
        };
        // Drain all events first. Start and detail events can arrive in either order.
        let events: Vec<ProcessEvent> = lifecycle.events.try_iter().collect();
        for event in &events {
            if let ProcessEvent::Command {
                pid,
                image,
                command,
                ..
            } = event
            {
                lifecycle
                    .commands
                    .insert(*pid, (image.clone(), command.clone()));
            }
        }

        let mut starts = 0u32;
        let mut groups: HashMap<(Option<ProcKey>, String), (u32, u64)> = HashMap::new();
        for event in events {
            match event {
                ProcessEvent::Command { .. } => {}
                ProcessEvent::Started {
                    pid,
                    sequence,
                    create_time,
                    parent_pid,
                    parent_sequence,
                    session,
                } => {
                    starts += 1;
                    let key = ProcKey {
                        pid,
                        start_time: create_time,
                    };
                    lifecycle.by_sequence.insert(sequence, key);
                    let parent = lifecycle.by_sequence.get(&parent_sequence).copied();
                    if !self.catalog.contains(&key) {
                        let (name, command) = lifecycle
                            .commands
                            .remove(&pid)
                            .unwrap_or_else(|| (String::new(), String::new()));
                        self.catalog.insert(mon_model::ProcMeta {
                            key,
                            parent,
                            parent_pid,
                            name,
                            session,
                            command: (!command.is_empty()).then(|| crate::redact::redact(&command)),
                            directory: None,
                        });
                    }
                }
                ProcessEvent::Stopped {
                    pid,
                    sequence,
                    create_time,
                    cycles,
                    name,
                    ..
                } => {
                    lifecycle.by_sequence.remove(&sequence);
                    lifecycle.commands.remove(&pid);
                    let key = ProcKey {
                        pid,
                        start_time: create_time,
                    };
                    self.catalog.set_name_if_missing(&key, &name);
                    // If polling already accounted for part of the usage, add only the remainder.
                    let accounted = self.previous.get(&key).map_or(0, |seen| seen.cycles);
                    let parent = self.catalog.get(&key).and_then(|meta| meta.parent);
                    let entry = groups
                        .entry((parent, display_name(&name).to_string()))
                        .or_insert((0, 0));
                    entry.0 += 1;
                    entry.1 += cycles.saturating_sub(accounted);
                }
            }
        }
        let churn = groups
            .into_iter()
            .map(|((parent, name), (count, cycles))| ChurnGroup {
                parent,
                name,
                count,
                cpu_percent: (cycles as f64 / capacity * 100.0) as f32,
            })
            .collect();
        (starts, churn)
    }
}

#[cfg(test)]
mod tests {
    use super::{Collector, Mode};
    use std::time::Duration;

    #[test]
    fn measures_own_cpu_load_and_system_values() {
        let mut collector = Collector::new().expect("Collector");
        if !collector.elevated {
            assert_eq!(collector.mode(), &Mode::Basic);
        }
        std::thread::sleep(Duration::from_millis(50));
        let _ = collector.tick().expect("Frame");

        // One thread spins for 500 ms, using roughly 100/N percent on N CPUs.
        let begin = std::time::Instant::now();
        while begin.elapsed() < Duration::from_millis(500) {
            std::hint::spin_loop();
        }
        let frame = collector.tick().expect("Frame");
        let own = std::process::id();
        let usage = frame
            .usage
            .iter()
            .find(|(key, _)| key.pid == own)
            .map(|(_, usage)| *usage)
            .expect("eigene Zeile");
        let expected = 100.0 / frame.system.logical_cpus as f32;
        assert!(
            usage.cpu_percent > expected * 0.5 && usage.cpu_percent < expected * 2.5,
            "{} gegen erwartet {expected}",
            usage.cpu_percent
        );
        assert!(frame.system.memory_total_bytes > 0);
        assert!(collector.live.len() > 3);
        assert!(
            frame.usage.len() < collector.live.len(),
            "ruhende Prozesse fehlen im Frame"
        );
    }
    /// Measures collector memory before and after a single working set trim, as in the background
    /// process (ADR 0002). The test takes about 30 seconds. Run it explicitly with
    /// `cargo test -p mon-collect --release measure_memory -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn measure_memory_before_and_after_trim() {
        use mon_platform_windows::{own_memory, stay_responsive, trim_working_set};
        let print = |stage: &str| {
            let memory = own_memory();
            let mb = |bytes: usize| bytes as f64 / 1_048_576.0;
            println!(
                "{stage:<14} zugesichert {:5.1} MB  Arbeitssatz {:5.1} MB  privat {:5.1} MB",
                mb(memory.commit),
                mb(memory.working_set),
                mb(memory.private_working_set)
            );
        };
        stay_responsive();
        let mut collector = Collector::new().expect("Collector");
        for _ in 0..10 {
            std::thread::sleep(Duration::from_secs(1));
            let _ = collector.tick();
        }
        print("vorher");
        assert!(trim_working_set());
        print("freigegeben");
        for round in 1..=20 {
            std::thread::sleep(Duration::from_secs(1));
            let _ = collector.tick();
            if round % 10 == 0 {
                print(&format!("nach {round} s"));
            }
        }
    }

    #[test]
    fn start_rate_counts_processes_nobody_saw() {
        use super::StartRate;
        use std::time::{Duration, Instant};
        let begin = Instant::now();
        let at = |seconds: u64| begin + Duration::from_secs(seconds);
        let mut rate = StartRate::default();
        assert_eq!(rate.update(Some(100), at(0)), 0.0);
        // 60 starts in two seconds, each advancing the sequence number by two.
        assert_eq!(rate.update(None, at(1)), 0.0);
        assert_eq!(rate.update(Some(220), at(2)), 30.0);
        // A poll with no new processes leaves the rate unchanged. Bursts can hide many starts.
        assert_eq!(rate.update(None, at(3)), 30.0);
        // The rate decays after a longer lull.
        assert!(rate.update(None, at(12)) < 1.0);
    }

    #[test]
    fn start_rate_does_not_dilute_a_burst_after_quiet() {
        use super::StartRate;
        use std::time::{Duration, Instant};
        let begin = Instant::now();
        let mut rate = StartRate::default();
        rate.update(Some(100), begin);
        // Ten quiet minutes followed by 180 starts in the last second.
        let value = rate.update(Some(460), begin + Duration::from_secs(600));
        assert!(value >= 20.0, "{value}");
    }
}
