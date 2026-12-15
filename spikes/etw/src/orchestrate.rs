//! Run scenarios and compare observed events with the PIDs recorded by the generator.

use std::collections::HashMap;
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
use windows_sys::Win32::Security::{
    GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, GetProcessTimes, OpenProcessToken,
};
use windows_sys::Win32::System::WindowsProgramming::{QueryProcessCycleTime, QueryThreadCycleTime};

use crate::collector::Collector;
use crate::monitor::{self, Monitor};
use crate::own::{self, FLOOD_SESSION_NAME, SESSION_NAME, Source};
use crate::storm::Load;
use crate::{bench, ferris, hog, storm};

const STORM_DURATION: Duration = Duration::from_secs(10);
/// Allow buffers to drain. FlushTimer is one second.
const SETTLE: Duration = Duration::from_millis(2_500);
const CONSUMER_TIMEOUT: Duration = Duration::from_secs(30);
const NOOP_NAME: &str = "spike-noop-with-a-long-image-name.exe";
const MS_100NS: f64 = 10_000.0;
const CALIBRATION: Duration = Duration::from_millis(200);
const POLLING_INTERVAL_MS: f64 = 1_000.0;
/// Stop filling memory when this many GiB remain available.
const MEMORY_FLOOR_GIB: &str = "2";
/// Allow time for ramp-up, the process burst and a margin before the generator exits.
const MEMORY_HOG_SECONDS: &str = "60";
const DISK_HOG_SECONDS: &str = "45";
const HOG_READY_TIMEOUT: Duration = Duration::from_secs(45);
/// Give paged-out programs time to recover after memory pressure.
const RECOVERY: Duration = Duration::from_secs(15);
const BENCH_ROUNDS: usize = 5;

#[derive(Clone, Copy, PartialEq)]
enum Backend {
    OwnSystem,
    OwnSystemShared,
    OwnKernelProcess,
    OwnKernelProcessShared,
    OwnSystemCswitch,
    OwnSystemCswitchShared,
    OwnSystemCswitchSlow,
    OwnCombined,
    FerrisSystem,
    FerrisKernelProcess,
}

const ALL_BACKENDS: [Backend; 10] = [
    Backend::OwnSystem,
    Backend::OwnSystemShared,
    Backend::OwnKernelProcess,
    Backend::OwnKernelProcessShared,
    Backend::OwnSystemCswitch,
    Backend::OwnSystemCswitchShared,
    Backend::OwnSystemCswitchSlow,
    Backend::OwnCombined,
    Backend::FerrisSystem,
    Backend::FerrisKernelProcess,
];

impl Backend {
    fn id(self) -> &'static str {
        match self {
            Backend::OwnSystem => "own-system",
            Backend::OwnSystemShared => "own-system-shared",
            Backend::OwnKernelProcess => "own-kernel-process",
            Backend::OwnKernelProcessShared => "own-kernel-process-shared",
            Backend::OwnSystemCswitch => "own-system-cswitch",
            Backend::OwnSystemCswitchShared => "own-system-cswitch-shared",
            Backend::OwnSystemCswitchSlow => "own-system-cswitch-slow",
            Backend::OwnCombined => "own-combined",
            Backend::FerrisSystem => "ferris-system",
            Backend::FerrisKernelProcess => "ferris-kernel-process",
        }
    }

    fn parse(id: &str) -> Option<Self> {
        ALL_BACKENDS.into_iter().find(|backend| backend.id() == id)
    }
}

pub fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args.as_slice() {
        ["run", "--suite", suite, "--out", out] => run_suite(suite, Path::new(out)),
        ["consume", backend, parent, out, session] => {
            own::use_session(session);
            consume(backend, parent, Path::new(out))
        }
        ["hog-memory", dir, seconds, floor_gib] => hog::memory(
            Path::new(dir),
            seconds.parse().map_err(|_| "seconds").unwrap_or(10),
            floor_gib.parse().map_err(|_| "memory floor").unwrap_or(8),
        ),
        ["hog-disk", dir, seconds] => hog::disk(
            Path::new(dir),
            seconds.parse().map_err(|_| "seconds").unwrap_or(10),
        ),
        _ => Err(
            "Usage: spike-etw run --suite <full|smoke|safe|second|disk|memory> --out <file>"
                .to_string(),
        ),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn elevated() -> bool {
    let mut token: HANDLE = std::ptr::null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return false;
    }
    let mut info = TOKEN_ELEVATION { TokenIsElevated: 0 };
    let mut written = 0;
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            (&raw mut info).cast(),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut written,
        )
    };
    unsafe { CloseHandle(token) };
    ok != 0 && info.TokenIsElevated != 0
}

fn filetime_100ns(time: FILETIME) -> u64 {
    (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)
}

/// Measure the cycle counter frequency with a short calibration loop on this thread.
fn cycle_counter_hz() -> f64 {
    let thread = unsafe { GetCurrentThread() };
    let mut before = 0;
    unsafe { QueryThreadCycleTime(thread, &mut before) };
    let begin = Instant::now();
    while begin.elapsed() < CALIBRATION {
        std::hint::spin_loop();
    }
    let mut after = 0;
    unsafe { QueryThreadCycleTime(thread, &mut after) };
    (after - before) as f64 / begin.elapsed().as_secs_f64()
}

/// Return CPU time in ticks, cycles, peak working set and page faults for this process.
///
/// The 15.6 ms ticks of `GetProcessTimes` can miss brief activity that cycles capture.
fn own_usage() -> (f64, u64, usize, u32) {
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    let process = unsafe { GetCurrentProcess() };
    unsafe { GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) };
    let tick_ms = (filetime_100ns(kernel) + filetime_100ns(user)) as f64 / MS_100NS;

    let mut cycles = 0;
    unsafe { QueryProcessCycleTime(process, &mut cycles) };

    let mut memory: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    memory.cb = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    unsafe { GetProcessMemoryInfo(process, &mut memory, memory.cb) };
    (
        tick_ms,
        cycles,
        memory.PeakWorkingSetSize,
        memory.PageFaultCount,
    )
}

enum Running {
    Own(own::Session),
    Ferris(Box<ferris::Session>),
}

fn consume(backend: &str, parent: &str, out: &Path) -> Result<(), String> {
    let backend = Backend::parse(backend).ok_or("Unknown backend")?;
    let parent: u32 = parent.parse().map_err(|_| "Invalid parent PID")?;
    let begin = Instant::now();

    let session = match backend {
        Backend::OwnSystem => own::Session::start(Source::System, true, parent).map(Running::Own),
        Backend::OwnSystemShared => {
            own::Session::start(Source::System, false, parent).map(Running::Own)
        }
        Backend::OwnSystemCswitch => {
            own::Session::start(Source::SystemCswitch, true, parent).map(Running::Own)
        }
        Backend::OwnSystemCswitchShared => {
            own::Session::start(Source::SystemCswitch, false, parent).map(Running::Own)
        }
        Backend::OwnSystemCswitchSlow => {
            own::Session::start(Source::SystemCswitchSlow, false, parent).map(Running::Own)
        }
        Backend::OwnCombined => {
            own::Session::start(Source::Combined, false, parent).map(Running::Own)
        }
        Backend::OwnKernelProcess => {
            own::Session::start(Source::KernelProcess, true, parent).map(Running::Own)
        }
        Backend::OwnKernelProcessShared => {
            own::Session::start(Source::KernelProcess, false, parent).map(Running::Own)
        }
        Backend::FerrisSystem => {
            ferris::Session::start_kernel(parent).map(|session| Running::Ferris(Box::new(session)))
        }
        Backend::FerrisKernelProcess => {
            ferris::Session::start_user(parent).map(|session| Running::Ferris(Box::new(session)))
        }
    };
    let session = match session {
        Ok(session) => session,
        Err(error) => {
            println!("error {error}");
            return Ok(());
        }
    };
    println!("ready");
    std::io::stdout()
        .flush()
        .map_err(|error| error.to_string())?;

    let mut line = String::new();
    std::io::stdin()
        .read_line(&mut line)
        .map_err(|error| error.to_string())?;

    let stats = own::query_stats().map_err(|code| format!("Query={code}"))?;
    let collector: Box<Collector> = match session {
        Running::Own(session) => session.stop()?,
        Running::Ferris(session) => Box::new(session.stop()?),
    };
    let elapsed_ms = begin.elapsed().as_secs_f64() * 1000.0;
    let (tick_ms, cycles, peak_working_set, page_faults) = own_usage();
    // Calibrate after reading the counters to exclude the loop itself.
    let cycle_hz = cycle_counter_hz();
    let cpu_ms = cycles as f64 / cycle_hz * 1000.0;

    let mut text = format!(
        "summary {} {} {} {} {} {} {} {} {cpu_ms:.2} {elapsed_ms:.1} {tick_ms:.1} {cycle_hz:.0} {} {page_faults}\n",
        collector.total_events,
        collector.parse_errors,
        stats.events_lost,
        stats.log_buffers_lost,
        stats.realtime_buffers_lost,
        peak_working_set,
        collector.max_cmdline,
        collector.token_hits,
        collector.child_cycles,
    );
    collector.serialize(&mut text);
    fs::write(out, text).map_err(|error| error.to_string())
}

#[derive(Default)]
struct Row {
    backend: String,
    rate: String,
    error: Option<String>,
    spawned: usize,
    spawn_errors: usize,
    achieved_rate: f64,
    starts: usize,
    ends: usize,
    missing_starts: usize,
    missing_ends: usize,
    total_events: u64,
    parse_errors: u64,
    events_lost: u64,
    log_buffers_lost: u64,
    realtime_buffers_lost: u64,
    cpu_ms: f64,
    tick_ms: f64,
    cycle_ghz: f64,
    child_cycles: u64,
    elapsed_ms: f64,
    peak_mb: f64,
    max_cmdline: usize,
    token_hits: u64,
    latency_p50: f64,
    latency_p95: f64,
    latency_max: f64,
    lifetime_p50: f64,
    lifetime_p95: f64,
    under_50ms: f64,
    polling_share: f64,
    page_faults: u64,
    system: String,
    flood_events: u64,
    flood_events_lost: u64,
    flood_buffers_lost: u64,
    notes: Vec<String>,
}

fn percentile(sorted: &[f64], share: f64) -> f64 {
    if sorted.is_empty() {
        return f64::NAN;
    }
    let index = ((sorted.len() - 1) as f64 * share).round() as usize;
    sorted[index]
}

fn missing(truth: &HashMap<u32, usize>, seen: &HashMap<u32, usize>) -> usize {
    truth
        .iter()
        .map(|(pid, count)| count.saturating_sub(*seen.get(pid).unwrap_or(&0)))
        .sum()
}

/// Keep all logical CPUs busy at normal priority until `stop` is set.
fn burn_all_cpus(stop: &Arc<AtomicBool>) -> Vec<std::thread::JoinHandle<()>> {
    let cpus = std::thread::available_parallelism().map_or(1, usize::from);
    (0..cpus)
        .map(|_| {
            let stop = Arc::clone(stop);
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    std::hint::spin_loop();
                }
            })
        })
        .collect()
}

#[derive(Clone, Copy, PartialEq)]
enum Pressure {
    None,
    Cpu,
    Disk(Volume),
    Memory,
    MemoryAndDisk(Volume),
}

#[derive(Clone, Copy, PartialEq)]
enum Volume {
    /// Volume containing Windows and the page file.
    System,
    /// Volume that child executables load from.
    Project,
}

#[derive(Clone, Copy)]
struct Scenario {
    backend: Backend,
    load: Load,
    label: &'static str,
    pressure: Pressure,
    /// Run a second session with an overloaded consumer alongside this one.
    flood: bool,
}

fn scenario(backend: Backend, load: Load, label: &'static str) -> Scenario {
    Scenario {
        backend,
        load,
        label,
        pressure: Pressure::None,
        flood: false,
    }
}

/// Terminate all processes in the job when the orchestrator exits, even after a crash.
struct Job(HANDLE);

impl Job {
    fn new() -> Result<Self, String> {
        let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if job.is_null() {
            return Err("Could not create job".to_string());
        }
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok = unsafe {
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if ok == 0 {
            return Err("Could not set job limit".to_string());
        }
        Ok(Self(job))
    }

    fn adopt(&self, child: &Child) -> Result<(), String> {
        let ok = unsafe { AssignProcessToJobObject(self.0, child.as_raw_handle()) };
        if ok == 0 {
            return Err(format!("Job: {}", std::io::Error::last_os_error()));
        }
        Ok(())
    }
}

/// Start a load generator and wait for it to reach the target load.
fn start_hog(exe: &Path, job: &Job, args: &[&str]) -> Result<Child, String> {
    let mut child = Command::new(exe)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| error.to_string())?;
    job.adopt(&child)?;

    let stdout = child.stdout.take().expect("stdout");
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = BufReader::new(stdout).read_line(&mut line);
        let _ = sender.send(line);
    });
    match receiver.recv_timeout(HOG_READY_TIMEOUT) {
        Ok(line) if line.trim() == "ready" => Ok(child),
        Ok(line) => {
            let _ = child.kill();
            let _ = child.wait();
            Err(format!("Load generator: {}", line.trim()))
        }
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            Err("Load generator not ready".to_string())
        }
    }
}

fn volume_dir(exe: &Path, volume: Volume) -> PathBuf {
    match volume {
        Volume::System => env::temp_dir(),
        Volume::Project => exe.parent().map(Path::to_path_buf).unwrap_or_default(),
    }
}

fn start_pressure(exe: &Path, job: &Job, pressure: Pressure) -> Result<Vec<Child>, String> {
    let project = volume_dir(exe, Volume::Project);
    let memory = |hogs: &mut Vec<Child>| -> Result<(), String> {
        hogs.push(start_hog(
            exe,
            job,
            &[
                "hog-memory",
                &project.to_string_lossy(),
                MEMORY_HOG_SECONDS,
                MEMORY_FLOOR_GIB,
            ],
        )?);
        Ok(())
    };
    let disk = |hogs: &mut Vec<Child>, volume: Volume| -> Result<(), String> {
        let dir = volume_dir(exe, volume);
        hogs.push(start_hog(
            exe,
            job,
            &["hog-disk", &dir.to_string_lossy(), DISK_HOG_SECONDS],
        )?);
        Ok(())
    };

    let mut hogs = Vec::new();
    let result = match pressure {
        Pressure::None | Pressure::Cpu => Ok(()),
        Pressure::Disk(volume) => disk(&mut hogs, volume),
        Pressure::Memory => memory(&mut hogs),
        Pressure::MemoryAndDisk(volume) => memory(&mut hogs).and_then(|()| disk(&mut hogs, volume)),
    };
    if let Err(error) = result {
        stop_hogs(hogs);
        return Err(error);
    }
    Ok(hogs)
}

fn stop_hogs(hogs: Vec<Child>) {
    for mut hog in hogs {
        let _ = hog.kill();
        let _ = hog.wait();
    }
}

struct Consumer {
    child: Child,
    out: PathBuf,
}

fn start_consumer(exe: &Path, backend: Backend, session: &str) -> Result<Consumer, String> {
    let out = exe.with_file_name(format!("spike-result-{}-{session}.txt", std::process::id()));
    let _ = fs::remove_file(&out);
    let mut child = Command::new(exe)
        .args([
            "consume",
            backend.id(),
            &std::process::id().to_string(),
            &out.to_string_lossy(),
            session,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|error| error.to_string())?;

    let mut stdout = BufReader::new(child.stdout.take().expect("stdout"));
    let mut line = String::new();
    let _ = stdout.read_line(&mut line);
    if line.trim() != "ready" {
        let _ = child.wait();
        return Err(line.trim().to_string());
    }
    Ok(Consumer { child, out })
}

fn stop_consumer(mut consumer: Consumer, session: &str) -> Result<String, String> {
    let mut stdin = consumer.child.stdin.take().expect("stdin");
    let _ = stdin.write_all(b"stop\n");
    drop(stdin);

    let deadline = Instant::now() + CONSUMER_TIMEOUT;
    loop {
        match consumer.child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(100));
            }
            _ => {
                let _ = consumer.child.kill();
                let _ = consumer.child.wait();
                let _ = own::stop_session(session);
                return Err("Consumer timed out".to_string());
            }
        }
    }
    let text = fs::read_to_string(&consumer.out).map_err(|error| format!("Result: {error}"))?;
    let _ = fs::remove_file(&consumer.out);
    Ok(text)
}

/// Return event count, lost events and lost buffers for the overloaded session.
fn flood_summary(text: &str) -> (u64, u64, u64) {
    let fields: Vec<u64> = text
        .lines()
        .next()
        .unwrap_or_default()
        .split(' ')
        .skip(1)
        .map(|field| field.parse().unwrap_or(0))
        .collect();
    let at = |index: usize| fields.get(index).copied().unwrap_or(0);
    (at(0), at(2), at(3) + at(4))
}

fn run_scenario(exe: &Path, noop: &Path, job: &Job, plan: Scenario) -> Row {
    let mut row = Row {
        backend: plan.backend.id().to_string(),
        rate: plan.label.to_string(),
        system: monitor::empty_columns(),
        ..Row::default()
    };

    for session in [SESSION_NAME, FLOOD_SESSION_NAME] {
        if let Err(code) = own::stop_session(session) {
            row.error = Some(format!("Initial stop={code}"));
            return row;
        }
    }

    let flood = if plan.flood {
        match start_consumer(exe, Backend::OwnSystemCswitchSlow, FLOOD_SESSION_NAME) {
            Ok(consumer) => Some(consumer),
            Err(error) => {
                row.error = Some(format!("Flood: {error}"));
                return row;
            }
        }
    } else {
        None
    };

    let consumer = match start_consumer(exe, plan.backend, SESSION_NAME) {
        Ok(consumer) => consumer,
        Err(error) => {
            row.error = Some(error);
            if let Some(flood) = flood {
                let _ = stop_consumer(flood, FLOOD_SESSION_NAME);
            }
            return row;
        }
    };

    // Let the initial rundown events subside.
    std::thread::sleep(Duration::from_secs(1));

    let hogs = match start_pressure(exe, job, plan.pressure) {
        Ok(hogs) => hogs,
        Err(error) => {
            row.error = Some(error);
            let _ = stop_consumer(consumer, SESSION_NAME);
            if let Some(flood) = flood {
                let _ = stop_consumer(flood, FLOOD_SESSION_NAME);
            }
            return row;
        }
    };

    let stop_burn = Arc::new(AtomicBool::new(false));
    let burners = if plan.pressure == Pressure::Cpu {
        burn_all_cpus(&stop_burn)
    } else {
        Vec::new()
    };
    let probe = Monitor::start();
    let outcome = storm::run(noop, plan.load, STORM_DURATION);
    row.system = probe.finish();
    stop_burn.store(true, Ordering::Relaxed);
    for burner in burners {
        let _ = burner.join();
    }
    stop_hogs(hogs);
    std::thread::sleep(SETTLE);

    match stop_consumer(consumer, SESSION_NAME) {
        Ok(text) => evaluate(&mut row, &text, &outcome),
        Err(error) => row.error = Some(error),
    }
    if let Some(flood) = flood {
        match stop_consumer(flood, FLOOD_SESSION_NAME) {
            Ok(text) => {
                let (events, lost, buffers) = flood_summary(&text);
                row.flood_events = events;
                row.flood_events_lost = lost;
                row.flood_buffers_lost = buffers;
            }
            Err(error) => row.error = Some(format!("Flood: {error}")),
        }
    }
    row
}

fn evaluate(row: &mut Row, text: &str, outcome: &storm::Outcome) {
    let mut truth: HashMap<u32, usize> = HashMap::new();
    for pid in &outcome.pids {
        *truth.entry(*pid).or_default() += 1;
    }
    row.spawned = outcome.pids.len();
    row.spawn_errors = outcome.spawn_errors;
    row.achieved_rate = outcome.pids.len() as f64 / outcome.elapsed.as_secs_f64();

    let mut starts: Vec<(u32, i64)> = Vec::new();
    let mut ends: Vec<(u32, i64)> = Vec::new();
    let mut latencies = Vec::new();
    let mut seen_starts: HashMap<u32, usize> = HashMap::new();
    let mut seen_ends: HashMap<u32, usize> = HashMap::new();

    for line in text.lines() {
        let mut parts = line.split(' ');
        match parts.next() {
            Some("summary") => {
                let fields: Vec<&str> = parts.collect();
                let number = |index: usize| fields[index].parse::<f64>().unwrap_or(f64::NAN);
                row.total_events = number(0) as u64;
                row.parse_errors = number(1) as u64;
                row.events_lost = number(2) as u64;
                row.log_buffers_lost = number(3) as u64;
                row.realtime_buffers_lost = number(4) as u64;
                row.peak_mb = number(5) / (1024.0 * 1024.0);
                row.max_cmdline = number(6) as usize;
                row.token_hits = number(7) as u64;
                row.cpu_ms = number(8);
                row.elapsed_ms = number(9);
                row.tick_ms = number(10);
                row.cycle_ghz = number(11) / 1e9;
                row.child_cycles = number(12) as u64;
                row.page_faults = number(13) as u64;
            }
            Some(kind @ ("S" | "E")) => {
                let fields: Vec<&str> = parts.collect();
                let pid: u32 = fields[0].parse().unwrap_or(0);
                let timestamp: i64 = fields[1].parse().unwrap_or(0);
                let latency: i64 = fields[2].parse().unwrap_or(0);
                if kind == "S" {
                    starts.push((pid, timestamp));
                    *seen_starts.entry(pid).or_default() += 1;
                    latencies.push(latency as f64 / MS_100NS);
                } else {
                    ends.push((pid, timestamp));
                    *seen_ends.entry(pid).or_default() += 1;
                }
            }
            Some("N") => row.notes.push(line[2..].to_string()),
            _ => {}
        }
    }

    row.starts = starts.len();
    row.ends = ends.len();
    row.missing_starts = missing(&truth, &seen_starts);
    row.missing_ends = missing(&truth, &seen_ends);

    latencies.sort_by(f64::total_cmp);
    row.latency_p50 = percentile(&latencies, 0.50);
    row.latency_p95 = percentile(&latencies, 0.95);
    row.latency_max = latencies.last().copied().unwrap_or(f64::NAN);

    // Pair kernel timestamps for the same PID in chronological order to calculate lifetimes.
    starts.sort_by_key(|&(_, timestamp)| timestamp);
    ends.sort_by_key(|&(_, timestamp)| timestamp);
    let mut open: HashMap<u32, Vec<i64>> = HashMap::new();
    for (pid, timestamp) in &starts {
        open.entry(*pid).or_default().push(*timestamp);
    }
    for list in open.values_mut() {
        list.reverse();
    }
    let mut lifetimes = Vec::new();
    for (pid, end) in &ends {
        if let Some(start) = open.get_mut(pid).and_then(Vec::pop) {
            lifetimes.push((end - start) as f64 / MS_100NS);
        }
    }
    lifetimes.sort_by(f64::total_cmp);
    row.lifetime_p50 = percentile(&lifetimes, 0.50);
    row.lifetime_p95 = percentile(&lifetimes, 0.95);
    if !lifetimes.is_empty() {
        let under = lifetimes.iter().filter(|&&value| value < 50.0).count();
        row.under_50ms = under as f64 / lifetimes.len() as f64 * 100.0;
        // Estimate sampling probability as lifetime divided by interval. This avoids
        // phase bias when both sampling and process launches occur at regular intervals.
        let hit: f64 = lifetimes
            .iter()
            .map(|lifetime| (lifetime / POLLING_INTERVAL_MS).min(1.0))
            .sum();
        row.polling_share = hit / lifetimes.len() as f64 * 100.0;
    }
}

const HEADER: &str = "backend\trate\terror\tspawned\tspawn_errors\tachieved/s\tstarts\tends\tmissing_starts\tmissing_ends\ttotal_events\tevents/s\tparse_errors\tevents_lost\tlog_buffers_lost\trt_buffers_lost\tcpu_ms\ttick_ms\tcycle_ghz\tchild_cycles\telapsed_ms\tcpu%core\tus/event\tpeak_mb\tmax_cmdline\ttoken_hits\tlat_p50_ms\tlat_p95_ms\tlat_max_ms\tlife_p50_ms\tlife_p95_ms\tunder50ms%\tpolling1hz%\tpage_faults\tflood_events\tflood_events_lost\tflood_buffers_lost";

fn format_row(row: &Row) -> String {
    let cpu_percent = row.cpu_ms / row.elapsed_ms * 100.0;
    let per_event = row.cpu_ms * 1000.0 / row.total_events as f64;
    let events_per_second = row.total_events as f64 / (row.elapsed_ms / 1000.0);
    format!(
        "{}\t{}\t{}\t{}\t{}\t{:.1}\t{}\t{}\t{}\t{}\t{}\t{:.0}\t{}\t{}\t{}\t{}\t{:.2}\t{:.1}\t{:.2}\t{}\t{:.0}\t{:.3}\t{:.3}\t{:.1}\t{}\t{}\t{:.0}\t{:.0}\t{:.0}\t{:.1}\t{:.1}\t{:.1}\t{:.1}\t{}\t{}\t{}\t{}{}",
        row.backend,
        row.rate,
        row.error.as_deref().unwrap_or("-"),
        row.spawned,
        row.spawn_errors,
        row.achieved_rate,
        row.starts,
        row.ends,
        row.missing_starts,
        row.missing_ends,
        row.total_events,
        events_per_second,
        row.parse_errors,
        row.events_lost,
        row.log_buffers_lost,
        row.realtime_buffers_lost,
        row.cpu_ms,
        row.tick_ms,
        row.cycle_ghz,
        row.child_cycles,
        row.elapsed_ms,
        cpu_percent,
        per_event,
        row.peak_mb,
        row.max_cmdline,
        row.token_hits,
        row.latency_p50,
        row.latency_p95,
        row.latency_max,
        row.lifetime_p50,
        row.lifetime_p95,
        row.under_50ms,
        row.polling_share,
        row.page_faults,
        row.flood_events,
        row.flood_events_lost,
        row.flood_buffers_lost,
        row.system,
    )
}

fn full_suite() -> Vec<Scenario> {
    let max = Load::Unlimited { workers: 8 };
    let mut plans = Vec::new();
    for backend in [
        Backend::OwnSystem,
        Backend::OwnSystemShared,
        Backend::OwnKernelProcess,
        Backend::OwnKernelProcessShared,
    ] {
        plans.push(scenario(backend, Load::Idle, "Idle"));
        plans.push(scenario(backend, Load::Paced(50), "50/s"));
        plans.push(scenario(backend, Load::Paced(200), "200/s"));
        plans.push(scenario(backend, max, "Maximum"));
    }
    for backend in [Backend::FerrisSystem, Backend::FerrisKernelProcess] {
        plans.push(scenario(backend, Load::Idle, "Idle"));
        plans.push(scenario(backend, Load::Paced(200), "200/s"));
        plans.push(scenario(backend, max, "Maximum"));
    }
    for backend in [Backend::OwnSystemCswitch, Backend::OwnSystemCswitchShared] {
        plans.push(scenario(backend, Load::Idle, "Idle"));
        plans.push(scenario(backend, Load::Paced(200), "200/s"));
    }
    for backend in [
        Backend::OwnSystemShared,
        Backend::OwnKernelProcessShared,
        Backend::OwnSystemCswitch,
        Backend::OwnSystemCswitchShared,
    ] {
        plans.push(Scenario {
            pressure: Pressure::Cpu,
            ..scenario(backend, Load::Paced(200), "200/s+CPU load")
        });
    }
    plans
}

/// Control runs, higher rates and session comparisons can produce noticeable load.
fn safe_suite() -> Vec<Scenario> {
    let turbo = Load::Unlimited { workers: 32 };
    let mut plans = Vec::new();
    for _ in 0..3 {
        plans.push(scenario(Backend::OwnKernelProcessShared, turbo, "Turbo"));
        plans.push(scenario(Backend::OwnSystemShared, turbo, "Turbo"));
    }
    // Verify that overload produces measurable losses before trusting zero counts.
    for _ in 0..2 {
        plans.push(scenario(
            Backend::OwnSystemCswitchSlow,
            Load::Paced(200),
            "200/s control",
        ));
    }
    for _ in 0..2 {
        plans.push(scenario(Backend::OwnCombined, Load::Paced(200), "200/s"));
    }
    plans
}

/// Check whether overflow in a secondary session disrupts the lifecycle session.
fn isolation_suite() -> Vec<Scenario> {
    let mut plans = Vec::new();
    for backend in [Backend::OwnCombined, Backend::OwnKernelProcessShared] {
        for _ in 0..2 {
            plans.push(Scenario {
                flood: true,
                ..scenario(backend, Load::Paced(200), "200/s alongside flood")
            });
        }
    }
    plans
}

fn disk_suite() -> Vec<Scenario> {
    let mut plans = Vec::new();
    for (volume, label) in [
        (Volume::Project, "200/s+Disk D:"),
        (Volume::System, "200/s+Disk C:"),
    ] {
        for backend in [Backend::OwnKernelProcessShared, Backend::OwnCombined] {
            for _ in 0..2 {
                plans.push(Scenario {
                    pressure: Pressure::Disk(volume),
                    ..scenario(backend, Load::Paced(200), label)
                });
            }
        }
    }
    plans
}

fn memory_suite() -> Vec<Scenario> {
    let paced = Load::Paced(200);
    let mut plans = Vec::new();
    for backend in [Backend::OwnKernelProcessShared, Backend::OwnCombined] {
        for _ in 0..2 {
            plans.push(Scenario {
                pressure: Pressure::Memory,
                ..scenario(backend, paced, "200/s+Memory")
            });
        }
        plans.push(Scenario {
            pressure: Pressure::MemoryAndDisk(Volume::System),
            ..scenario(backend, paced, "200/s+Memory+Disk C:")
        });
    }
    plans
}

/// Alternate the same workload with and without tracing to spread background load across runs.
fn run_bench(exe: &Path, noop: &Path, report: &mut String) -> Result<(), String> {
    let configs: [(&str, Option<Backend>); 5] = [
        ("none", None),
        ("kernel-process", Some(Backend::OwnKernelProcessShared)),
        ("system", Some(Backend::OwnSystemShared)),
        ("cswitch-per-cpu", Some(Backend::OwnSystemCswitch)),
        ("cswitch-shared", Some(Backend::OwnSystemCswitchShared)),
    ];
    let _ = writeln!(
        report,
        "\nbench\tconfig\tround\tping_ms\tspawn_ms\tcompute_ms\tevents"
    );
    for round in 0..BENCH_ROUNDS {
        for offset in 0..configs.len() {
            let (name, backend) = configs[(offset + round) % configs.len()];
            let consumer = match backend {
                Some(backend) => Some(start_consumer(exe, backend, SESSION_NAME)?),
                None => None,
            };
            std::thread::sleep(Duration::from_secs(1));
            let ping = bench::ping_pong();
            let spawn = bench::spawn_batch(noop);
            let compute = bench::compute();
            let events = match consumer {
                Some(consumer) => flood_summary(&stop_consumer(consumer, SESSION_NAME)?).0,
                None => 0,
            };
            let _ = writeln!(
                report,
                "bench\t{name}\t{round}\t{:.1}\t{:.1}\t{:.1}\t{events}",
                ping.as_secs_f64() * 1000.0,
                spawn.as_secs_f64() * 1000.0,
                compute.as_secs_f64() * 1000.0,
            );
        }
    }
    Ok(())
}

fn run_suite(suite: &str, out: &Path) -> Result<(), String> {
    let exe = env::current_exe().map_err(|error| error.to_string())?;
    let noop: PathBuf = exe.with_file_name(NOOP_NAME);
    if !noop.exists() {
        return Err(format!("{NOOP_NAME} is missing next to spike-etw"));
    }

    let plans = match suite {
        "smoke" => ALL_BACKENDS
            .into_iter()
            .map(|backend| scenario(backend, Load::Paced(50), "50/s"))
            .collect(),
        "full" => full_suite(),
        "safe" => safe_suite(),
        "second" => {
            let mut plans = isolation_suite();
            plans.extend(disk_suite());
            plans
        }
        "disk" => disk_suite(),
        "memory" => memory_suite(),
        other => return Err(format!("Unknown suite: {other}")),
    };

    let job = Job::new()?;
    let mut report = format!("elevated={}\n{HEADER}{}\n", elevated(), monitor::header());
    let mut notes = String::new();
    for plan in plans {
        eprintln!("Scenario {} {}", plan.backend.id(), plan.label);
        let row = run_scenario(&exe, &noop, &job, plan);
        let _ = writeln!(report, "{}", format_row(&row));
        for note in row.notes.iter().take(2) {
            let _ = writeln!(notes, "{} {}: {note}", row.backend, row.rate);
        }
        fs::write(out, format!("{report}\n{notes}")).map_err(|error| error.to_string())?;
        if matches!(plan.pressure, Pressure::Memory | Pressure::MemoryAndDisk(_)) {
            std::thread::sleep(RECOVERY);
        }
    }

    if suite == "second" {
        run_bench(&exe, &noop, &mut report)?;
        fs::write(out, format!("{report}\n{notes}")).map_err(|error| error.to_string())?;
    }

    for session in [SESSION_NAME, FLOOD_SESSION_NAME] {
        let _ = own::stop_session(session);
    }
    Ok(())
}
