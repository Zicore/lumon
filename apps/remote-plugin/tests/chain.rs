//! Tests invitation, confirmation, data transfer and revocation on one machine, from the app host
//! through the remote extension process and TLS to the runner's uplink.
#![cfg(windows)]

use std::path::PathBuf;
use std::time::{Duration, Instant};

use mon_model::{Frame, ProcKey, ProcMeta, ProcUsage};
use mon_plugin::host::{Event, Plugin, State, is_elevated};
use mon_plugin::manifest::{FILE, Manifest, this_platform};
use mon_plugin::package::Package;
use mon_plugin::protocol::{CONTRACT_MAJOR, RemoteRequest, RemoteState};
use mon_remote::invitation::Invitation;
use mon_remote::uplink::{Describe, Tick, Uplink};

/// The host refuses to start extensions when elevated (covered by `mon-plugin` host tests).
/// GitHub's Windows runner is elevated, so `scripts/ci-host-tests-unelevated.ps1` reruns the chain
/// under a standard account.
fn elevated() -> bool {
    let elevated = is_elevated().expect("Rechte prüfbar");
    // Fail if the standard account run is elevated, or the test would silently skip.
    assert!(
        !(elevated && std::env::var_os("MON_TEST_UNELEVATED").is_some()),
        "dieser Lauf soll ohne erhöhte Rechte laufen"
    );
    if elevated {
        eprintln!("mit erhöhten Rechten startet keine Erweiterung, Test entfällt");
    }
    elevated
}

fn temp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("mon-chain-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn install(dir: &std::path::Path) -> Plugin {
    let package = dir.join("package");
    std::fs::create_dir_all(&package).unwrap();
    std::fs::copy(
        env!("CARGO_BIN_EXE_mon-plugin-remote"),
        package.join("remote.exe"),
    )
    .unwrap();
    let text = format!(
        "id=remote\nversion=0.1.0\ncontract={CONTRACT_MAJOR}\nplatform={}\nentry=remote.exe\ncapabilities=source.telemetry, network.listen\n",
        this_platform()
    );
    std::fs::write(package.join(FILE), &text).unwrap();
    let manifest = Manifest::parse(&text).unwrap();
    let measured = Package::measure(&package, &manifest).unwrap();
    let mut plugin = Plugin::new(manifest, package, measured);
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    // Use a free loopback port.
    std::fs::write(data.join("remote.txt"), "listen=127.0.0.1:0\n").unwrap();
    plugin.set_data_dir(&data);
    plugin
}

fn tick(time_ms: u64) -> Tick {
    let key = |pid| ProcKey {
        pid,
        start_time: u64::from(pid),
    };
    Tick {
        frame: Frame {
            time_ms,
            interval_s: 1.0,
            ..Frame::default()
        },
        live: vec![key(1), key(812)],
        usage: vec![
            (key(1), ProcUsage::default()),
            (key(812), ProcUsage::default()),
        ],
        metas: [(1, "systemd"), (812, "postgres")]
            .into_iter()
            .map(|(pid, name)| ProcMeta {
                key: key(pid),
                parent: None,
                parent_pid: 0,
                name: name.to_string(),
                session: 0,
                command: None,
                directory: None,
                inherited: Default::default(),
            })
            .collect(),
    }
}

thread_local! {
    static BACKLOG: std::cell::RefCell<Vec<Event>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Polls for a matching event and keeps the latest connection state in `remote`.
fn until(
    plugin: &mut Plugin,
    remote: &mut RemoteState,
    uplink: Option<&Uplink>,
    timeout: Duration,
    mut wanted: impl FnMut(&Event, &RemoteState) -> bool,
) -> Option<Event> {
    let waiting: Vec<Event> = BACKLOG.with(|backlog| backlog.borrow_mut().drain(..).collect());
    let mut waiting = waiting.into_iter();
    while let Some(event) = waiting.next() {
        if let Event::Remote(state) = &event {
            *remote = state.clone();
        }
        if wanted(&event, remote) {
            BACKLOG.with(|backlog| backlog.borrow_mut().extend(waiting));
            return Some(event);
        }
    }
    let deadline = Instant::now() + timeout;
    let mut time_ms = 1_000;
    while Instant::now() < deadline {
        if let Some(uplink) = uplink {
            time_ms += 100;
            uplink.offer(tick(time_ms));
        }
        let mut events = plugin.poll(Instant::now()).into_iter();
        while let Some(event) = events.next() {
            if let Event::Remote(state) = &event {
                *remote = state.clone();
            }
            if wanted(&event, remote) {
                // Save later events from the same poll for the next call.
                BACKLOG.with(|backlog| backlog.borrow_mut().extend(events));
                return Some(event);
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    None
}

#[test]
fn a_runner_is_invited_confirmed_shown_and_revoked_through_the_extension() {
    if elevated() {
        return;
    }
    let dir = temp("e2e");
    let mut plugin = install(&dir);
    let mut remote = RemoteState::default();
    plugin.enable(Instant::now());
    until(
        &mut plugin,
        &mut remote,
        None,
        Duration::from_secs(10),
        |_, remote| remote.listening.is_some(),
    )
    .expect("Listener");
    assert_eq!(plugin.state(), &State::Running);
    let address = remote.listening.clone().unwrap();
    assert!(address.starts_with("127.0.0.1:"), "{address}");

    plugin.request(RemoteRequest::Invite).unwrap();
    until(
        &mut plugin,
        &mut remote,
        None,
        Duration::from_secs(5),
        |_, remote| remote.invitation.is_some(),
    )
    .expect("Einladung");
    let invitation = Invitation::parse(remote.invitation.as_deref().unwrap()).unwrap();
    let runner = dir.join("runner");
    std::fs::create_dir_all(&runner).unwrap();
    std::fs::write(
        runner.join("invitation.txt"),
        format!(
            "hub={address}\npin={}\ntoken={}\n",
            invitation.hub.to_hex(),
            mon_remote::identity::hex(&invitation.token.0)
        ),
    )
    .unwrap();
    let uplink = Uplink::start(
        runner.clone(),
        Describe {
            name: "server".to_string(),
            os: "Ubuntu 26.04 LTS".to_string(),
            boot_id: "boot-1".to_string(),
            version: "test".to_string(),
            capabilities: vec!["recordings".to_string()],
            platform: "linux".to_string(),
            cpu_name: Some("Test CPU".to_string()),
            gpu_names: vec!["Test GPU".to_string()],
        },
        false,
        None,
    )
    .unwrap();

    // The candidate presents the runner's key. Only confirmation allows data through.
    until(
        &mut plugin,
        &mut remote,
        Some(&uplink),
        Duration::from_secs(15),
        |_, remote| remote.devices.iter().any(|device| device.pending),
    )
    .expect("Anwärter");
    let device = remote.devices[0].clone();
    assert_eq!(device.key, uplink.pin().short());
    assert_eq!(device.name, "server");
    plugin
        .request(RemoteRequest::Confirm {
            device: device.id,
            accept: true,
        })
        .unwrap();
    let Some(Event::Source(source)) = until(
        &mut plugin,
        &mut remote,
        Some(&uplink),
        Duration::from_secs(15),
        |event, _| matches!(event, Event::Source(_)),
    ) else {
        panic!("kein Rechner");
    };
    assert_eq!(source.index, device.id);
    assert_eq!(source.name, "server");
    assert_eq!(source.cpu_name.as_deref(), Some("Test CPU"));
    assert_eq!(source.gpu_names, ["Test GPU"]);
    let Some(Event::Update { update, .. }) = until(
        &mut plugin,
        &mut remote,
        Some(&uplink),
        Duration::from_secs(5),
        |event, _| matches!(event, Event::Update { baseline: true, .. }),
    ) else {
        panic!("keine Baseline");
    };
    assert_eq!(update.metas.len(), 2);
    until(
        &mut plugin,
        &mut remote,
        Some(&uplink),
        Duration::from_secs(5),
        |event, _| {
            matches!(
                event,
                Event::Update {
                    baseline: false,
                    ..
                }
            )
        },
    )
    .expect("Deltas");

    plugin
        .request(RemoteRequest::Revoke { device: device.id })
        .unwrap();
    let Some(Event::Offline { reason, .. }) = until(
        &mut plugin,
        &mut remote,
        Some(&uplink),
        Duration::from_secs(5),
        |event, _| matches!(event, Event::Offline { .. }),
    ) else {
        panic!("Verbindung bleibt");
    };
    assert_eq!(reason, "access revoked");
    until(
        &mut plugin,
        &mut remote,
        None,
        Duration::from_secs(3),
        |_, remote| remote.devices.is_empty(),
    )
    .expect("Gerät entfernt");

    plugin.disable();
    drop(plugin);
    drop(uplink);
    for _ in 0..50 {
        if std::fs::remove_dir_all(&dir).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// When only the app protocol rejects the data, the extension disconnects just that runner.
#[test]
fn data_the_app_would_refuse_ends_only_that_runner() {
    if elevated() {
        return;
    }
    use mon_remote::channel::RunnerChannel;
    use mon_remote::devices::Devices;
    use mon_remote::identity::Identity;
    use mon_wire::messages::{
        Frame, Hello, HubMessage, Key, RunnerBody, RunnerMessage, Update, Usage,
    };
    let dir = temp("refused-data");
    let mut plugin = install(&dir);
    let device = Identity::generate().unwrap();
    let mut devices = Devices::load(dir.join("data").join("devices.txt")).unwrap();
    let now = Instant::now();
    let id = devices
        .add_pending(device.pin(), "server", "Linux", now)
        .unwrap();
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    devices.confirm(id, now, now_ms).unwrap();
    let mut remote = RemoteState::default();
    plugin.enable(now);
    until(
        &mut plugin,
        &mut remote,
        None,
        Duration::from_secs(10),
        |_, remote| remote.listening.is_some(),
    )
    .expect("Listener");
    let hub = Identity::load_or_create(&dir.join("data").join("hub.key")).unwrap();
    let mut runner = RunnerChannel::connect(
        remote.listening.as_ref().unwrap(),
        mon_remote::tls::runner_config(hub.pin(), &device).unwrap(),
    )
    .unwrap();
    runner
        .send(&RunnerMessage {
            body: Some(RunnerBody::Hello(Hello {
                protocol: mon_wire::PROTOCOL,
                name: "server".to_string(),
                boot_id: "boot".to_string(),
                ..Hello::default()
            })),
        })
        .unwrap();
    runner
        .receive::<HubMessage>(4096, Duration::from_secs(5))
        .unwrap()
        .unwrap();
    // Each of 25 ticks contains 2,000 processes with zero values. Protobuf omits zeros, keeping the
    // wire message under 1 MiB. The app message is nearly 2 MiB, small enough for the hub's 4 MiB
    // queue but too large for the app protocol.
    let frames: Vec<Frame> = (0..25u64)
        .map(|index| Frame {
            time_ms: 1_000 + index,
            usage: (0..2000u32)
                .map(|pid| Usage {
                    key: Some(Key { pid, start_time: 1 }),
                    ..Usage::default()
                })
                .collect(),
            ..Frame::default()
        })
        .collect();
    let message = RunnerMessage {
        body: Some(RunnerBody::Update(Update {
            baseline: true,
            frames,
            ..Update::default()
        })),
    };
    assert!(mon_wire::encode(&message).is_ok(), "passt auf die Leitung");
    runner.send(&message).unwrap();
    let ended = until(
        &mut plugin,
        &mut remote,
        None,
        Duration::from_secs(10),
        |event, _| matches!(event, Event::Offline { .. }),
    );
    let Some(Event::Offline { reason, .. }) = &ended else {
        panic!("Verbindung bleibt: {:?}", plugin.state());
    };
    assert!(reason.contains("invalid data"), "{reason}");
    assert_eq!(plugin.state(), &State::Running, "{ended:?}");
    drop(runner);
    plugin.disable();
    drop(plugin);
    for _ in 0..50 {
        if std::fs::remove_dir_all(&dir).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}
