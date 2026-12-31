//! Runs the extension as a process under the app's host with synthetic session files.
#![cfg(any(windows, target_os = "linux"))]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use mon_plugin::host::{Event, Plugin, State, is_elevated};
use mon_plugin::manifest::{FILE, Manifest, this_platform};
use mon_plugin::package::Package;
use mon_plugin::protocol::{AgentProcess, AgentReport, AgentState, AgentWatch, CONTRACT_MAJOR};

const ENTRY: &str = if cfg!(windows) {
    "agents.exe"
} else {
    "agents"
};

/// The host refuses to start extensions when elevated (covered by `mon-plugin` host tests).
/// `scripts/ci-host-tests-unelevated.ps1` reruns this test under a standard account.
fn elevated() -> bool {
    let elevated = is_elevated().expect("Rechte prüfbar");
    assert!(
        !(elevated && std::env::var_os("MON_TEST_UNELEVATED").is_some()),
        "dieser Lauf soll ohne erhöhte Rechte laufen"
    );
    if elevated {
        eprintln!("mit erhöhten Rechten startet keine Erweiterung, Test entfällt");
    }
    elevated
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn install(dir: &Path) -> Plugin {
    let package = dir.join("package");
    std::fs::create_dir_all(&package).unwrap();
    std::fs::copy(env!("CARGO_BIN_EXE_mon-plugin-agents"), package.join(ENTRY)).unwrap();
    let text = format!(
        "id=agents\nversion=0.1.0\ncontract={CONTRACT_MAJOR}\nplatform={}\nentry={ENTRY}\ncapabilities=agents.sessions\n",
        this_platform()
    );
    std::fs::write(package.join(FILE), &text).unwrap();
    let manifest = Manifest::parse(&text).unwrap();
    let measured = Package::measure(&package, &manifest).unwrap();
    let mut plugin = Plugin::new(manifest, package, measured);
    plugin.set_data_dir(&dir.join("data"));
    // Keep the session files of this computer out of the test.
    for name in ["HOME", "USERPROFILE", "CLAUDE_CONFIG_DIR", "CODEX_HOME"] {
        plugin.set_env(name, &dir.join("home").to_string_lossy());
    }
    plugin
}

fn wait_for(plugin: &mut Plugin, wanted: impl Fn(&AgentReport) -> bool) -> AgentReport {
    let until = Instant::now() + Duration::from_secs(20);
    while Instant::now() < until {
        for event in plugin.poll(Instant::now()) {
            if let Event::Agents(report) = event
                && wanted(&report)
            {
                return report;
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("no matching report, state {:?}", plugin.state());
}

#[test]
fn the_extension_follows_a_session_in_a_folder_named_by_the_app() {
    if elevated() {
        return;
    }
    let dir: PathBuf =
        std::env::temp_dir().join(format!("mon-agents-chain-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let settings = dir.join("settings");
    let transcript = settings.join("projects").join("shop").join("s-1.jsonl");
    write(
        &settings.join("sessions").join("42.json"),
        r#"{"sessionId":"s-1","procStart":"900","status":"busy","statusUpdatedAt":7}"#,
    );
    let call = r#"{"type":"assistant","timestamp":"2026-01-01T10:00:00Z","message":{"id":"m1","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"SHOP_TOKEN=hidden make test"}}]}}"#;
    write(&transcript, &format!("{call}\n"));

    let mut plugin = install(&dir);
    plugin.enable(Instant::now());
    while plugin.state() == &State::Starting {
        plugin.poll(Instant::now());
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(plugin.state(), &State::Running);
    let watch = |folders| AgentWatch {
        processes: vec![AgentProcess {
            agent: "claude".to_string(),
            pid: 42,
            start_time: 900,
            sessions: Vec::new(),
        }],
        folders,
    };
    plugin
        .watch_agents(watch(vec![settings.to_string_lossy().into_owned()]))
        .unwrap();
    let report = wait_for(&mut plugin, |report| {
        report.tasks.iter().any(|task| !task.calls.is_empty())
    });
    assert_eq!(report.tasks[0].state, AgentState::Working);
    let command = report.tasks[0].calls[0].command.as_deref().unwrap();
    assert!(command.ends_with("make test") && !command.contains("hidden"));

    // The program that named the folder has ended.
    plugin.watch_agents(watch(Vec::new())).unwrap();
    let result =
        r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1"}]}}"#;
    write(&transcript, &format!("{call}\n{result}\n"));
    let report = wait_for(&mut plugin, |report| {
        report.tasks.iter().all(|task| task.calls.is_empty())
    });
    assert_eq!(report.tasks[0].session, "s-1");

    drop(plugin);
    for _ in 0..50 {
        if std::fs::remove_dir_all(&dir).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}
