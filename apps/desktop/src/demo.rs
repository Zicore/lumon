//! Synthetic data simulating several simultaneous problems. Use `--demo` to explore the app and
//! inspect critical states. The UI labels the data as simulated.

use std::collections::HashMap;
use std::path::PathBuf;

use mon_collect::catalog::Catalog;
use mon_collect::tree::build_tree;
use mon_diagnose::analyze;
use mon_model::{
    ChurnGroup, DiskMetric, FanMetric, Frame, GpuMetric, ProbeMetric, ProcKey, ProcMeta, ProcUsage,
    SensorMetric, SystemMetric,
};
use mon_plugin::protocol::{AgentCall, AgentReport, AgentState, AgentTask};
use mon_runtime::now_ms;
use mon_scan::{Builder, ScanState, sort_by_size};

use crate::data::Data;

const SECONDS: u64 = 900;
const GIB: u64 = 1 << 30;

fn key(pid: u32) -> ProcKey {
    ProcKey {
        pid,
        start_time: u64::from(pid),
    }
}

fn fill_catalog(catalog: &mut Catalog) {
    let mut add = |pid: u32, parent: Option<u32>, name: &str, session: u32, command: &str| {
        catalog.insert(ProcMeta {
            key: key(pid),
            parent: parent.map(key),
            parent_pid: parent.unwrap_or(0),
            name: name.to_string(),
            session,
            command: Some(command.to_string()),
            directory: None,
            inherited: Default::default(),
        });
    };
    add(1, None, "explorer.exe", 1, "explorer.exe");
    add(4, None, "System", 0, "");
    add(5, None, "svchost.exe", 0, "svchost.exe -k netsvcs");
    add(6, None, "MsMpEng.exe", 0, "MsMpEng.exe");
    add(10, Some(1), "cargo.exe", 1, "cargo build --release");
    for pid in 11..23 {
        add(
            pid,
            Some(10),
            "rustc.exe",
            1,
            "rustc --crate-name app --edition=2024",
        );
    }
    add(30, Some(1), "pnpm.exe", 1, "pnpm test");
    for pid in 31..39 {
        add(pid, Some(30), "vitest.exe", 1, "node vitest run");
    }
    add(40, Some(1), "Code.exe", 1, "Code.exe .");
    add(41, Some(40), "Code.exe", 1, "Code.exe --type=renderer");
    add(50, Some(1), "firefox.exe", 1, "firefox.exe");
    for pid in 51..60 {
        add(pid, Some(50), "firefox.exe", 1, "firefox.exe -contentproc");
    }
    add(60, Some(1), "game.exe", 1, "game.exe -fullscreen");
    add(
        70,
        Some(1),
        "backup.exe",
        1,
        "backup.exe --target E:\\archive",
    );
    // Three agent sessions in one project, two in worktrees, each with a test worker.
    for (pid, directory) in [
        (80, r"C:\dev\web-shop"),
        (82, r"C:\dev\web-shop\.worktrees\task-7"),
        (84, r"C:\dev\web-shop\.worktrees\task-9"),
    ] {
        catalog.insert(ProcMeta {
            key: key(pid),
            parent: Some(key(1)),
            parent_pid: 1,
            name: "claude.exe".to_string(),
            session: 1,
            command: Some("claude".to_string()),
            directory: Some(directory.to_string()),
            inherited: Default::default(),
        });
        catalog.insert(ProcMeta {
            key: key(pid + 1),
            parent: Some(key(pid)),
            parent_pid: pid,
            name: "node.exe".to_string(),
            session: 1,
            command: Some("node vitest run".to_string()),
            directory: Some(directory.to_string()),
            inherited: Default::default(),
        });
    }
}

fn wave(second: u64, period: f32) -> f32 {
    ((second as f32 / period).sin() + 1.0) / 2.0
}

/// One history frame. Increase load near the end to trigger all findings.
fn frame(second: u64, end_ms: u64) -> Frame {
    let tail = second.saturating_sub(SECONDS - 180) as f32 / 180.0;
    let late = tail > 0.0;
    let cpu = 18.0 + 25.0 * wave(second, 37.0) + 70.0 * tail;
    let disk_ms = 1.0 + 5.0 * wave(second, 19.0) + if late { 90.0 * tail } else { 0.0 };
    let available = 40.0 - 36.5 * tail;
    let mut usage = vec![
        (
            key(10),
            ProcUsage {
                cpu_percent: 0.8,
                private_bytes: 400 << 20,
                threads: 12,
                ..ProcUsage::default()
            },
        ),
        (
            key(40),
            ProcUsage {
                cpu_percent: 1.5,
                private_bytes: 2 * GIB,
                threads: 60,
                ..ProcUsage::default()
            },
        ),
        (
            key(50),
            ProcUsage {
                cpu_percent: 2.5 * wave(second, 11.0),
                private_bytes: 6 * GIB,
                threads: 220,
                read_bytes_per_s: 600_000.0,
                write_bytes_per_s: 200_000.0,
                net_received_per_s: 1.5e6 + 14.0e6 * wave(second, 23.0),
                net_sent_per_s: 600_000.0,
                ..ProcUsage::default()
            },
        ),
        (
            key(60),
            ProcUsage {
                cpu_percent: 6.0,
                private_bytes: 12 * GIB,
                threads: 90,
                gpu_percent: 96.0,
                gpu_memory_bytes: 24 * GIB,
                net_received_per_s: 450_000.0,
                net_sent_per_s: 280_000.0,
                ..ProcUsage::default()
            },
        ),
        (
            key(70),
            ProcUsage {
                cpu_percent: 1.0,
                private_bytes: 900 << 20,
                threads: 8,
                write_bytes_per_s: 420.0e6 * tail,
                read_bytes_per_s: 90.0e6 * tail,
                ..ProcUsage::default()
            },
        ),
        (
            key(6),
            ProcUsage {
                cpu_percent: 2.0 + 6.0 * tail,
                private_bytes: 700 << 20,
                threads: 70,
                ..ProcUsage::default()
            },
        ),
    ];
    for pid in 11..23 {
        usage.push((
            key(pid),
            ProcUsage {
                cpu_percent: (cpu * 0.02).max(0.4),
                private_bytes: (900 << 20) + (tail * 2.0e9) as u64,
                threads: 6,
                ready_threads: u32::from(late) * 2,
                read_bytes_per_s: 5.0e6,
                write_bytes_per_s: 3.0e6,
                hard_faults_per_s: 120.0 * tail,
                ..ProcUsage::default()
            },
        ));
    }
    for pid in 31..39 {
        usage.push((
            key(pid),
            ProcUsage {
                cpu_percent: 2.2,
                private_bytes: 600 << 20,
                threads: 14,
                read_bytes_per_s: 12.0e6,
                ..ProcUsage::default()
            },
        ));
    }
    for (pid, share) in [(81, 1.0), (83, 2.0), (85, 0.6)] {
        usage.push((
            key(pid),
            ProcUsage {
                cpu_percent: share * (0.5 + 3.0 * tail),
                private_bytes: 300 << 20,
                threads: 12,
                ..ProcUsage::default()
            },
        ));
    }
    let hung = tail > 0.6;
    Frame {
        time_ms: end_ms.saturating_sub((SECONDS - 1 - second) * 1000),
        interval_s: 1.0,
        system: SystemMetric {
            cpu_percent: cpu.min(99.0),
            cpu_cores: (0..32u64)
                .map(|core| (cpu * (0.6 + 0.8 * wave(second + core * 7, 9.0))).min(100.0))
                .collect(),
            cpu_mhz: 5400.0 - 1500.0 * tail,
            cpu_limit_percent: 100.0 - 25.0 * tail,
            thermal_zone_c: None,
            dpc_percent: 0.5 + 3.0 * tail,
            interrupt_percent: 0.3,
            logical_cpus: 32,
            ready_threads: (2.0 + 90.0 * tail) as u32,
            memory_available_bytes: (available * GIB as f32) as u64,
            memory_total_bytes: 64 * GIB,
            commit_used_bytes: ((36.0 + 28.0 * tail) * GIB as f32) as u64,
            commit_limit_bytes: 68 * GIB,
            pages_in_per_s: 20.0 + 7000.0 * tail,
            pages_out_per_s: 5.0 + 2500.0 * tail,
            net_down_per_s: 2.0e6 + 18.0e6 * wave(second, 23.0),
            net_up_per_s: 0.4e6 + 3.0e6 * wave(second, 31.0),
            disks: vec![
                DiskMetric {
                    label: "C".to_string(),
                    latency_ms: disk_ms,
                    queue: 1.0 + 60.0 * tail,
                    transfers_per_s: 400.0 + 8000.0 * tail,
                    read_per_s: 20.0e6 + 200.0e6 * tail,
                    write_per_s: 8.0e6 + 400.0e6 * tail,
                    free_percent: Some(14.0),
                    busy_percent: 8.0 + 90.0 * tail,
                },
                DiskMetric {
                    label: "D".to_string(),
                    latency_ms: 0.8,
                    queue: 0.0,
                    transfers_per_s: 40.0,
                    read_per_s: 2.0e6,
                    write_per_s: 1.0e6,
                    free_percent: Some(41.0),
                    busy_percent: 2.0,
                },
            ],
            // Integrated graphics alongside a dedicated GPU, shown as GPU 0 and GPU 1.
            gpus: vec![
                GpuMetric {
                    utilization_percent: Some(3.0 + 2.0 * wave(second, 29.0)),
                    memory_used_bytes: Some(GIB / 4),
                    memory_total_bytes: Some(GIB / 2),
                    shared_used_bytes: Some(GIB + GIB / 3),
                    ..GpuMetric::default()
                },
                GpuMetric {
                    utilization_percent: Some(92.0 + 6.0 * wave(second, 13.0)),
                    temperature_c: Some(62.0 + 22.0 * wave(second, 200.0)),
                    fan_percent: Some(45.0 + 30.0 * wave(second, 200.0)),
                    power_w: Some(340.0 + 120.0 * wave(second, 17.0)),
                    memory_used_bytes: Some(26 * GIB),
                    memory_total_bytes: Some(32 * GIB),
                    shared_used_bytes: Some(GIB / 5),
                },
            ],
            gpu_main_only: false,
            sensors: Some(demo_sensors(cpu, tail)),
            probes: ProbeMetric {
                sched_normal_ms: 1.0 + 80.0 * tail,
                sched_high_ms: 0.5 + 8.0 * tail,
                io_ms: 0.5 + 180.0 * tail,
                ui_ms: 2.0 + 700.0 * tail,
                hung_pid: hung.then_some(40),
                blocked_by_pid: hung.then_some(70),
                foreground_pid: Some(40),
            },
            process_starts_per_s: 2.0 + 44.0 * tail,
            starts_exact: true,
            events_lost: 0,
            net_per_process: true,
        },
        usage,
        churn: if late {
            vec![ChurnGroup {
                parent: Some(key(10)),
                name: "rustc".to_string(),
                count: (44.0 * tail) as u32,
                cpu_percent: 6.0 * tail,
            }]
        } else {
            Vec::new()
        },
        gpu_loads: vec![(key(60), [0.0, 96.0, 0.0, 0.0])],
    }
}

/// Executable for a sample process matching a demo startup entry.
pub fn image_path(name: &str) -> Option<String> {
    (name == "firefox.exe").then(|| r"C:\Program Files\Browser\firefox.exe".to_string())
}

/// Startup entries from every source, including enabled, disabled and locked entries and a missing
/// executable.
pub fn autostarts() -> Vec<mon_model::autostart::Autostart> {
    use mon_model::autostart::{Autostart, AutostartKind};
    let entry = |kind, name: &str, command: &str, publisher: Option<&str>, all_users, enabled| {
        let program = match command.strip_prefix('"') {
            Some(quoted) => quoted.split('"').next(),
            None => command.split(' ').next(),
        };
        Autostart {
            id: format!("{kind:?}|{name}"),
            name: name.to_string(),
            kind,
            command: command.to_string(),
            program: program.map(str::to_string),
            publisher: publisher.map(str::to_string),
            location: match kind {
                AutostartKind::Registry => r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
                AutostartKind::Folder => r"Startup\Notes.lnk",
                _ => r"\Vendor\Updater",
            }
            .to_string(),
            all_users,
            enabled,
            inactive: (name == "Notes").then(|| "Its program was not found".to_string()),
            locked: all_users.then(|| "Needs administrator rights".to_string()),
        }
    };
    let mut list = vec![
        entry(
            AutostartKind::Registry,
            "Cloud Sync",
            r#""C:\Program Files\Cloud Sync\sync.exe" /background"#,
            Some("Cloud Sync Inc."),
            false,
            true,
        ),
        entry(
            AutostartKind::Registry,
            "Game Launcher",
            r#""C:\Games\Launcher\launcher.exe" -silent"#,
            Some("Games Ltd."),
            false,
            false,
        ),
        entry(
            AutostartKind::Registry,
            "Browser",
            r#""C:\Program Files\Browser\firefox.exe" --no-window"#,
            Some("Browser Foundation"),
            false,
            true,
        ),
        entry(
            AutostartKind::Registry,
            "Security tray",
            r"C:\Windows\System32\SecurityTray.exe",
            Some("Operating system"),
            true,
            true,
        ),
        entry(
            AutostartKind::Folder,
            "Notes",
            r#""C:\Program Files\Notes\notes.exe" --tray"#,
            None,
            false,
            true,
        ),
        entry(
            AutostartKind::Task,
            "Vendor Updater",
            r#""C:\Program Files\Vendor\updater.exe" /logon"#,
            Some("Vendor"),
            true,
            true,
        ),
    ];
    list.sort_by(|left, right| left.kind.cmp(&right.kind).then(left.name.cmp(&right.name)));
    list
}

/// Simulate 15 minutes of monitoring.
pub fn fill(data: &mut Data) {
    fill_catalog(&mut data.catalog);
    let end = now_ms();
    data.frames = (0..SECONDS).map(|second| frame(second, end)).collect();

    let last = &data.frames[data.frames.len() - 1];
    let usage: HashMap<ProcKey, ProcUsage> = last.usage.iter().copied().collect();
    let live: Vec<ProcKey> = data.catalog.iter().map(|meta| meta.key).collect();
    data.tree = build_tree(&live, &data.catalog, &usage);
    data.live = live;
    data.report = analyze(&data.frames[data.frames.len() - 130..], &data.catalog);
    data.tcp = HashMap::from([
        (
            50,
            mon_model::TcpUse {
                listening: Vec::new(),
                established: 38,
            },
        ),
        (
            40,
            mon_model::TcpUse {
                listening: vec![3000, 5173],
                established: 4,
            },
        ),
    ]);
    data.mode = Some(mon_collect::Mode::Basic);
    data.generation = 1;
}

/// What the three demo agents are working on.
pub fn agent_report() -> AgentReport {
    let ago = |seconds: u64| Some(now_ms().saturating_sub(seconds * 1000));
    let task =
        |pid: u32, title: Option<&str>, since, request: &str, statement: &str, purpose: &str| {
            AgentTask {
                agent: "claude".to_string(),
                pid,
                start_time: key(pid).start_time,
                session: format!("demo-{pid}"),
                title: title.map(str::to_string),
                state: AgentState::Working,
                since_ms: ago(since),
                request: Some(request.to_string()),
                statement: Some(statement.to_string()),
                calls: vec![AgentCall {
                    tool: "Bash".to_string(),
                    purpose: Some(purpose.to_string()),
                    command: Some("node vitest run".to_string()),
                    started_ms: ago(since / 2),
                    background: false,
                }],
            }
        };
    AgentReport {
        tasks: vec![
            task(
                80,
                Some("Speed up the product search"),
                1260,
                "The search takes two seconds. Find out why and fix it.",
                "The index is rebuilt on every request. I measure the fix now.",
                "Run the search tests",
            ),
            task(
                82,
                Some("Vouchers in the checkout"),
                540,
                "Customers should be able to redeem several vouchers.",
                "The rules are in place. The tests cover combined vouchers.",
                "Run the checkout tests",
            ),
            task(
                84,
                // Sessions started by other tools have no title.
                None,
                95,
                "> The shop is too bright at night. Please add a dark theme.",
                "Colors are defined. I check the components next.",
                "Run the component tests",
            ),
        ],
    }
}

/// Capacity and free space of demo drives.
pub fn drive_space(drive: &str) -> (u64, u64) {
    if drive.starts_with('C') {
        (1024 * GIB, 143 * GIB)
    } else {
        (2048 * GIB, 840 * GIB)
    }
}

/// Synthetic drive usage. Never read the real disk.
pub fn scan(drive: &str) -> ScanState {
    type Tree = (&'static str, &'static [(&'static str, u64)]);
    const C: &[Tree] = &[
        (
            "Users",
            &[
                ("Videos", 150),
                ("Downloads", 92),
                ("AppData", 74),
                ("Documents", 31),
            ],
        ),
        (
            "Program Files",
            &[("Video Editor", 38), ("Office", 12), ("Browser", 3)],
        ),
        (
            "Windows",
            &[("WinSxS", 14), ("System32", 9), ("Installer", 6)],
        ),
        (
            "Projects",
            &[("website", 48), ("build-cache", 86), ("datasets", 120)],
        ),
        ("ProgramData", &[("Package Cache", 19), ("Updates", 8)]),
    ];
    const D: &[Tree] = &[
        (
            "Games",
            &[
                ("Open World", 180),
                ("Racing", 120),
                ("Strategy", 45),
                ("Shooter", 110),
            ],
        ),
        ("Backups", &[("Laptop", 310), ("Photos", 240)]),
        ("Media", &[("Movies", 150), ("Music", 53)]),
    ];
    let mut builder = Builder::new(PathBuf::from(format!("{drive}:\\")), drive_space(drive).0);
    for (folder, children) in if drive.starts_with('C') { C } else { D } {
        builder.enter_dir(folder);
        for (name, size) in *children {
            builder.enter_dir(name);
            // Include multiple files to populate the second treemap level.
            for (index, share) in [50, 30, 15, 5].into_iter().enumerate() {
                builder.file(&format!("part-{index}.bin"), size * GIB * share / 100);
            }
            builder.leave_dir();
        }
        builder.leave_dir();
    }
    let mut state = builder.state;
    state.done = true;
    state.finished_at_ms = Some(now_ms().saturating_sub(40 * 60 * 1000));
    sort_by_size(&mut state);
    state
}

/// Sensors on a well-cooled desktop that warms up under load.
fn demo_sensors(cpu: f32, tail: f32) -> SensorMetric {
    let heat = (cpu / 100.0).clamp(0.0, 1.0);
    let fan = |name: &str, idle: f32, full: f32| FanMetric {
        name: name.to_string(),
        rpm: idle + (full - idle) * heat,
        percent: Some(35.0 + 55.0 * heat),
    };
    SensorMetric {
        cpu_c: Some(48.0 + 40.0 * heat + 4.0 * tail),
        ccd_c: vec![44.0 + 38.0 * heat, 50.0 + 40.0 * heat],
        cpu_power_w: Some(70.0 + 130.0 * heat),
        board_c: Some(29.0 + 6.0 * heat),
        fans: vec![
            fan("CPU Fan", 1400.0, 2300.0),
            fan("Chassis Fan #1", 760.0, 1500.0),
            fan("Chassis Fan #2", 760.0, 1500.0),
            FanMetric {
                name: "AIO Pump".to_string(),
                rpm: 2790.0,
                percent: Some(100.0),
            },
        ],
    }
}
