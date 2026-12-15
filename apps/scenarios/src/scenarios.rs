//! Each scenario starts a workload, observes the engine and checks the diagnosis.

use std::fs::OpenOptions;
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use mon_collect::tree::owner_of;
use mon_diagnose::{Kind, Report, Symptom};
use mon_model::ProcKey;
use mon_runtime::{Engine, Options, Shared};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;
const FILE_FLAG_WRITE_THROUGH: u32 = 0x8000_0000;
const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;

/// Allow five seconds for diagnosis plus engine startup time.
const DIAGNOSIS_DEADLINE: Duration = Duration::from_secs(9);
const SETTLE: Duration = Duration::from_secs(8);
const CPU_SECONDS: u64 = 14;
const DISK_SECONDS: u64 = 10;
const STORM_SECONDS: u64 = 12;
const STORM_RATE: u64 = 60;
const DISK_FILE_BYTES: u64 = 1024 * 1024 * 1024;
const DISK_BLOCK: usize = 1024 * 1024;
const DISK_THREADS: usize = 8;
const SECTOR: usize = 4096;

pub fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["spin", seconds] => spin(seconds.parse().unwrap_or(1)),
        ["tree", depth, seconds] => tree(depth.parse().unwrap_or(0), seconds),
        ["noop"] => ExitCode::SUCCESS,
        ["writer", seconds] => writer(seconds.parse().unwrap_or(1)),
        ["run"] => run_all(None),
        ["run", name] => run_all(Some(name)),
        _ => {
            eprintln!("Usage: mon-scenario run [calm|cpu|storm|disk]");
            ExitCode::from(2)
        }
    }
}

fn this_exe() -> std::path::PathBuf {
    std::env::current_exe().expect("exe path")
}

fn spawn_self(args: &[&str]) -> Child {
    Command::new(this_exe())
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start load")
}

/// Keeps all logical CPUs busy.
fn spin(seconds: u64) -> ExitCode {
    let cpus = std::thread::available_parallelism().map_or(1, usize::from);
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let threads: Vec<_> = (0..cpus)
        .map(|_| {
            std::thread::spawn(move || {
                while Instant::now() < deadline {
                    for _ in 0..4096 {
                        std::hint::spin_loop();
                    }
                }
            })
        })
        .collect();
    for thread in threads {
        let _ = thread.join();
    }
    ExitCode::SUCCESS
}

/// The diagnosis should identify the root even when only the leaves generate load.
fn tree(depth: u32, seconds: &str) -> ExitCode {
    let mut child = if depth == 0 {
        spawn_self(&["spin", seconds])
    } else {
        spawn_self(&["tree", &(depth - 1).to_string(), seconds])
    };
    let _ = child.wait();
    ExitCode::SUCCESS
}

fn writer(seconds: u64) -> ExitCode {
    let dir = std::env::temp_dir();
    let path = dir.join(format!("mon-scenario-{}.tmp", std::process::id()));
    let open = |create: bool| {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(create)
            .share_mode(0x7)
            .custom_flags(
                FILE_FLAG_NO_BUFFERING | FILE_FLAG_WRITE_THROUGH | FILE_FLAG_DELETE_ON_CLOSE,
            )
            .open(&path)
    };
    let Ok(first) = open(true) else {
        return ExitCode::FAILURE;
    };
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let threads: Vec<_> = (0..DISK_THREADS)
        .filter_map(|index| {
            let file = open(false).ok()?;
            Some(std::thread::spawn(move || {
                let mut storage = vec![0x5au8; DISK_BLOCK + SECTOR];
                let start = storage.as_ptr().align_offset(SECTOR);
                let block = &mut storage[start..start + DISK_BLOCK];
                let span = DISK_FILE_BYTES / DISK_THREADS as u64;
                let base = span * index as u64;
                let mut position = 0u64;
                while Instant::now() < deadline {
                    let _ = file.seek_write(block, base + position);
                    position = (position + DISK_BLOCK as u64) % span;
                }
            }))
        })
        .collect();
    for thread in threads {
        let _ = thread.join();
    }
    drop(first);
    ExitCode::SUCCESS
}

/// Use separate object names to isolate capture from any active recording.
fn start_engine() -> Engine {
    Engine::start(Options {
        follow: false,
        ..Options::quiet(mon_ipc::Names::for_test("scenario"))
    })
}

/// Waits for the condition and returns the elapsed time.
fn wait_for(engine: &Engine, limit: Duration, check: impl Fn(&Shared) -> bool) -> Option<Duration> {
    let begin = Instant::now();
    while begin.elapsed() < limit {
        std::thread::sleep(Duration::from_millis(200));
        if let Ok(state) = engine.shared.read()
            && check(&state)
        {
            return Some(begin.elapsed());
        }
    }
    None
}

fn describe(report: &Report) -> String {
    if report.findings.is_empty() {
        return "no findings".to_string();
    }
    report
        .findings
        .iter()
        .map(|finding| {
            let top = finding.consumers.first().map_or(String::new(), |consumer| {
                format!(" ({})", consumer.owner.label)
            });
            format!("{}{top}", finding.title)
        })
        .collect::<Vec<_>>()
        .join(", ")
}

type Scenario = (&'static str, fn() -> Outcome);

struct Outcome {
    name: &'static str,
    passed: bool,
    detail: String,
}

fn baseline_is_calm(engine: &Engine) -> bool {
    wait_for(engine, Duration::from_secs(10), |state| {
        state.history.len() >= 3
    })
    .is_some()
        && engine
            .shared
            .read()
            .is_ok_and(|state| state.report.findings.is_empty())
}

/// An idle machine should produce no alerts.
fn calm() -> Outcome {
    let engine = start_engine();
    let _ = wait_for(&engine, Duration::from_secs(12), |state| {
        state.history.len() >= 10
    });
    let state = engine.shared.read().expect("lock");
    let report = &state.report;
    Outcome {
        name: "calm",
        passed: !report.hang_active && report.findings.is_empty(),
        detail: describe(report),
    }
}

/// Under full CPU load in a three-level tree, identify the resource and root within the deadline.
fn cpu() -> Outcome {
    let engine = start_engine();
    let calm_before = baseline_is_calm(&engine);
    let mut load = spawn_self(&["tree", "2", &CPU_SECONDS.to_string()]);
    let load_key_pid = load.id();
    let found = wait_for(&engine, DIAGNOSIS_DEADLINE, |state| {
        state
            .report
            .of(Symptom::Hang)
            .any(|finding| finding.kind == Kind::CpuSaturated)
    });
    let (passed, detail) = {
        let state = engine.shared.read().expect("lock");
        let finding = state
            .report
            .of(Symptom::Hang)
            .find(|finding| finding.kind == Kind::CpuSaturated);
        let load_key: Option<ProcKey> = state
            .live
            .iter()
            .find(|key| key.pid == load_key_pid)
            .copied();
        let expected = load_key.and_then(|key| owner_of(key, &state.catalog));
        let owner = finding
            .and_then(|finding| finding.consumers.first())
            .map(|consumer| consumer.owner.clone());
        let owner_matches = owner.is_some()
            && owner.as_ref().map(|item| item.key) == expected.as_ref().map(|item| item.key);
        let detail = format!(
            "after {:.1} s: {} (expected owner: {}){}",
            found.map_or(f32::NAN, |value| value.as_secs_f32()),
            describe(&state.report),
            expected.map_or_else(|| "?".to_string(), |item| item.label),
            if calm_before {
                ""
            } else {
                " [machine was not calm before]"
            },
        );
        (found.is_some() && owner_matches, detail)
    };
    let _ = load.wait();
    Outcome {
        name: "cpu",
        passed,
        detail,
    }
}

/// Polling misses most short-lived processes, but the sequence number still counts them.
fn storm() -> Outcome {
    let engine = start_engine();
    let _ = baseline_is_calm(&engine);
    let exe = this_exe();
    let worker = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(STORM_SECONDS);
        let pause = Duration::from_millis(1000 / STORM_RATE);
        let mut count = 0u64;
        while Instant::now() < deadline {
            let begin = Instant::now();
            let spawned = Command::new(&exe)
                .arg("noop")
                .creation_flags(CREATE_NO_WINDOW)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
            if let Ok(mut child) = spawned {
                let _ = child.wait();
                count += 1;
            }
            if let Some(rest) = pause.checked_sub(begin.elapsed()) {
                std::thread::sleep(rest);
            }
        }
        count
    });
    let found = wait_for(&engine, DIAGNOSIS_DEADLINE, |state| {
        state
            .report
            .findings
            .iter()
            .any(|finding| finding.kind == Kind::ProcessStorm)
    });
    let detected_ms = mon_runtime::now_ms();
    // This process starts all the children and should be identified as the cause.
    let (description, owner_matches) = engine
        .shared
        .read()
        .map(|state| {
            let own = state
                .live
                .iter()
                .find(|key| key.pid == std::process::id())
                .copied();
            let expected = own.and_then(|key| owner_of(key, &state.catalog));
            let top = state
                .report
                .findings
                .iter()
                .find(|finding| finding.kind == Kind::ProcessStorm)
                .and_then(|finding| finding.consumers.first())
                .map(|consumer| consumer.owner.key);
            (
                describe(&state.report),
                top.is_some() && top == expected.map(|item| item.key),
            )
        })
        .unwrap_or_default();
    let count = worker.join().unwrap_or(0);
    let real = count as f32 / STORM_SECONDS as f32;
    // Average the rest of the burst because short process lifetimes make individual samples noisy.
    let measured = engine
        .shared
        .read()
        .map(|state| {
            let values: Vec<f32> = state
                .history
                .iter()
                .filter(|frame| frame.time_ms >= detected_ms)
                .map(|frame| frame.system.process_starts_per_s)
                .collect();
            values.iter().sum::<f32>() / values.len().max(1) as f32
        })
        .unwrap_or(0.0);
    let rate_ok = (measured - real).abs() <= real * 0.5;
    Outcome {
        name: "storm",
        passed: found.is_some() && owner_matches && rate_ok,
        detail: format!(
            "after {:.1} s, {measured:.0} starts/s measured, {real:.0}/s real: {description}",
            found.map_or(f32::NAN, |value| value.as_secs_f32()),
        ),
    }
}

/// Modern SSDs often sustain writes with low latency. Check that the writer ranks first by I/O.
fn disk() -> Outcome {
    let engine = start_engine();
    let _ = baseline_is_calm(&engine);
    let mut load = spawn_self(&["writer", &DISK_SECONDS.to_string()]);
    let load_pid = load.id();
    let found = wait_for(&engine, DIAGNOSIS_DEADLINE, |state| {
        let mut roots: Vec<_> = state.live_usage.iter().collect();
        roots.sort_by(|left, right| {
            let total =
                |usage: &mon_model::ProcUsage| usage.read_bytes_per_s + usage.write_bytes_per_s;
            total(right.1).total_cmp(&total(left.1))
        });
        roots.first().is_some_and(|(key, _)| key.pid == load_pid)
    });
    let detail = engine
        .shared
        .read()
        .map(|state| {
            let usage = state
                .live_usage
                .iter()
                .find(|(key, _)| key.pid == load_pid)
                .map(|(_, usage)| usage.write_bytes_per_s)
                .unwrap_or(0.0);
            let disk = state
                .history
                .last()
                .and_then(|frame| frame.system.worst_disk())
                .map_or(0.0, |disk| disk.latency_ms);
            format!(
                "top writer after {:.1} s, {} MB/s, worst latency {disk:.1} ms: {}",
                found.map_or(f32::NAN, |value| value.as_secs_f32()),
                (usage / (1024.0 * 1024.0)) as u32,
                describe(&state.report),
            )
        })
        .unwrap_or_default();
    let _ = load.wait();
    Outcome {
        name: "disk",
        passed: found.is_some(),
        detail,
    }
}

fn run_all(only: Option<&str>) -> ExitCode {
    let scenarios: [Scenario; 4] = [
        ("calm", calm),
        ("cpu", cpu),
        ("storm", storm),
        ("disk", disk),
    ];
    let mut failed = 0;
    for (name, scenario) in scenarios {
        if only.is_some_and(|wanted| wanted != name) {
            continue;
        }
        let outcome = scenario();
        println!(
            "{} {:<6} {}",
            if outcome.passed { "PASS" } else { "FAIL" },
            outcome.name,
            outcome.detail
        );
        if !outcome.passed {
            failed += 1;
        }
        // Keep feedback from the final measurement out of the next scenario.
        std::thread::sleep(SETTLE);
    }
    if failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
