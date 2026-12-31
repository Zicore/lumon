//! Collects one frame per second with processes, system counters, GPU data, probes and, in full
//! mode, kernel events.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mon_model::{ChurnGroup, Frame, Inherited, ProcKey, ProcMeta, ProcSample, ProcUsage};
use mon_platform_windows::etw::{self, ProcessEvent};
use mon_platform_windows::gpu::{Adapters, Nvml};
use mon_platform_windows::is_elevated;
use mon_platform_windows::net::NetSession;
use mon_platform_windows::probes::Probes;
use mon_platform_windows::procinfo::{self, Watched};
use mon_platform_windows::sampler::Sampler;
use mon_platform_windows::sensors::SensorFeed;
use mon_platform_windows::system::{GpuProcessReader, GpuReading, SystemReader, fixed_drives};

use crate::activity::is_active;
use crate::catalog::{Catalog, Details, display_name};

/// Time between the two readings that calibrate the cycle counter.
const CALIBRATION: Duration = Duration::from_millis(50);
const CALIBRATION_READS: usize = 8;
const FALLBACK_HZ: f64 = 4.0e9;
/// Ended processes followed upward from one whose parent is no longer listed.
const MAX_ENDED_PARENTS: usize = 8;
/// Kernel events about an exit can arrive this much later than the sample that missed the process.
const LATE_EVENTS: Duration = Duration::from_secs(10);
const GPU_MIN_INTERVAL: Duration = Duration::from_secs(2);
/// Observed process sequence number increment in basic mode (ADR 0002).
const SEQUENCE_STEP: f32 = 2.0;
const START_RATE_WINDOW: Duration = Duration::from_secs(3);

pub use crate::{Mode, data_dir};

/// Measures the frequency of the `CycleTime` counter. On x64 it advances with the processor's time
/// stamp counter. Reading that directly keeps other threads of this process and a busy machine out
/// of the result.
fn cycle_counter_hz() -> f64 {
    // The closest pair of readings is the least disturbed one.
    let read = || {
        (0..CALIBRATION_READS)
            .map(|_| {
                let at = Instant::now();
                let cycles = unsafe { core::arch::x86_64::_rdtsc() };
                (at.elapsed(), at, cycles)
            })
            .min_by_key(|(gap, ..)| *gap)
    };
    let Some((_, begin, first)) = read() else {
        return FALLBACK_HZ;
    };
    std::thread::sleep(CALIBRATION);
    let Some((_, end, last)) = read() else {
        return FALLBACK_HZ;
    };
    let hz = last.saturating_sub(first) as f64 / end.duration_since(begin).as_secs_f64();
    if hz > 1.0e8 { hz } else { FALLBACK_HZ }
}

#[derive(Default)]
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
}

/// What kernel events told about processes that may still be running.
#[derive(Default)]
struct Announced {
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
    announced: Announced,
    /// Per-process network bytes from a separate session in full mode only.
    net: Option<NetSession>,
    mode: Mode,
    cycle_hz: f64,
    previous: HashMap<ProcKey, Previous>,
    /// Keeps the final counters of running processes readable after they exit.
    watched: HashMap<ProcKey, Watched>,
    /// Cycles already counted for processes that have exited, until late events have arrived.
    settled: HashMap<ProcKey, (u64, Instant)>,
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
/// `cards` names the cards in system order.
fn start_gpu_thread(
    cards: Vec<String>,
    target: Arc<Mutex<GpuReading>>,
    stop: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let Some(mut reader) = GpuProcessReader::new(cards) else {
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
            let slice = Duration::from_millis(100);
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
        let sampler = Sampler::new();
        let cycle_hz = cycle_counter_hz();
        let reader = SystemReader::new()?;
        let elevated = is_elevated();

        let (lifecycle, mode) = if elevated {
            match etw::Session::start() {
                Ok((session, events)) => (Some(Lifecycle { events, session }), Mode::Full),
                Err(error) => (None, Mode::FullFailed(error)),
            }
        } else {
            (None, Mode::Basic)
        };

        let gpu_reading = Arc::new(Mutex::new(GpuReading::default()));
        let gpu_stop = Arc::new(AtomicBool::new(false));
        let adapters = Adapters::open();
        let gpu_thread = start_gpu_thread(
            adapters.keys(),
            Arc::clone(&gpu_reading),
            Arc::clone(&gpu_stop),
        );
        let mut collector = Self {
            sampler,
            reader,
            nvml: Nvml::open(),
            adapters,
            probes: Probes::start(probe_dirs()),
            // Without a process session, full mode and per-process network data are unavailable.
            net: if mode == Mode::Full {
                NetSession::start().ok()
            } else {
                None
            },
            lifecycle,
            announced: Announced::default(),
            mode,
            cycle_hz,
            previous: HashMap::new(),
            watched: HashMap::new(),
            settled: HashMap::new(),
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
    fn read_agent_directories(&mut self, keys: impl Iterator<Item = ProcKey>) {
        for key in keys {
            let Some(meta) = self.catalog.get(&key) else {
                continue;
            };
            if meta.directory.is_some()
                || crate::catalog::agent_name(&meta.name, meta.command.as_deref()).is_none()
                || !self.directory_checked.insert(key)
            {
                continue;
            }
            if let Some(directory) = procinfo::working_directory(key.pid) {
                self.catalog.set_directory(&key, directory);
            }
        }
        if self.directory_checked.len() > MAX_DIRECTORY_CHECKS {
            let live: HashSet<ProcKey> = self.samples.iter().map(|sample| sample.key).collect();
            self.directory_checked.retain(|key| live.contains(key));
        }
    }

    /// Finds the parents of new processes among those that have already exited. Windows keeps their
    /// data for as long as another process holds a handle. MSYS shells do so for every program they
    /// start through a short-lived copy of themselves, which no sample would ever catch.
    fn find_ended_parents(&mut self, added: &[ProcKey]) {
        for key in added {
            let mut child = *key;
            for _ in 0..MAX_ENDED_PARENTS {
                let Some(meta) = self.catalog.get(&child) else {
                    break;
                };
                if meta.parent.is_some() || meta.parent_pid == 0 {
                    break;
                }
                let session = meta.session;
                let Some(ended) = procinfo::retained(meta.parent_pid)
                    .filter(|ended| ended.key.start_time <= child.start_time)
                else {
                    break;
                };
                if !self.catalog.contains(&ended.key) {
                    self.catalog.insert(ProcMeta {
                        key: ended.key,
                        parent: self
                            .catalog
                            .parent_of(ended.parent_pid, ended.key.start_time)
                            .filter(|parent| *parent != ended.key),
                        parent_pid: ended.parent_pid,
                        name: ended.name,
                        session,
                        command: None,
                        directory: None,
                        inherited: Inherited::default(),
                    });
                }
                self.catalog.set_parent(&child, ended.key);
                child = ended.key;
            }
        }
    }

    /// Load of processes that exited since the last sample, from their final counters.
    fn settle_exits(
        &mut self,
        live: &HashSet<ProcKey>,
        capacity: f64,
    ) -> Vec<(ProcKey, ProcUsage)> {
        let now = Instant::now();
        self.settled
            .retain(|_, (_, at)| now.duration_since(*at) < LATE_EVENTS);
        let mut rows = Vec::new();
        for (key, before) in self
            .previous
            .iter()
            .filter(|(key, _)| !live.contains(key) && key.pid != 0)
        {
            let counted = self
                .settled
                .get(key)
                .map_or(before.cycles, |(cycles, _)| before.cycles.max(*cycles));
            let total = self
                .watched
                .remove(key)
                .and_then(|process| process.cycles())
                .unwrap_or(counted)
                .max(counted);
            self.settled.insert(*key, (total, now));
            let usage = ProcUsage {
                cpu_percent: ((total - counted) as f64 / capacity * 100.0) as f32,
                ..ProcUsage::default()
            };
            if is_active(&usage) {
                rows.push((*key, usage));
            }
        }
        self.watched.retain(|key, _| live.contains(key));
        rows
    }

    pub fn mode(&self) -> &Mode {
        &self.mode
    }

    /// Collects one frame at the caller's sampling interval.
    pub fn tick(&mut self) -> Result<Frame, String> {
        let interval = self.last_tick.elapsed().as_secs_f32().max(0.001);
        self.last_tick = Instant::now();

        self.sampler.sample(&mut self.samples)?;
        let added = self.catalog.observe(&self.samples, |key| Details {
            command: procinfo::command_line(key.pid),
            inherited: procinfo::inherited(key).unwrap_or_default(),
        });
        self.find_ended_parents(&added);
        for key in &added {
            if let Some(process) = Watched::open(*key) {
                self.watched.insert(*key, process);
            }
        }
        let sampled: Vec<ProcKey> = self.samples.iter().map(|sample| sample.key).collect();
        self.read_agent_directories(sampled.into_iter());

        let mut system = self.reader.read();
        system.probes = self.probes.read();
        system.sensors = self.sensors.read();

        let capacity = self.cycle_hz * f64::from(interval) * f64::from(system.logical_cpus.max(1));
        let mut usage_rows = Vec::with_capacity(128);
        let mut gpu_loads = Vec::new();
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
        let first_tick = self.known_live.is_empty();
        let unseen = Previous::default();
        for sample in &self.samples {
            live.insert(sample.key);
            live_keys.push(sample.key);
            ready_total += sample.ready_threads;
            let gpu = gpu_processes
                .get(&sample.key.pid)
                .copied()
                .unwrap_or_default();
            if system.gpus.len() > 1 && gpu.cards.iter().any(|load| *load > 0.0) {
                gpu_loads.push((sample.key, gpu.cards));
            }
            let traffic = net.get(&sample.key.pid).copied().unwrap_or_default();
            let net_received_per_s = traffic.received as f32 / interval;
            let net_sent_per_s = traffic.sent as f32 / interval;
            // A process missing from the last sample has used everything since then.
            let before = self
                .previous
                .get(&sample.key)
                .or((!first_tick).then_some(&unseen));
            let usage = match before {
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
        // They are no longer live, but their last moments belong to this interval.
        usage_rows.extend(self.settle_exits(&live, capacity));
        self.previous = previous;
        system.ready_threads = ready_total;

        let polled_rate = self.update_start_rate(&added);
        let seen_churn = if first_tick {
            Vec::new()
        } else {
            self.group_new_processes(&added)
        };
        self.known_live = live;
        self.live_usage = live_usage;
        self.live = live_keys;

        let churn;
        // Drain all events first. Start and detail events can arrive in either order.
        let events = self
            .lifecycle
            .as_ref()
            .map(|lifecycle| lifecycle.events.try_iter().collect::<Vec<_>>());
        if let Some(events) = events {
            let (starts, groups) = self.apply_events(events, capacity);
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
            gpu_loads,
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
    fn apply_events(&mut self, events: Vec<ProcessEvent>, capacity: f64) -> (u32, Vec<ChurnGroup>) {
        let announced = &mut self.announced;
        for event in &events {
            if let ProcessEvent::Command {
                pid,
                image,
                command,
                ..
            } = event
            {
                announced
                    .commands
                    .insert(*pid, (image.clone(), command.clone()));
            }
        }

        let mut starts = 0u32;
        let mut inserted = Vec::new();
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
                    announced.by_sequence.insert(sequence, key);
                    // Parents that started before the session have no known sequence number.
                    let parent = announced
                        .by_sequence
                        .get(&parent_sequence)
                        .copied()
                        .or_else(|| self.catalog.parent_of(parent_pid, create_time))
                        .filter(|parent| *parent != key);
                    if !self.catalog.contains(&key) {
                        let (name, command) = announced
                            .commands
                            .remove(&pid)
                            .unwrap_or_else(|| (String::new(), String::new()));
                        self.catalog.insert(ProcMeta {
                            key,
                            parent,
                            parent_pid,
                            name,
                            session,
                            command: (!command.is_empty()).then(|| crate::redact::redact(&command)),
                            directory: None,
                            // Short-lived processes may already be gone.
                            inherited: procinfo::inherited(key).unwrap_or_default(),
                        });
                        inserted.push(key);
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
                    announced.by_sequence.remove(&sequence);
                    announced.commands.remove(&pid);
                    let key = ProcKey {
                        pid,
                        start_time: create_time,
                    };
                    self.catalog.set_name_if_missing(&key, &name);
                    // If polling already accounted for part of the usage, add only the remainder.
                    let sampled = self.previous.get(&key).map_or(0, |seen| seen.cycles);
                    let settled = self.settled.get(&key).map_or(0, |(cycles, _)| *cycles);
                    let accounted = sampled.max(settled);
                    self.settled
                        .insert(key, (cycles.max(accounted), Instant::now()));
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
        self.find_ended_parents(&inserted);
        self.read_agent_directories(inserted.into_iter());
        (starts, churn)
    }
}

#[cfg(test)]
mod tests {
    use super::{Collector, Mode, Previous, ProcKey, ProcMeta, ProcessEvent, Watched, procinfo};
    use std::collections::HashSet;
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

    /// `cmd.exe` counting in a loop, without a window.
    fn busy_child() -> std::process::Child {
        use std::os::windows::process::CommandExt;
        std::process::Command::new("cmd.exe")
            .args(["/c", "for /L %i in (1,1,100000000) do @rem"])
            .creation_flags(0x0800_0000)
            .spawn()
            .expect("Kindprozess")
    }

    #[test]
    fn counts_the_first_and_last_moments_of_a_process() {
        let mut collector = Collector::new().expect("Collector");
        collector.tick().expect("Frame");
        let mut child = busy_child();
        let pid = child.id();
        let load = |frame: &mon_model::Frame| {
            frame
                .usage
                .iter()
                .find(|(key, _)| key.pid == pid)
                .map_or(0.0, |(_, usage)| usage.cpu_percent)
        };
        std::thread::sleep(Duration::from_millis(400));
        let first = load(&collector.tick().expect("Frame"));
        assert!(first > 0.1, "vor der ersten Messung: {first}");

        std::thread::sleep(Duration::from_millis(400));
        child.kill().expect("beenden");
        child.wait().expect("Ende");
        let last = load(&collector.tick().expect("Frame"));
        assert!(last > 0.1, "nach der letzten Messung: {last}");
        assert!(collector.live.iter().all(|key| key.pid != pid));
        // Everything is counted exactly once.
        assert_eq!(load(&collector.tick().expect("Frame")), 0.0);
    }

    /// Collector in full mode as far as its accounting goes. The tests supply the kernel events.
    fn with_events() -> Collector {
        let mut collector = Collector::new().expect("Collector");
        collector.lifecycle = None;
        collector.previous.clear();
        collector.watched.clear();
        collector
    }

    /// Beyond every PID Windows assigns.
    fn made_up(pid: u32, start_time: u64) -> ProcKey {
        ProcKey {
            pid: 0xF000_0000 + pid,
            start_time,
        }
    }

    fn stopped(key: ProcKey, cycles: u64) -> ProcessEvent {
        ProcessEvent::Stopped {
            pid: key.pid,
            sequence: 1,
            create_time: key.start_time,
            exit_time: key.start_time + 1,
            cycles,
            commit_peak: 0,
            hard_faults: 0,
            read_bytes: 0,
            write_bytes: 0,
            name: "job.exe".to_string(),
        }
    }

    /// With this capacity, one cycle is one percent.
    const CAPACITY: f64 = 100.0;

    /// Load of a tick from the rows of exited processes and from the events that arrive with it.
    /// `sampled` holds the cycles of processes the sample still saw.
    fn tick_loads(
        collector: &mut Collector,
        sampled: &[(ProcKey, u64)],
        events: Vec<ProcessEvent>,
    ) -> (f32, f32) {
        let live: HashSet<ProcKey> = sampled.iter().map(|(key, _)| *key).collect();
        let rows = collector.settle_exits(&live, CAPACITY);
        collector.previous = sampled
            .iter()
            .map(|(key, cycles)| {
                let previous = Previous {
                    cycles: *cycles,
                    ..Previous::default()
                };
                (*key, previous)
            })
            .collect();
        let (_, groups) = collector.apply_events(events, CAPACITY);
        (
            rows.iter().map(|(_, usage)| usage.cpu_percent).sum(),
            groups.iter().map(|group| group.cpu_percent).sum(),
        )
    }

    /// A real process that has ended, with its final cycles. Unlike those of a made-up process, its
    /// counters stay readable.
    fn ended_child(collector: &mut Collector) -> (ProcKey, u64) {
        let mut child = busy_child();
        let key = procinfo::retained(child.id()).expect("Kindprozess").key;
        let process = Watched::open(key).expect("Handle");
        std::thread::sleep(Duration::from_millis(100));
        child.kill().expect("beenden");
        child.wait().expect("Ende");
        let total = process.cycles().expect("Endstand");
        collector.watched.insert(key, process);
        (key, total)
    }

    #[test]
    fn an_exit_before_the_sample_counts_once() {
        let mut collector = with_events();
        let (watched, total) = ended_child(&mut collector);
        let unwatched = made_up(1, 10);
        for (key, cycles) in [(watched, total - 30), (unwatched, 40)] {
            let previous = Previous {
                cycles,
                ..Previous::default()
            };
            collector.previous.insert(key, previous);
        }
        let events = vec![stopped(watched, total), stopped(unwatched, 65)];
        // The sample settles the first process. Only the event knows the rest of the second.
        assert_eq!(tick_loads(&mut collector, &[], events), (30.0, 25.0));
        assert_eq!(tick_loads(&mut collector, &[], Vec::new()), (0.0, 0.0));
    }

    #[test]
    fn an_exit_after_the_sample_counts_once() {
        let mut collector = with_events();
        let (key, total) = ended_child(&mut collector);
        // The sample still saw the process. Its exit arrives with the events of the same tick.
        let events = vec![stopped(key, total)];
        let loads = tick_loads(&mut collector, &[(key, total - 20)], events);
        assert_eq!(loads, (0.0, 20.0));
        // The next sample misses the process and must not count those cycles again.
        assert_eq!(tick_loads(&mut collector, &[], Vec::new()), (0.0, 0.0));
    }

    #[test]
    fn a_late_exit_event_counts_only_what_is_open() {
        let mut collector = with_events();
        let key = made_up(1, 10);
        tick_loads(&mut collector, &[(key, 70)], Vec::new());
        assert_eq!(tick_loads(&mut collector, &[], Vec::new()), (0.0, 0.0));
        assert_eq!(tick_loads(&mut collector, &[], Vec::new()), (0.0, 0.0));
        let late = |cycles| vec![stopped(key, cycles)];
        assert_eq!(tick_loads(&mut collector, &[], late(75)), (0.0, 5.0));
        assert_eq!(tick_loads(&mut collector, &[], late(75)), (0.0, 0.0));
    }

    /// Kernel events name parents by a sequence number that is unknown for programs from before the
    /// capture.
    #[test]
    fn events_find_parents_from_before_the_capture() {
        let mut collector = with_events();
        let parent = made_up(1, 10);
        collector.catalog.insert(ProcMeta {
            key: parent,
            parent: None,
            parent_pid: 0,
            name: "shell.exe".to_string(),
            session: 1,
            command: None,
            directory: None,
            inherited: Default::default(),
        });
        let started =
            |key: ProcKey, sequence, parent: ProcKey, parent_sequence| ProcessEvent::Started {
                pid: key.pid,
                sequence,
                create_time: key.start_time,
                parent_pid: parent.pid,
                parent_sequence,
                session: 1,
            };
        let (child, grandchild) = (made_up(2, 20), made_up(3, 30));
        // Started before the only process known under this PID, so that one took it over.
        let stranger = made_up(4, 5);
        let events = vec![
            started(child, 101, parent, 7),
            started(grandchild, 102, child, 101),
            started(stranger, 103, parent, 8),
            stopped(child, 12),
        ];
        let (starts, groups) = collector.apply_events(events, CAPACITY);
        let parent_of = |key: ProcKey| collector.catalog.get(&key).expect("Eintrag").parent;
        assert_eq!(starts, 3);
        assert_eq!(parent_of(child), Some(parent));
        assert_eq!(parent_of(grandchild), Some(child));
        assert_eq!(parent_of(stranger), None);
        assert_eq!(groups.len(), 1);
        assert_eq!(
            (groups[0].parent, groups[0].cpu_percent),
            (Some(parent), 12.0)
        );
    }

    #[test]
    fn finds_a_parent_that_ended_before_the_first_sample() {
        use std::os::windows::process::CommandExt;
        let mut parent = std::process::Command::new("cmd.exe")
            .args(["/c", "start /b ping -n 5 127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .creation_flags(0x0800_0000)
            .spawn()
            .expect("Kindprozess");
        parent.wait().expect("Ende");
        // `parent` keeps a handle, as MSYS shells do for the programs they start.
        let collector = Collector::new().expect("Collector");
        let ping = collector
            .catalog
            .iter()
            .find(|meta| meta.parent_pid == parent.id())
            .expect("ping");
        let found = ping.parent.expect("beendeter Elternprozess");
        assert!(!collector.live.contains(&found));
        let found = collector.catalog.get(&found).expect("Angaben");
        assert_eq!(found.name.to_lowercase(), "cmd.exe");
        assert_eq!(found.parent.map(|key| key.pid), Some(std::process::id()));
    }

    #[test]
    fn calibration_ignores_other_threads() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let quiet = super::cycle_counter_hz();
        let stop = AtomicBool::new(false);
        let loaded = std::thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    while !stop.load(Ordering::Relaxed) {
                        std::hint::spin_loop();
                    }
                });
            }
            let loaded = super::cycle_counter_hz();
            stop.store(true, Ordering::Relaxed);
            loaded
        });
        assert!((loaded / quiet - 1.0).abs() < 0.01, "{quiet} {loaded}");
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
