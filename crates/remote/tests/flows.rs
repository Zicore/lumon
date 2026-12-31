//! End-to-end tests over real localhost connections cover pairing, data transfer, revocation and
//! expected failures.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use mon_model::{Frame, ProcKey, ProcMeta, ProcUsage};
use mon_remote::channel::RunnerChannel;
use mon_remote::devices::Devices;
use mon_remote::hub::{BEFORE_ADMISSION, Event, Hub};
use mon_remote::identity::{Identity, Pin};
use mon_remote::invitation::Invitation;
use mon_remote::uplink::{Answer, Describe, Status, Tick, Uplink};
use mon_wire::convert::{HistoryChunk, history_footprint};
use mon_wire::messages::{
    Enroll, Hello, HistoryKind, HistoryQuery, HubBody, HubMessage, Reason, RunnerBody,
    RunnerMessage,
};

fn temp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("mon-remote-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn local() -> SocketAddr {
    "127.0.0.1:0".parse().unwrap()
}

fn hub(dir: &std::path::Path) -> (Hub, Receiver<Event>) {
    let identity = Identity::load_or_create(&dir.join("hub.key")).unwrap();
    let devices = Devices::load(dir.join("devices.txt")).unwrap();
    let (sender, events) = channel();
    (
        Hub::start(local(), &identity, devices, sender).unwrap(),
        events,
    )
}

fn describe() -> Describe {
    Describe {
        name: "server".to_string(),
        os: "Ubuntu 26.04 LTS".to_string(),
        boot_id: "boot-1".to_string(),
        version: "test".to_string(),
        capabilities: vec!["recordings".to_string()],
        platform: "linux".to_string(),
        cpu_name: Some("AMD Ryzen 9 5950X 16-Core Processor".to_string()),
        gpu_names: vec!["NVIDIA GeForce RTX 4090".to_string()],
    }
}

fn invite(runner: &std::path::Path, hub: &Hub, invitation: &Invitation) {
    std::fs::write(
        runner.join("invitation.txt"),
        format!(
            "hub=127.0.0.1:{}\npin={}\ntoken={}\n",
            hub.address().port(),
            invitation.hub.to_hex(),
            mon_remote::identity::hex(&invitation.token.0)
        ),
    )
    .unwrap();
}

fn tick(time_ms: u64, names: &[(u32, &str)]) -> Tick {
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
        live: names.iter().map(|(pid, _)| key(*pid)).collect(),
        usage: names
            .iter()
            .map(|(pid, _)| (key(*pid), ProcUsage::default()))
            .collect(),
        metas: names
            .iter()
            .map(|(pid, name)| ProcMeta {
                key: key(*pid),
                parent: None,
                parent_pid: 0,
                name: name.to_string(),
                session: 0,
                command: Some("secret --token".to_string()),
                directory: Some("/home/someone/project".to_string()),
                inherited: Default::default(),
            })
            .collect(),
    }
}

/// Waits for a matching event and collects other events in `seen`.
fn wait_for(
    events: &Receiver<Event>,
    timeout: Duration,
    mut wanted: impl FnMut(&Event) -> bool,
) -> Option<Event> {
    let until = Instant::now() + timeout;
    while let Some(remaining) = until.checked_duration_since(Instant::now()) {
        match events.recv_timeout(remaining) {
            Ok(event) if wanted(&event) => return Some(event),
            Ok(_) => {}
            Err(_) => return None,
        }
    }
    None
}

fn wait_status(uplink: &Uplink, timeout: Duration, wanted: impl Fn(&Status) -> bool) -> Status {
    let until = Instant::now() + timeout;
    loop {
        let status = uplink.status();
        if wanted(&status) || Instant::now() > until {
            return status;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn pairing_confirmation_data_and_revocation_end_to_end() {
    let dir = temp("e2e");
    let (hub, events) = hub(&dir.join("hub"));
    let runner = dir.join("runner");
    std::fs::create_dir_all(&runner).unwrap();
    let invitation = hub.invite().unwrap();
    invite(&runner, &hub, &invitation);
    let uplink = Uplink::start(runner.clone(), describe(), false, None).unwrap();
    uplink.offer(tick(1000, &[(1, "systemd"), (812, "postgres")]));

    // Redeeming the invitation registers the runner's exact key as pending. No data flows yet.
    wait_for(&events, Duration::from_secs(10), |event| {
        matches!(event, Event::Devices)
    })
    .expect("Anwärter");
    let (admitted, pending) = hub.devices();
    assert!(admitted.is_empty());
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].pin, uplink.pin());
    assert_eq!(pending[0].name, "server");
    wait_status(&uplink, Duration::from_secs(5), |status| {
        *status == Status::WaitingForConfirmation
    });
    assert!(
        !runner.join("invitation.txt").exists(),
        "Einladung verbraucht"
    );
    assert!(runner.join("hub.txt").exists());

    hub.confirm(pending[0].id, true).unwrap();
    let Some(Event::Connected { id, hello }) =
        wait_for(&events, Duration::from_secs(15), |event| {
            matches!(event, Event::Connected { .. })
        })
    else {
        panic!("keine Verbindung");
    };
    assert_eq!(id, pending[0].id);
    assert_eq!(hello.boot_id, "boot-1");
    assert_eq!(
        hello.cpu_name.as_deref(),
        Some("AMD Ryzen 9 5950X 16-Core Processor")
    );
    let Some(Event::Update { update, .. }) = wait_for(&events, Duration::from_secs(5), |event| {
        matches!(event, Event::Update { .. })
    }) else {
        panic!("keine Baseline");
    };
    assert!(update.baseline);
    assert_eq!(update.metas.len(), 2);
    assert!(
        update
            .metas
            .iter()
            .all(|meta| meta.command.is_none() && meta.directory.is_none()),
        "Kommandozeilen nur nach Freigabe"
    );
    assert_eq!(
        wait_status(&uplink, Duration::from_secs(2), |status| *status
            == Status::Connected),
        Status::Connected
    );

    // A delta for a new process includes only that process's metadata.
    uplink.offer(tick(
        2000,
        &[(1, "systemd"), (812, "postgres"), (903, "nginx")],
    ));
    let Some(Event::Update { update, .. }) = wait_for(
        &events,
        Duration::from_secs(5),
        |event| matches!(event, Event::Update { update, .. } if !update.baseline),
    ) else {
        panic!("kein Delta");
    };
    assert_eq!(update.seq, 1);
    assert_eq!(update.metas.len(), 1);
    assert_eq!(update.metas[0].name, "nginx");
    assert_eq!(update.live.len(), 3);
    assert_eq!(hub.connected(), vec![id]);

    // Revocation closes the active connection and survives a hub restart.
    let revoked = Instant::now();
    hub.revoke(id).unwrap();
    let Some(Event::Disconnected { reason, .. }) =
        wait_for(&events, Duration::from_secs(5), |event| {
            matches!(event, Event::Disconnected { .. })
        })
    else {
        panic!("Verbindung bleibt offen");
    };
    assert_eq!(reason, "access revoked");
    assert!(
        revoked.elapsed() < Duration::from_secs(3),
        "{:?}",
        revoked.elapsed()
    );
    let status = wait_status(
        &uplink,
        Duration::from_secs(5),
        |status| matches!(status, Status::Offline(reason) if reason.contains("revoked")),
    );
    assert!(
        matches!(&status, Status::Offline(reason) if reason.contains("revoked")),
        "{status:?}"
    );
    drop(hub);
    let (hub, _events) = self::hub(&dir.join("hub"));
    assert!(hub.devices().0.is_empty());
    drop(uplink);
    let _ = std::fs::remove_dir_all(dir);
}

fn hello() -> RunnerMessage {
    RunnerMessage {
        body: Some(RunnerBody::Hello(Hello {
            protocol: mon_wire::PROTOCOL,
            name: "x".to_string(),
            ..Hello::default()
        })),
    }
}

fn answer(channel: &mut RunnerChannel) -> Option<HubBody> {
    channel
        .receive::<HubMessage>(4096, Duration::from_secs(5))
        .ok()
        .flatten()
        .and_then(|message| message.body)
}

fn enroll(token: [u8; 32]) -> RunnerMessage {
    RunnerMessage {
        body: Some(RunnerBody::Enroll(Enroll {
            token: token.to_vec(),
            name: "server".to_string(),
            os: "Linux".to_string(),
        })),
    }
}

fn connect(hub: &Hub, pin: Pin, device: &Identity) -> std::io::Result<RunnerChannel> {
    RunnerChannel::connect(
        &format!("127.0.0.1:{}", hub.address().port()),
        mon_remote::tls::runner_config(pin, device).unwrap(),
    )
}

#[test]
fn a_wrong_hub_never_sees_the_token_and_a_token_works_once() {
    let dir = temp("wrong-hub");
    let (hub, _events) = hub(&dir);
    let invitation = hub.invite().unwrap();
    let device = Identity::generate().unwrap();
    // A pin mismatch fails the handshake before any application data is sent.
    let other = Identity::generate().unwrap().pin();
    assert!(connect(&hub, other, &device).is_err());
    // The token remains valid at the real hub for one use only.
    let mut channel = connect(&hub, hub.pin(), &device).unwrap();
    channel.send(&enroll(invitation.token.0)).unwrap();
    assert!(matches!(answer(&mut channel), Some(HubBody::Enrolled(_))));
    let mut again = connect(&hub, hub.pin(), &Identity::generate().unwrap()).unwrap();
    again.send(&enroll(invitation.token.0)).unwrap();
    assert!(matches!(
        answer(&mut again),
        Some(HubBody::Refused(refused)) if refused.reason == Reason::Invitation as i32
    ));
    // A pending device cannot send data and receives only a request to wait.
    let mut waiting = connect(&hub, hub.pin(), &device).unwrap();
    waiting.send(&hello()).unwrap();
    assert!(matches!(
        answer(&mut waiting),
        Some(HubBody::Refused(refused)) if refused.reason == Reason::Pending as i32
    ));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn unknown_devices_and_oversized_or_wrong_first_messages_are_refused() {
    let dir = temp("unknown");
    let (hub, _events) = hub(&dir);
    let device = Identity::generate().unwrap();
    let mut channel = connect(&hub, hub.pin(), &device).unwrap();
    channel.send(&hello()).unwrap();
    assert!(matches!(
        answer(&mut channel),
        Some(HubBody::Refused(refused)) if refused.reason == Reason::NotAdmitted as i32
    ));
    // Before approval, an oversized message alone closes the connection.
    let mut large = connect(&hub, hub.pin(), &device).unwrap();
    large
        .send(&RunnerMessage {
            body: Some(RunnerBody::Enroll(Enroll {
                token: vec![0; BEFORE_ADMISSION],
                ..Enroll::default()
            })),
        })
        .unwrap();
    assert_eq!(answer(&mut large), None);
    // An update before registration violates the protocol.
    let mut update = connect(&hub, hub.pin(), &device).unwrap();
    update
        .send(&RunnerMessage {
            body: Some(RunnerBody::Update(mon_wire::messages::Update::default())),
        })
        .unwrap();
    assert!(matches!(
        answer(&mut update),
        Some(HubBody::Refused(refused)) if refused.reason == Reason::Protocol as i32
    ));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_gap_in_the_sequence_asks_for_a_new_baseline_and_drops_deltas_until_then() {
    let dir = temp("gap");
    let (hub, events) = hub(&dir);
    let device = Identity::generate().unwrap();
    let invitation = hub.invite().unwrap();
    let mut channel = connect(&hub, hub.pin(), &device).unwrap();
    channel.send(&enroll(invitation.token.0)).unwrap();
    assert!(matches!(answer(&mut channel), Some(HubBody::Enrolled(_))));
    let id = hub.devices().1[0].id;
    hub.confirm(id, true).unwrap();
    let mut channel = connect(&hub, hub.pin(), &device).unwrap();
    channel.send(&hello()).unwrap();
    assert!(matches!(answer(&mut channel), Some(HubBody::Welcome(_))));
    let update = |seq, baseline| RunnerMessage {
        body: Some(RunnerBody::Update(mon_wire::messages::Update {
            seq,
            baseline,
            ..Default::default()
        })),
    };
    // Discard the initial delta without a baseline. Then send a baseline, a delta and a gap.
    for (seq, baseline) in [(0, false), (1, true), (2, false), (5, false), (6, false)] {
        channel.send(&update(seq, baseline)).unwrap();
    }
    let mut accepted = Vec::new();
    while let Some(Event::Update { update, .. }) =
        wait_for(&events, Duration::from_secs(2), |event| {
            matches!(event, Event::Update { .. })
        })
    {
        accepted.push(update.seq);
    }
    assert_eq!(accepted, vec![1, 2]);
    assert!(matches!(answer(&mut channel), Some(HubBody::Resync(_))));
    channel.send(&update(7, true)).unwrap();
    let Some(Event::Update { update, .. }) = wait_for(&events, Duration::from_secs(2), |event| {
        matches!(event, Event::Update { .. })
    }) else {
        panic!("Baseline nach der Lücke");
    };
    assert_eq!((update.seq, update.baseline), (7, true));
    let _ = std::fs::remove_dir_all(dir);
}

/// Hub with one preapproved device.
fn hub_with(device: &Identity) -> (Hub, Receiver<Event>, u32) {
    let mut devices = Devices::in_memory();
    let now = Instant::now();
    let id = devices
        .add_pending(device.pin(), "server", "Linux", now)
        .unwrap();
    devices.confirm(id, now, now_ms()).unwrap();
    let (sender, events) = channel();
    let hub = Hub::start(local(), &Identity::generate().unwrap(), devices, sender).unwrap();
    (hub, events, id)
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

fn welcomed(hub: &Hub, device: &Identity, boot: &str) -> RunnerChannel {
    let mut channel = connect(hub, hub.pin(), device).unwrap();
    channel
        .send(&RunnerMessage {
            body: Some(RunnerBody::Hello(Hello {
                protocol: mon_wire::PROTOCOL,
                name: "server".to_string(),
                boot_id: boot.to_string(),
                ..Hello::default()
            })),
        })
        .unwrap();
    assert!(matches!(answer(&mut channel), Some(HubBody::Welcome(_))));
    channel
}

#[test]
fn a_replaced_connection_publishes_nothing_after_the_new_one_is_announced() {
    let device = Identity::generate().unwrap();
    let (hub, events, _) = hub_with(&device);
    let mut old = welcomed(&hub, &device, "old-boot");
    assert!(matches!(
        events.recv_timeout(Duration::from_secs(2)).unwrap(),
        Event::Connected { .. }
    ));
    let _new = welcomed(&hub, &device, "new-boot");
    assert!(matches!(
        events.recv_timeout(Duration::from_secs(2)).unwrap(),
        Event::Connected { hello, .. } if hello.boot_id == "new-boot"
    ));
    // The old connection is still waiting on a read when the runner sends a baseline.
    let _ = old.send(&RunnerMessage {
        body: Some(RunnerBody::Update(mon_wire::messages::Update {
            baseline: true,
            ..Default::default()
        })),
    });
    let late = wait_for(&events, Duration::from_millis(1500), |event| {
        matches!(event, Event::Update { .. })
    });
    assert!(late.is_none(), "{late:?}");
}

#[test]
fn invalid_data_ends_only_the_connection_that_sent_it() {
    let device = Identity::generate().unwrap();
    let (hub, events, id) = hub_with(&device);
    let mut channel = welcomed(&hub, &device, "boot");
    let key = mon_wire::messages::Key {
        pid: 1,
        start_time: 1,
    };
    channel
        .send(&RunnerMessage {
            body: Some(RunnerBody::Update(mon_wire::messages::Update {
                baseline: true,
                live: vec![key, key],
                ..Default::default()
            })),
        })
        .unwrap();
    let Some(Event::Disconnected { reason, .. }) =
        wait_for(&events, Duration::from_secs(3), |event| {
            matches!(event, Event::Disconnected { .. })
        })
    else {
        panic!("Verbindung bleibt");
    };
    assert!(reason.contains("twice"), "{reason}");
    // The device remains approved and reconnects with valid data.
    let _again = welcomed(&hub, &device, "boot");
    assert!(hub.devices().0.iter().any(|known| known.id == id));
}

#[test]
fn cheap_empty_elements_are_refused_before_they_are_allocated() {
    let device = Identity::generate().unwrap();
    let (hub, events, id) = hub_with(&device);
    let mut channel = welcomed(&hub, &device, "boot");
    // Just under 1 MiB of empty ticks would occupy over 100 MiB after decoding.
    let message = RunnerMessage {
        body: Some(RunnerBody::Update(mon_wire::messages::Update {
            baseline: true,
            frames: vec![mon_wire::messages::Frame::default(); 500_000],
            ..Default::default()
        })),
    };
    channel.send(&message).unwrap();
    let Some(Event::Disconnected { reason, .. }) =
        wait_for(&events, Duration::from_secs(5), |event| {
            matches!(event, Event::Disconnected { .. })
        })
    else {
        panic!("Verbindung bleibt");
    };
    assert!(reason.contains("frames"), "{reason}");
    let _again = welcomed(&hub, &device, "boot");
    assert!(hub.devices().0.iter().any(|known| known.id == id));
}

/// Pairs a real uplink with this recording and waits for it to connect.
fn paired(
    tag: &str,
    history: Option<mon_remote::uplink::HistorySource>,
) -> (PathBuf, Hub, Receiver<Event>, Uplink, u32) {
    let dir = temp(tag);
    let (hub, events) = hub(&dir.join("hub"));
    let runner = dir.join("runner");
    std::fs::create_dir_all(&runner).unwrap();
    invite(&runner, &hub, &hub.invite().unwrap());
    let uplink = Uplink::start(runner, describe(), false, history).unwrap();
    uplink.offer(tick(1000, &[(1, "systemd")]));
    wait_for(&events, Duration::from_secs(10), |event| {
        matches!(event, Event::Devices)
    })
    .expect("Anwärter");
    let pending = hub.devices().1;
    hub.confirm(pending[0].id, true).unwrap();
    let Some(Event::Connected { id, .. }) = wait_for(&events, Duration::from_secs(15), |event| {
        matches!(event, Event::Connected { .. })
    }) else {
        panic!("keine Verbindung");
    };
    (dir, hub, events, uplink, id)
}

fn query(id: u64, from_ms: u64, to_ms: u64, kind: HistoryKind) -> HistoryQuery {
    HistoryQuery {
        id,
        from_ms,
        to_ms,
        kind: kind as i32,
    }
}

/// When queries change rapidly, only one reader runs at a time. Superseded readers stop and only
/// the last query receives a response.
#[test]
fn replaced_queries_never_read_in_parallel_and_only_the_last_is_answered() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let active = std::sync::Arc::new(AtomicUsize::new(0));
    let peak = std::sync::Arc::new(AtomicUsize::new(0));
    let started = std::sync::Arc::new(AtomicUsize::new(0));
    let source: mon_remote::uplink::HistorySource = {
        let (active, peak, started) = (active.clone(), peak.clone(), started.clone());
        std::sync::Arc::new(move |from, _, _, answer: &Answer| {
            started.fetch_add(1, Ordering::SeqCst);
            let count = active.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(count, Ordering::SeqCst);
            // Keep reading until cancellation or a two-second timeout.
            let until = Instant::now() + Duration::from_secs(2);
            while answer.wanted() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(10));
            }
            if answer.wanted() {
                answer.send(HistoryChunk {
                    boot_id: "boot-1".to_string(),
                    frames: vec![heavy_frame(from, 1)],
                    ..HistoryChunk::default()
                });
            }
            active.fetch_sub(1, Ordering::SeqCst);
        })
    };
    let (dir, hub, events, uplink, device) = paired("history-workers", Some(source));
    for id in 1..=8 {
        hub.query_history(device, query(id, 0, 600_000, HistoryKind::Period))
            .unwrap();
        std::thread::sleep(Duration::from_millis(30));
    }
    let parts = answer_parts(&events, 8);
    assert_eq!(parts.iter().map(|part| part.frames.len()).sum::<usize>(), 1);
    assert_eq!(peak.load(Ordering::SeqCst), 1, "Leser liefen gleichzeitig");
    assert!(started.load(Ordering::SeqCst) <= 8);
    // No late parts from earlier queries.
    std::thread::sleep(Duration::from_millis(300));
    while let Ok(event) = events.try_recv() {
        if let Event::History { chunk, .. } = event {
            panic!("Teil für Abfrage {}", chunk.id);
        }
    }
    drop(uplink);
    drop(hub);
    let _ = std::fs::remove_dir_all(dir);
}

/// Collect every part through the final one. A disconnect fails the test.
fn answer_parts(events: &Receiver<Event>, query: u64) -> Vec<HistoryChunk> {
    let mut parts = Vec::new();
    let until = Instant::now() + Duration::from_secs(20);
    while let Some(remaining) = until.checked_duration_since(Instant::now()) {
        match events.recv_timeout(remaining) {
            Ok(Event::History { chunk, .. }) if chunk.id == query => {
                let last = chunk.last;
                parts.push(chunk);
                if last {
                    return parts;
                }
            }
            Ok(Event::Disconnected { reason, .. }) => panic!("Verbindung beendet: {reason}"),
            Ok(_) => {}
            Err(_) => break,
        }
    }
    panic!("Antwort unvollständig nach {} Teilen", parts.len());
}

fn heavy_frame(time_ms: u64, processes: u32) -> Frame {
    Frame {
        time_ms,
        interval_s: 1.0,
        usage: (0..processes)
            .map(|pid| {
                (
                    ProcKey {
                        pid,
                        start_time: u64::from(pid) * 7,
                    },
                    ProcUsage {
                        cpu_percent: 1.25,
                        private_bytes: 123_456_789,
                        threads: 12,
                        ..ProcUsage::default()
                    },
                )
            })
            .collect(),
        ..Frame::default()
    }
}

#[test]
fn history_comes_from_the_runner_per_boot_in_bounded_parts_without_commands() {
    let source: mon_remote::uplink::HistorySource =
        std::sync::Arc::new(|from: u64, _to: u64, overview: bool, answer: &Answer| {
            if overview {
                answer.send(HistoryChunk {
                    boot_id: "boot-1".to_string(),
                    buckets: (0..3)
                        .map(|minute| mon_wire::convert::HistoryBucket {
                            time_ms: from + minute * 60_000,
                            cpu_percent: Some(10.0),
                            memory_percent: None,
                        })
                        .collect(),
                    ..HistoryChunk::default()
                });
                return;
            }
            answer.send(HistoryChunk {
                boot_id: "boot-0".to_string(),
                frames: vec![heavy_frame(from, 2), heavy_frame(from + 1000, 2)],
                ..HistoryChunk::default()
            });
            answer.send(HistoryChunk {
                boot_id: "boot-1".to_string(),
                // With many processes per tick, splitting by count alone would produce a part
                // over 1 MiB.
                frames: (0..120)
                    .map(|tick| heavy_frame(from + 60_000 + tick * 1000, 800))
                    .collect(),
                metas: vec![ProcMeta {
                    key: ProcKey {
                        pid: 1,
                        start_time: 0,
                    },
                    parent: None,
                    parent_pid: 0,
                    name: "systemd".to_string(),
                    session: 0,
                    command: Some("secret --token".to_string()),
                    directory: Some("/home/someone".to_string()),
                    inherited: Default::default(),
                }],
                ..HistoryChunk::default()
            });
        });
    let (dir, hub, events, uplink, id) = paired("history", Some(source));

    hub.query_history(id, query(7, 0, 600_000, HistoryKind::Period))
        .unwrap();
    let parts = answer_parts(&events, 7);
    assert!(parts.len() > 3, "{} Teile", parts.len());
    assert!(parts.iter().rev().skip(1).all(|part| !part.last));
    assert!(
        parts
            .iter()
            .all(|part| history_footprint(part) <= mon_remote::uplink::PART_FOOTPRINT)
    );
    let frames = |boot: &str| -> usize {
        parts
            .iter()
            .filter(|part| part.boot_id == boot)
            .map(|part| part.frames.len())
            .sum()
    };
    assert_eq!((frames("boot-0"), frames("boot-1")), (2, 120));
    let metas: Vec<&ProcMeta> = parts.iter().flat_map(|part| &part.metas).collect();
    assert_eq!(metas.len(), 1);
    assert!(metas[0].command.is_none() && metas[0].directory.is_none());
    assert!(parts.iter().all(|part| part.note.is_empty()));

    // Preserve missing memory readings in the minute overview.
    hub.query_history(id, query(8, 0, 3_600_000, HistoryKind::Overview))
        .unwrap();
    let parts = answer_parts(&events, 8);
    assert_eq!(parts.len(), 1);
    assert_eq!(parts[0].buckets.len(), 3);
    assert!(
        parts[0]
            .buckets
            .iter()
            .all(|bucket| bucket.memory_percent.is_none())
    );

    // Reject an excessive time range with a reason before reading the recording.
    hub.query_history(id, query(9, 0, 3_600_000, HistoryKind::Period))
        .unwrap();
    let parts = answer_parts(&events, 9);
    assert_eq!(parts[0].note, "period not accepted");
    drop(uplink);
    drop(hub);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_large_answer_is_cut_visibly_and_the_connection_stays() {
    let source: mon_remote::uplink::HistorySource =
        std::sync::Arc::new(|from: u64, _to: u64, _overview: bool, answer: &Answer| {
            // Send one part at a time as the runner does. Stop after truncation.
            for start in (0..600).step_by(20) {
                let sent = answer.send(HistoryChunk {
                    boot_id: "boot-1".to_string(),
                    frames: (start..start + 20)
                        .map(|tick| heavy_frame(from + tick * 1000, 1500))
                        .collect(),
                    ..HistoryChunk::default()
                });
                if !sent {
                    assert!(!answer.wanted());
                    return;
                }
            }
            panic!("die Antwort wurde nicht gekürzt");
        });
    let (dir, hub, events, uplink, id) = paired("history-cut", Some(source));
    hub.query_history(id, query(1, 0, 600_000, HistoryKind::Period))
        .unwrap();
    let parts = answer_parts(&events, 1);
    let last = parts.last().unwrap();
    assert_eq!(last.note, "answer cut at 8 MiB");
    assert!(last.frames.is_empty());
    let sent: usize = parts.iter().map(|part| part.frames.len()).sum();
    assert!(sent > 0 && sent < 600, "{sent}");
    // The same connection continues to carry responses.
    hub.query_history(id, query(2, 0, 600_000, HistoryKind::Overview))
        .unwrap();
    assert!(answer_parts(&events, 2).last().unwrap().last);
    assert_eq!(hub.connected(), vec![id]);
    drop(uplink);
    drop(hub);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_runner_without_a_recording_says_so_and_an_absent_one_cannot_be_asked() {
    let (dir, hub, events, uplink, id) = paired("history-none", None);
    hub.query_history(id, query(3, 0, 600_000, HistoryKind::Period))
        .unwrap();
    let parts = answer_parts(&events, 3);
    assert_eq!(parts.len(), 1);
    assert_eq!(parts[0].note, "not recorded on this computer");
    assert!(parts[0].frames.is_empty());
    assert!(
        hub.query_history(id + 100, query(4, 0, 1, HistoryKind::Period))
            .is_err()
    );
    drop(uplink);
    drop(hub);
    let _ = std::fs::remove_dir_all(dir);
}
