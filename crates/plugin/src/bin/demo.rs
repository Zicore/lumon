//! Demo extension for testing the host and UI. It simulates a Linux computer with a few processes
//! and sends one snapshot per second without using the network.
//!
//! Set `MON_PLUGIN_DEMO_MODE` to simulate failures in tests.
//! - `silent` skips the handshake.
//! - `deaf` ignores health checks.
//! - `crash` exits after the handshake.
//! - `garbage` sends invalid data.
//! - `spawn` tries to start a child process and reports the result as its reason for going
//!   offline.
//! - `flood` sends 300 large updates back to back after the baseline.

use std::io::{BufReader, Write};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mon_ipc::wire::{Status, Update};
use mon_model::{Frame, ProcKey, ProcMeta, ProcUsage, SystemMetric};
use mon_plugin::protocol::{
    self, CONTRACT_MAJOR, CONTRACT_MINOR, FromPlugin, SourceDescription, ToPlugin,
};

const PROCESSES: [(&str, u32, f32); 4] = [
    ("systemd", 1, 0.1),
    ("postgres", 812, 6.0),
    ("nginx", 903, 1.5),
    ("backup.sh", 1440, 12.0),
];

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

fn key(pid: u32) -> ProcKey {
    ProcKey {
        pid,
        start_time: u64::from(pid) * 100,
    }
}

fn update(seq: u64, baseline: bool) -> Update {
    let wave = (seq as f32 / 5.0).sin().abs();
    let usage: Vec<(ProcKey, ProcUsage)> = PROCESSES
        .iter()
        .map(|(_, pid, cpu)| {
            (
                key(*pid),
                ProcUsage {
                    cpu_percent: cpu * (0.5 + wave),
                    private_bytes: u64::from(*pid) * 64 * 1024,
                    threads: 4,
                    ..ProcUsage::default()
                },
            )
        })
        .collect();
    let frame = Frame {
        time_ms: now_ms(),
        interval_s: 1.0,
        system: SystemMetric {
            cpu_percent: usage.iter().map(|(_, usage)| usage.cpu_percent).sum(),
            cpu_cores: vec![10.0, 20.0, 30.0, 40.0],
            logical_cpus: 4,
            memory_total_bytes: 8 << 30,
            memory_available_bytes: 5 << 30,
            ..SystemMetric::default()
        },
        usage: usage.clone(),
        churn: Vec::new(),
        gpu_loads: Vec::new(),
    };
    let metas = if baseline {
        PROCESSES
            .iter()
            .map(|(name, pid, _)| ProcMeta {
                key: key(*pid),
                parent: (*pid != 1).then(|| key(1)),
                parent_pid: if *pid == 1 { 0 } else { 1 },
                name: name.to_string(),
                session: 0,
                command: None,
                directory: None,
                inherited: Default::default(),
            })
            .collect()
    } else {
        Vec::new()
    };
    Update {
        seq,
        metas,
        frames: vec![frame],
        live: PROCESSES.iter().map(|(_, pid, _)| key(*pid)).collect(),
        usage,
        status: Status::default(),
    }
}

fn main() {
    let mode = std::env::var("MON_PLUGIN_DEMO_MODE").unwrap_or_default();
    let (sender, messages) = channel();
    std::thread::spawn(move || {
        let mut input = BufReader::new(std::io::stdin());
        while let Ok(message) = protocol::read::<ToPlugin>(&mut input) {
            if sender.send(message).is_err() {
                break;
            }
        }
    });
    let mut output = std::io::stdout().lock();
    let mut send = |message: &FromPlugin| protocol::write(&mut output, message).is_ok();

    // Wait for the host's handshake first.
    match messages.recv() {
        Ok(ToPlugin::Hello { major, .. }) if major == CONTRACT_MAJOR => {}
        _ => return,
    }
    if mode == "silent" {
        std::thread::sleep(Duration::from_secs(60));
        return;
    }
    if mode == "garbage" {
        let _ = std::io::stdout().write_all(&[3, 0, 0, 0, 0xff, 0xff, 0xff]);
        let _ = std::io::stdout().flush();
        std::thread::sleep(Duration::from_secs(60));
        return;
    }
    send(&FromPlugin::Hello {
        major: CONTRACT_MAJOR,
        minor: CONTRACT_MINOR,
        id: "demo".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
    });
    if mode == "crash" {
        std::process::exit(3);
    }
    send(&FromPlugin::Source(SourceDescription {
        index: 0,
        name: "demo-server".to_string(),
        os: "Ubuntu 26.04 LTS (demo)".to_string(),
        boot: 1_794_000_000,
        capabilities: vec!["recordings".to_string()],
        platform: "linux".to_string(),
        cpu_name: Some("Demo CPU (4 cores)".to_string()),
        gpu_names: Vec::new(),
    }));
    if mode == "spawn" {
        let shell = if cfg!(windows) { "cmd.exe" } else { "/bin/sh" };
        let flag = if cfg!(windows) { "/c" } else { "-c" };
        let result = std::process::Command::new(shell)
            .args([flag, "exit"])
            .status()
            .map(|status| status.to_string())
            .unwrap_or_else(|error| error.to_string());
        send(&FromPlugin::Offline {
            source: 0,
            reason: format!("child: {result}"),
        });
    }

    let mut seq = 0u64;
    if mode == "flood" {
        let mut big = update(0, true);
        big.live = (0..10_000).map(key).collect();
        for _ in 0..300 {
            big.seq = seq;
            if !send(&FromPlugin::Update {
                source: 0,
                baseline: seq == 0,
                update: big.clone(),
            }) {
                return;
            }
            seq += 1;
        }
    }
    let mut next = Instant::now();
    loop {
        if Instant::now() >= next {
            if !send(&FromPlugin::Update {
                source: 0,
                baseline: seq == 0,
                update: update(seq, seq == 0),
            }) {
                return;
            }
            seq += 1;
            next += Duration::from_secs(1);
        }
        match messages.recv_timeout(next.saturating_duration_since(Instant::now())) {
            Ok(ToPlugin::Health { id }) if mode != "deaf" => {
                send(&FromPlugin::Health { id });
            }
            Ok(ToPlugin::Shutdown) | Err(RecvTimeoutError::Disconnected) => return,
            _ => {}
        }
    }
}
