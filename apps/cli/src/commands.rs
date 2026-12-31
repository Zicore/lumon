//! Subcommands for `mon`.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use mon_collect::catalog::Catalog;
use mon_collect::tree::{Node, NodeKind};
use mon_diagnose::{
    Certainty, Incident, Report, Symptom, analyze, bytes_text, find_incidents, seconds_text,
};
use mon_model::Frame;
use mon_recorder::load;
use mon_runtime::{Engine, Options, now_ms, recordings_dir};

const LIVE_SECONDS: u64 = 3;
/// Maximum age of a recording that `why` can use without taking a new sample.
const FRESH_MS: u64 = 15_000;
const DEFAULT_LOOKBACK_MS: u64 = 130_000;
const DEFAULT_INCIDENT_MS: u64 = 24 * 3_600_000;
const SMALL_CPU_PERCENT: f32 = 0.05;

pub fn report(result: Result<(), String>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn parse_duration_ms(text: &str) -> Result<u64, String> {
    let split = text
        .find(|character: char| !character.is_ascii_digit())
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let number: u64 = number
        .parse()
        .map_err(|_| format!("Invalid duration: {text}"))?;
    let factor = match unit {
        "" | "s" => 1_000,
        "m" => 60_000,
        "h" => 3_600_000,
        "d" => 86_400_000,
        _ => return Err(format!("Unknown unit in {text}")),
    };
    Ok(number * factor)
}

fn flag_value<'a>(args: &'a [&str], name: &str) -> Option<&'a str> {
    args.iter()
        .position(|arg| *arg == name)
        .and_then(|index| args.get(index + 1))
        .copied()
}

/// Follows the active collector or briefly collects samples if none is running.
fn live_engine() -> Result<Engine, String> {
    let engine = Engine::start(Options::quiet(mon_ipc::Names::production()));
    let begin = Instant::now();
    loop {
        std::thread::sleep(Duration::from_millis(200));
        let state = engine.shared.read().map_err(|_| "Lock lost")?;
        if let Some(error) = &state.error {
            return Err(error.clone());
        }
        if begin.elapsed() >= Duration::from_secs(LIVE_SECONDS) && !state.history.is_empty() {
            drop(state);
            return Ok(engine);
        }
    }
}

fn recording_catalog(metas: HashMap<mon_model::ProcKey, mon_model::ProcMeta>) -> Catalog {
    let mut catalog = Catalog::default();
    for meta in metas.into_values() {
        catalog.insert(meta);
    }
    catalog
}

fn print_report(report: &Report) {
    print!("{}", report.to_text());
}

fn json_escape(text: &str) -> String {
    let mut output = String::with_capacity(text.len() + 2);
    for character in text.chars() {
        match character {
            '"' => output.push_str("\\\""),
            '\\' => output.push_str("\\\\"),
            '\n' => output.push_str("\\n"),
            '\r' => output.push_str("\\r"),
            '\t' => output.push_str("\\t"),
            control if u32::from(control) < 0x20 => {
                let _ = write!(output, "\\u{:04x}", u32::from(control));
            }
            other => output.push(other),
        }
    }
    output
}

fn print_json(report: &Report) {
    let mut output = format!(
        "{{\"hang_active\":{},\"heat_active\":{},\"findings\":[",
        report.hang_active, report.heat_active
    );
    for (index, finding) in report.findings.iter().enumerate() {
        if index > 0 {
            output.push(',');
        }
        let symptom = match finding.symptom {
            Symptom::Hang => "hang",
            Symptom::Heat => "heat",
        };
        let certainty = match finding.certainty {
            Certainty::Measured => "measured",
            Certainty::Correlated => "correlated",
        };
        let _ = write!(
            output,
            "{{\"symptom\":\"{symptom}\",\"kind\":\"{:?}\",\"title\":\"{}\",\"certainty\":\"{certainty}\",\"since_seconds\":{},\"chain\":[",
            finding.kind,
            json_escape(&finding.title),
            finding.since_seconds
        );
        for (position, step) in finding.chain.iter().enumerate() {
            if position > 0 {
                output.push(',');
            }
            let _ = write!(
                output,
                "{{\"role\":\"{}\",\"value\":\"{}\"}}",
                json_escape(step.role),
                json_escape(&step.value)
            );
        }
        output.push_str("],\"consumers\":[");
        for (position, consumer) in finding.consumers.iter().enumerate() {
            if position > 0 {
                output.push(',');
            }
            let _ = write!(
                output,
                "{{\"label\":\"{}\",\"pid\":{},\"value\":{},\"text\":\"{}\"}}",
                json_escape(&consumer.owner.label),
                consumer.owner.key.pid,
                consumer.value,
                json_escape(&consumer.value_text)
            );
        }
        output.push_str("]}");
    }
    output.push_str("]}");
    println!("{output}");
}

fn print_incidents(found: &[Incident], now: u64) {
    for incident in found {
        let ago = now.saturating_sub(incident.start_ms) / 1000;
        let duration = incident.end_ms.saturating_sub(incident.start_ms) / 1000;
        let symptom = match incident.symptom {
            Symptom::Hang => "Hang",
            Symptom::Heat => "Heat",
        };
        println!(
            "{:<14} ago  {symptom:<5} {:<10} {} {}",
            seconds_text(ago as u32),
            seconds_text(duration as u32),
            incident.title,
            incident.consumer.as_deref().unwrap_or_default(),
        );
    }
}

fn incidents_json(found: &[Incident]) -> String {
    let items: Vec<String> = found
        .iter()
        .map(|incident| {
            format!(
                "{{\"symptom\":\"{}\",\"start_ms\":{},\"end_ms\":{},\"title\":\"{}\",\"consumer\":\"{}\"}}",
                match incident.symptom {
                    Symptom::Hang => "hang",
                    Symptom::Heat => "heat",
                },
                incident.start_ms,
                incident.end_ms,
                json_escape(&incident.title),
                json_escape(incident.consumer.as_deref().unwrap_or_default()),
            )
        })
        .collect();
    format!("[{}]", items.join(","))
}

pub fn why(args: &[&str]) -> Result<(), String> {
    let json = args.contains(&"--json");
    let since = flag_value(args, "--since")
        .map(parse_duration_ms)
        .transpose()?;
    let now = now_ms();

    // Use events within the requested interval, or the current snapshot if no interval was given.
    if let Some(window) = since {
        let recording = load(&recordings_dir(), now.saturating_sub(window), now);
        if recording.frames.is_empty() {
            return Err("No recording in this period".to_string());
        }
        let frames = recording.frames;
        let catalog = recording_catalog(recording.metas);
        let found = find_incidents(&frames, &catalog);
        if json {
            println!(
                "{{\"seconds_recorded\":{},\"incidents\":{}}}",
                frames.len(),
                incidents_json(&found)
            );
        } else if found.is_empty() {
            println!("No incidents in {} seconds of recording", frames.len());
        } else {
            print_incidents(&found, now);
        }
        return Ok(());
    }

    let recording = load(
        &recordings_dir(),
        now.saturating_sub(DEFAULT_LOOKBACK_MS),
        now,
    );
    let fresh = recording
        .frames
        .last()
        .is_some_and(|frame| now.saturating_sub(frame.time_ms) < FRESH_MS);
    let report = if fresh {
        let catalog = recording_catalog(recording.metas);
        analyze(&recording.frames, &catalog)
    } else {
        let engine = live_engine()?;
        let state = engine.shared.read().map_err(|_| "Lock lost")?;
        state.report.clone()
    };

    if json {
        print_json(&report);
    } else {
        print_report(&report);
    }
    Ok(())
}

fn print_node(node: &Node, depth: usize, all: bool, output: &mut String) {
    if !all && depth > 0 && node.usage.cpu_percent < SMALL_CPU_PERCENT && node.children.is_empty() {
        return;
    }
    let count = if node.count > 1 {
        format!(" ×{}", node.count)
    } else {
        String::new()
    };
    let marker = match node.kind {
        NodeKind::Agent => "[Agent] ",
        NodeKind::Orphan => "[Without agent] ",
        _ => "",
    };
    let name = format!("{}{marker}{}{count}", "  ".repeat(depth), node.label);
    let io = node.usage.read_bytes_per_s + node.usage.write_bytes_per_s;
    let _ = writeln!(
        output,
        "{name:<44} {:>6.1} % {:>10} {:>12}/s {:>7}",
        node.usage.cpu_percent,
        bytes_text(node.usage.private_bytes as f64),
        bytes_text(f64::from(io)),
        node.key.pid,
    );
    for child in &node.children {
        print_node(child, depth + 1, all, output);
    }
}

pub fn tree(args: &[&str]) -> Result<(), String> {
    let all = args.contains(&"--all");
    let engine = live_engine()?;
    let state = engine.shared.read().map_err(|_| "Lock lost")?;
    let mut output = format!(
        "{:<44} {:>8} {:>10} {:>14} {:>7}\n",
        "Name", "CPU", "Memory", "I/O", "PID"
    );
    for node in &state.tree {
        if all
            || node.usage.cpu_percent >= SMALL_CPU_PERCENT
            || node.kind == NodeKind::Agent
            || node.kind == NodeKind::Orphan
        {
            print_node(node, 0, all, &mut output);
        }
    }
    print!("{output}");
    Ok(())
}

pub fn incidents(args: &[&str]) -> Result<(), String> {
    let window = flag_value(args, "--since")
        .map(parse_duration_ms)
        .transpose()?
        .unwrap_or(DEFAULT_INCIDENT_MS);
    let now = now_ms();
    let recording = load(&recordings_dir(), now.saturating_sub(window), now);
    if recording.frames.is_empty() {
        return Err("No recording in this period".to_string());
    }
    let frames: Vec<Frame> = recording.frames;
    let catalog = recording_catalog(recording.metas);
    let found = find_incidents(&frames, &catalog);
    if found.is_empty() {
        println!("No incidents in {} seconds of recording", frames.len());
        return Ok(());
    }
    print_incidents(&found, now);
    Ok(())
}

/// Checks which data sources work on this machine.
pub fn doctor() -> Result<(), String> {
    use mon_platform_windows::etw::{ProcessEvent, Session};
    use mon_platform_windows::gpu::{Adapters, Nvml};
    use mon_platform_windows::sampler::Sampler;
    use mon_platform_windows::system::{GpuProcessReader, SystemReader};
    use mon_platform_windows::{is_elevated, procinfo};
    use std::os::windows::process::CommandExt;

    let line = |ok: bool, name: &str, detail: String| {
        println!("[{}] {name:<22} {detail}", if ok { " ok " } else { "FAIL" });
    };

    let mut sampler = Sampler::new();
    let mut samples = Vec::new();
    let sampled = sampler.sample(&mut samples);
    line(
        sampled.is_ok(),
        "Processes",
        format!("{} found", samples.len()),
    );

    match SystemReader::new() {
        Ok(mut reader) => {
            std::thread::sleep(Duration::from_millis(500));
            let system = reader.read();
            line(
                true,
                "System counters",
                format!(
                    "CPU {:.0} %, clock {:.2} GHz",
                    system.cpu_percent,
                    system.cpu_mhz / 1000.0
                ),
            );
            line(
                !system.disks.is_empty(),
                "Disks",
                format!("{} volumes", system.disks.len()),
            );
            line(
                !system.cpu_cores.is_empty(),
                "CPU cores",
                format!("{} logical", system.cpu_cores.len()),
            );
            line(
                system.cpu_limit_percent > 0.0,
                "Throttle detection",
                format!("limit {:.0} %", system.cpu_limit_percent),
            );
            line(
                true,
                "Network",
                format!("{:.0} B/s", system.net_down_per_s + system.net_up_per_s),
            );
            println!(
                "[info] {:<22} {}",
                "Thermal zone",
                system.thermal_zone_c.map_or_else(
                    || "not reported by this board".to_string(),
                    |zone| format!("{zone:.0} °C")
                ),
            );
        }
        Err(error) => line(false, "System counters", error),
    }

    let adapters = Adapters::open();
    let gpus = adapters.read(&Default::default(), Nvml::open().as_ref());
    if gpus.is_empty() {
        println!("[info] {:<22} no graphics adapter", "GPU");
    }
    for (index, (name, gpu)) in adapters.names().iter().zip(&gpus).enumerate() {
        println!(
            "[info] {:<22} {name}: {} °C, {} % load",
            format!("GPU {index}"),
            gpu.temperature_c
                .map_or_else(|| "–".to_string(), |celsius| format!("{celsius:.0}")),
            gpu.utilization_percent
                .map_or_else(|| "–".to_string(), |load| format!("{load:.0}"))
        );
    }
    if mon_platform_windows::sensors::is_installed() {
        match mon_platform_windows::sensors::read_once(Duration::from_secs(3)) {
            Ok(sensors) => line(
                sensors.cpu_c.is_some(),
                "CPU/board sensors",
                format!(
                    "CPU {}, {} fans",
                    sensors
                        .cpu_c
                        .map_or_else(|| "–".to_string(), |cpu| format!("{cpu:.0} °C")),
                    sensors.fans.len()
                ),
            ),
            Err(error) => line(false, "CPU/board sensors", error),
        }
    } else {
        println!(
            "[info] {:<22} not set up (Sensors in the app)",
            "CPU/board sensors"
        );
    }
    match GpuProcessReader::new(adapters.keys()) {
        Some(mut reader) => {
            let begin = Instant::now();
            std::thread::sleep(Duration::from_millis(300));
            let processes = reader.read();
            line(
                true,
                "GPU per process",
                format!(
                    "{} processes, read took {:?}",
                    processes.processes.len(),
                    begin.elapsed() - Duration::from_millis(300)
                ),
            );
        }
        None => line(false, "GPU per process", "counters unavailable".to_string()),
    }
    let sequence = procinfo::sequence_number(std::process::id());
    line(
        sequence.is_some(),
        "Process start rate",
        sequence.map_or_else(
            || "unavailable".to_string(),
            |value| format!("sequence {value}"),
        ),
    );

    if !is_elevated() {
        println!(
            "[info] {:<22} run as administrator to test kernel events",
            "Full capture"
        );
        return Ok(());
    }

    // In full mode, check that the session sees a new process with the same identity as polling.
    let (session, events) = match Session::start() {
        Ok(started) => started,
        Err(error) => {
            line(false, "Kernel events", error);
            return Ok(());
        }
    };
    line(true, "Kernel events", "session started".to_string());
    std::thread::sleep(Duration::from_millis(500));

    let mut child = std::process::Command::new("cmd")
        .args(["/c", "ping -n 2 127.0.0.1 >NUL"])
        .creation_flags(0x0800_0000)
        .spawn()
        .map_err(|error| error.to_string())?;
    let child_pid = child.id();
    std::thread::sleep(Duration::from_millis(200));
    sampler.sample(&mut samples)?;
    let polled = samples
        .iter()
        .find(|sample| sample.key.pid == child_pid)
        .map(|sample| sample.key.start_time);
    let _ = child.wait();

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut started = None;
    let mut stopped = None;
    let mut command = None;
    while Instant::now() < deadline && (started.is_none() || stopped.is_none() || command.is_none())
    {
        if let Ok(event) = events.recv_timeout(Duration::from_millis(200)) {
            match event {
                ProcessEvent::Started {
                    pid, create_time, ..
                } if pid == child_pid => started = Some(create_time),
                ProcessEvent::Stopped { pid, cycles, .. } if pid == child_pid => {
                    stopped = Some(cycles)
                }
                ProcessEvent::Command {
                    pid, command: text, ..
                } if pid == child_pid => command = Some(text),
                _ => {}
            }
        }
    }
    line(
        started.is_some(),
        "Process start event",
        started.map_or_else(
            || "missing".to_string(),
            |time| format!("create time {time}"),
        ),
    );
    line(
        stopped.is_some(),
        "Process stop event",
        stopped.map_or_else(
            || "missing".to_string(),
            |cycles| format!("{cycles} cycles"),
        ),
    );
    line(
        command.is_some(),
        "Command line event",
        command.unwrap_or_else(|| "missing".to_string()),
    );
    line(
        started.is_some() && started == polled,
        "Identity match",
        format!("event {started:?}, polling {polled:?}"),
    );
    drop(session);
    Ok(())
}

pub fn record() -> Result<(), String> {
    // The lock holder is already recording.
    if mon_platform_windows::instance::RecorderLock::try_acquire().is_none() {
        return Err("Already recording: the app or the background recorder is running".to_string());
    }
    println!("Recording to {}", recordings_dir().display());
    let engine = Engine::start(Options {
        record: true,
        follow: false,
        ..Options::quiet(mon_ipc::Names::production())
    });
    loop {
        std::thread::sleep(Duration::from_secs(1));
        let state = engine.shared.read().map_err(|_| "Lock lost")?;
        if let Some(error) = &state.error {
            return Err(error.clone());
        }
    }
}

/// Reports the local collector and whether this process captures, follows or waits. `--standby`
/// waits without following. Use `--names <tag>` to isolate named objects when comparing builds.
/// `--seconds <n>` limits the run to `n` seconds (default 10).
pub fn capture(args: &[&str]) -> Result<(), String> {
    let names =
        flag_value(args, "--names").map_or_else(mon_ipc::Names::production, mon_ipc::Names::tagged);
    let seconds: u64 = flag_value(args, "--seconds")
        .map(|value| {
            value
                .parse()
                .map_err(|_| "--seconds expects a number".to_string())
        })
        .transpose()?
        .unwrap_or(10);
    println!("Build {}", mon_ipc::wire::build_id());
    let engine = Engine::start(Options {
        follow: !args.contains(&"--standby"),
        ..Options::quiet(names)
    });
    let begin = Instant::now();
    let mut last = None;
    while begin.elapsed() < Duration::from_secs(seconds) {
        std::thread::sleep(Duration::from_millis(200));
        let state = engine.shared.read().map_err(|_| "Lock lost")?;
        let line = format!(
            "{:?}, {} frames{}",
            state.role,
            state.history.len(),
            state
                .error
                .as_ref()
                .map(|error| format!(", error: {error}"))
                .unwrap_or_default()
        );
        if last.as_ref() != Some(&line) {
            println!("{:>5.1} s  {line}", begin.elapsed().as_secs_f32());
            last = Some(line);
        }
    }
    Ok(())
}
