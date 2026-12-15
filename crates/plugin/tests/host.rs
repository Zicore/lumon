//! Host tests that run the demo extension as a separate process.
#![cfg(any(windows, target_os = "linux"))]

use std::path::PathBuf;
use std::time::{Duration, Instant};

use mon_plugin::host::{Event, PER_POLL, Plugin, QUEUE_BYTES, State, is_elevated};
use mon_plugin::manifest::{FILE, Manifest, this_platform};
use mon_plugin::package::Package;
use mon_plugin::protocol::CONTRACT_MAJOR;

const ENTRY: &str = if cfg!(windows) { "demo.exe" } else { "demo" };

/// The host refuses to run extensions as administrator or root. GitHub's Windows runner runs
/// elevated, so [`an_elevated_host_starts_nothing`] checks this refusal there. Then
/// `scripts/ci-host-tests-unelevated.ps1` runs the process tests under a standard account.
fn elevated() -> bool {
    let elevated = is_elevated().expect("Rechte prüfbar");
    // An accidentally elevated run would skip process tests and report a false pass.
    assert!(
        !(elevated && std::env::var_os("MON_TEST_UNELEVATED").is_some()),
        "dieser Lauf soll ohne erhöhte Rechte laufen"
    );
    elevated
}

/// Creates a directory with a manifest and a copy of the demo extension. Compute digests as for a
/// release. Returns `None` when elevated (see [`elevated`]).
fn install_with(tag: &str, capabilities: &str) -> Option<(Plugin, PathBuf)> {
    if elevated() {
        eprintln!("{tag}: mit erhöhten Rechten startet keine Erweiterung, Test entfällt");
        return None;
    }
    Some(install_unchecked(tag, capabilities))
}

fn install_unchecked(tag: &str, capabilities: &str) -> (Plugin, PathBuf) {
    let dir = std::env::temp_dir().join(format!("mon-plugin-host-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::copy(env!("CARGO_BIN_EXE_mon-plugin-demo"), dir.join(ENTRY)).unwrap();
    let text = format!(
        "id=demo\nversion=0.1.0\ncontract={CONTRACT_MAJOR}\nplatform={}\nentry={ENTRY}\ncapabilities={capabilities}\n",
        this_platform()
    );
    std::fs::write(dir.join(FILE), &text).unwrap();
    let manifest = Manifest::parse(&text).unwrap();
    let package = Package::measure(&dir, &manifest).unwrap();
    (Plugin::new(manifest, dir.clone(), package), dir)
}

fn install(tag: &str) -> Option<(Plugin, PathBuf)> {
    install_with(tag, "source.telemetry")
}

/// Polls until the condition holds or the timeout expires, collecting all events.
fn poll_until(
    plugin: &mut Plugin,
    timeout: Duration,
    mut done: impl FnMut(&Plugin, &[Event]) -> bool,
) -> Vec<Event> {
    let until = Instant::now() + timeout;
    let mut events = Vec::new();
    while Instant::now() < until {
        events.extend(plugin.poll(Instant::now()));
        if done(plugin, &events) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    events
}

fn cleanup(plugin: Plugin, dir: PathBuf) {
    drop(plugin);
    // The executable may stay locked briefly.
    for _ in 0..50 {
        if std::fs::remove_dir_all(&dir).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn the_demo_reports_a_computer_with_updates_and_stops_cleanly() {
    let Some((mut plugin, dir)) = install("normal") else {
        return;
    };
    plugin.enable(Instant::now());
    let events = poll_until(&mut plugin, Duration::from_secs(10), |_, events| {
        events
            .iter()
            .filter(|event| matches!(event, Event::Update { .. }))
            .count()
            >= 2
    });
    assert_eq!(plugin.state(), &State::Running);
    assert!(events.iter().any(|event| matches!(
        event,
        Event::Source(source) if source.name == "demo-server"
    )));
    assert!(events.iter().any(|event| matches!(
        event,
        Event::Update { baseline: true, update, .. } if update.metas.len() == 4
    )));
    let pid = plugin.pid().unwrap();
    let started = Instant::now();
    let offline = plugin.disable();
    assert!(
        started.elapsed() < Duration::from_millis(100),
        "Ausschalten wartet nicht"
    );
    assert!(!plugin.enabled());
    assert!(matches!(
        offline.as_slice(),
        [Event::Offline { source: 0, .. }]
    ));
    // The extension exits on request well before the deadline.
    poll_until(&mut plugin, Duration::from_secs(2), |plugin, _| {
        plugin.state() == &State::Off
    });
    assert_eq!(plugin.state(), &State::Off);
    assert!(plugin.pid().is_none());
    assert!(!process_alive(pid), "Prozess beendet");
    cleanup(plugin, dir);
}

#[test]
fn a_crash_is_restarted_after_a_pause_and_given_up_after_three() {
    let Some((mut plugin, dir)) = install("crash") else {
        return;
    };
    plugin.set_env("MON_PLUGIN_DEMO_MODE", "crash");
    let start = Instant::now();
    plugin.enable(start);
    poll_until(&mut plugin, Duration::from_secs(5), |plugin, _| {
        matches!(plugin.state(), State::Restarting { .. })
    });
    let State::Restarting { at, reason } = plugin.state().clone() else {
        panic!("{:?}", plugin.state());
    };
    assert!(reason.contains("ended"), "{reason}");
    assert!(
        at >= start + Duration::from_millis(900),
        "erst nach einer Pause"
    );
    // Advance time without waiting. After three restarts, the extension stays off.
    let mut now = at;
    for _ in 0..20 {
        plugin.poll(now);
        std::thread::sleep(Duration::from_millis(100));
        plugin.poll(now);
        if let State::Failed(_) = plugin.state() {
            break;
        }
        if let State::Restarting { at, .. } = plugin.state() {
            now = *at;
        }
    }
    let State::Failed(reason) = plugin.state() else {
        panic!("{:?}", plugin.state());
    };
    assert!(reason.contains("gave up after 3 restarts"), "{reason}");
    // Enabling the extension resets the counter.
    plugin.enable(Instant::now());
    assert!(matches!(plugin.state(), State::Starting));
    cleanup(plugin, dir);
}

#[test]
fn no_handshake_no_heartbeat_and_garbage_end_the_extension() {
    for (mode, expected, timeout) in [
        ("silent", "no handshake", 8),
        ("garbage", "invalid message", 5),
        ("deaf", "not responding", 12),
    ] {
        let Some((mut plugin, dir)) = install(mode) else {
            return;
        };
        plugin.set_env("MON_PLUGIN_DEMO_MODE", mode);
        plugin.enable(Instant::now());
        poll_until(&mut plugin, Duration::from_secs(timeout), |plugin, _| {
            matches!(plugin.state(), State::Restarting { .. })
        });
        match plugin.state() {
            State::Restarting { reason, .. } => {
                assert!(reason.contains(expected), "{mode}: {reason}")
            }
            other => panic!("{mode}: {other:?}"),
        }
        cleanup(plugin, dir);
    }
}

#[test]
fn the_extension_cannot_start_children() {
    let Some((mut plugin, dir)) = install("spawn") else {
        return;
    };
    plugin.set_env("MON_PLUGIN_DEMO_MODE", "spawn");
    plugin.enable(Instant::now());
    let events = poll_until(&mut plugin, Duration::from_secs(10), |_, events| {
        events
            .iter()
            .any(|event| matches!(event, Event::Offline { .. }))
    });
    let reason = events
        .iter()
        .find_map(|event| match event {
            Event::Offline { reason, .. } => Some(reason.clone()),
            _ => None,
        })
        .expect("Ergebnis des Startversuchs");
    // Only one process is allowed. Windows reports a Job Object quota error (1816) and Linux
    // seccomp denies creation (EPERM).
    let expected = if cfg!(windows) {
        "os error 1816"
    } else {
        "os error 1)"
    };
    assert!(reason.contains(expected), "{reason}");
    cleanup(plugin, dir);
}

#[test]
fn turning_off_returns_at_once_and_ends_a_silent_extension_after_the_grace() {
    let Some((mut plugin, dir)) = install("stop-silent") else {
        return;
    };
    plugin.set_env("MON_PLUGIN_DEMO_MODE", "silent");
    plugin.enable(Instant::now());
    std::thread::sleep(Duration::from_millis(100));
    let pid = plugin.pid().unwrap();
    let started = Instant::now();
    plugin.disable();
    assert!(started.elapsed() < Duration::from_millis(100));
    assert!(matches!(plugin.state(), State::Stopping { .. }));
    poll_until(&mut plugin, Duration::from_secs(4), |plugin, _| {
        plugin.state() == &State::Off
    });
    assert_eq!(plugin.state(), &State::Off);
    std::thread::sleep(Duration::from_millis(200));
    assert!(!process_alive(pid));
    cleanup(plugin, dir);
}

#[test]
fn a_changed_program_or_manifest_does_not_start() {
    let Some((mut plugin, dir)) = install("changed") else {
        return;
    };
    std::fs::OpenOptions::new()
        .append(true)
        .open(dir.join(ENTRY))
        .and_then(|mut file| std::io::Write::write_all(&mut file, b"changed"))
        .unwrap();
    plugin.enable(Instant::now());
    let State::Failed(reason) = plugin.state() else {
        panic!("{:?}", plugin.state());
    };
    assert!(reason.contains("differs from this release"), "{reason}");
    cleanup(plugin, dir);

    let Some((mut plugin, dir)) = install("changed-manifest") else {
        return;
    };
    let text = std::fs::read_to_string(dir.join(FILE)).unwrap();
    std::fs::write(dir.join(FILE), text.replace("0.1.0", "0.1.1")).unwrap();
    plugin.enable(Instant::now());
    assert!(matches!(plugin.state(), State::Failed(reason) if reason.contains("differs")));
    cleanup(plugin, dir);
}

#[test]
fn computers_need_the_telemetry_capability() {
    let Some((mut plugin, dir)) = install_with("capability", "network.listen") else {
        return;
    };
    plugin.enable(Instant::now());
    let events = poll_until(&mut plugin, Duration::from_secs(5), |plugin, _| {
        matches!(plugin.state(), State::Restarting { .. })
    });
    assert!(events.is_empty(), "{events:?}");
    let State::Restarting { reason, .. } = plugin.state() else {
        panic!("{:?}", plugin.state());
    };
    assert!(reason.contains("source.telemetry"), "{reason}");
    cleanup(plugin, dir);
}

#[test]
fn a_flood_stays_within_the_queue_budget_and_each_poll_takes_a_bounded_share() {
    let Some((mut plugin, dir)) = install("flood") else {
        return;
    };
    plugin.set_env("MON_PLUGIN_DEMO_MODE", "flood");
    plugin.enable(Instant::now());
    // The extension writes more than the queue can hold, so the host pauses reads.
    std::thread::sleep(Duration::from_millis(1500));
    assert!(plugin.backlog());
    let queued = plugin.queued_bytes();
    assert!(queued <= QUEUE_BYTES + 1024 * 1024, "{queued} Bytes warten");
    assert!(queued > QUEUE_BYTES / 2, "{queued}: die Flut kommt an");
    let events = plugin.poll(Instant::now());
    assert!(events.len() <= PER_POLL, "{}", events.len());
    // Drain the queue in bounded steps without marking the extension as faulty.
    let mut updates = 0;
    let until = Instant::now() + Duration::from_secs(30);
    while Instant::now() < until {
        updates += plugin
            .poll(Instant::now())
            .iter()
            .filter(|event| matches!(event, Event::Update { .. }))
            .count();
        if !plugin.backlog() && updates >= 200 {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(updates >= 200, "{updates}");
    assert!(
        matches!(plugin.state(), State::Running),
        "{:?}",
        plugin.state()
    );
    cleanup(plugin, dir);
}

#[test]
fn an_elevated_host_starts_nothing() {
    if !elevated() {
        return;
    }
    let (mut plugin, dir) = install_unchecked("elevated", "source.telemetry");
    plugin.enable(Instant::now());
    let State::Failed(reason) = plugin.state() else {
        panic!("{:?}", plugin.state());
    };
    assert!(reason.contains("extensions start only without"), "{reason}");
    assert!(plugin.pid().is_none());
    cleanup(plugin, dir);
}

#[test]
fn ending_the_host_ends_the_extension() {
    let Some((mut plugin, dir)) = install("drop") else {
        return;
    };
    plugin.enable(Instant::now());
    poll_until(&mut plugin, Duration::from_secs(10), |plugin, _| {
        plugin.state() == &State::Running
    });
    let pid = plugin.pid().unwrap();
    drop(plugin);
    assert!(!process_alive(pid));
    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(windows)]
fn process_alive(pid: u32) -> bool {
    std::process::Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH"])
        .output()
        .map(|output| String::from_utf8_lossy(&output.stdout).contains(&pid.to_string()))
        .unwrap_or(false)
}

/// Whether the process is alive. An unreaped zombie counts as dead.
#[cfg(target_os = "linux")]
fn process_alive(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
        stat.rsplit_once(')')
            .and_then(|(_, rest)| rest.trim_start().chars().next())
            .is_some_and(|state| state != 'Z' && state != 'X')
    })
}

/// Helper for the following test. Holds an extension, reports its PID and waits for the test to
/// kill the helper.
#[cfg(target_os = "linux")]
#[test]
fn host_helper_holds_an_extension() {
    if std::env::var_os("MON_HOST_HELPER").is_none() {
        return;
    }
    let Some((mut plugin, _dir)) = install("abort") else {
        return;
    };
    // Start on a short-lived thread. The extension must survive that thread and exit with the
    // host.
    std::thread::scope(|scope| {
        scope.spawn(|| plugin.enable(Instant::now()));
    });
    poll_until(&mut plugin, Duration::from_secs(10), |plugin, _| {
        plugin.state() == &State::Running
    });
    println!("PLUGIN_PID={}", plugin.pid().unwrap());
    std::thread::sleep(Duration::from_secs(60));
}

/// The extension exits even if SIGKILL terminates the host.
#[cfg(target_os = "linux")]
#[test]
fn a_killed_host_takes_the_extension_with_it() {
    use std::io::{BufRead, BufReader};
    // As root, the helper starts no extension and reports no PID.
    if elevated() {
        return;
    }
    let mut host = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "host_helper_holds_an_extension", "--nocapture"])
        .env("MON_HOST_HELPER", "1")
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = host.stdout.take().unwrap();
    let pid: u32 = BufReader::new(stdout)
        .lines()
        .map_while(Result::ok)
        .find_map(|line| line.strip_prefix("PLUGIN_PID=")?.trim().parse().ok())
        .expect("PID der Erweiterung");
    assert!(process_alive(pid));
    host.kill().unwrap();
    host.wait().unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    while process_alive(pid) && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        !process_alive(pid),
        "Erweiterung lebt nach dem Ende des Hosts weiter"
    );
}
