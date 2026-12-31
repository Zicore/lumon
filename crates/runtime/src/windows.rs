//! On Windows the app and background process share capture via a lock, handover requests and a data
//! stream.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::TrySendError;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use mon_collect::Mode;
use mon_collect::catalog::Catalog;
use mon_collect::collector::Collector;
use mon_collect::tree::build_tree;
use mon_ipc::owner::{Acquire, CaptureOwnership, Handover};
use mon_ipc::pipe::{ConnectError, Follower, Publisher};
use mon_ipc::wire::{CaptureMode, Message, Status, Update};
use mon_model::{ProcKey, ProcMeta};
use mon_platform_windows::instance::RecorderLock;

use crate::*;

/// Allow slightly more than one tick because the other process checks requests once per frame.
const FLUSH_WAIT: Duration = Duration::from_millis(1200);
/// Delay between attempts to connect or acquire capture ownership.
const RETRY: Duration = Duration::from_millis(500);
/// After releasing capture, wait this long to give the requester time to take over.
const YIELD_PAUSE: Duration = Duration::from_secs(3);
/// Interval between handover requests.
const HANDOVER_REPEAT: Duration = Duration::from_secs(2);
/// How often the reader checks for new messages.
const FOLLOW_POLL: Duration = Duration::from_millis(100);
/// Mark displayed values as stale after this much time without a tick.
const STALL: Duration = Duration::from_secs(5);

/// Waits until the timeout or an immediate shutdown request.
fn pause(stop: &AtomicBool, duration: Duration) {
    let until = Instant::now() + duration;
    while !stop.load(Ordering::Relaxed) && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(50));
    }
}

pub(crate) fn run(shared: &Arc<RwLock<Shared>>, stop: &AtomicBool, options: Options) {
    // Keep capture running even under heavy CPU contention.
    mon_platform_windows::raise_thread_priority();
    if options.load_history {
        // Another writer may still have the last few seconds in its buffer.
        if !matches!(
            Follower::connect(&options.names),
            Err(ConnectError::NoPublisher)
        ) {
            mon_platform_windows::instance::request_flush();
            std::thread::sleep(FLUSH_WAIT);
        }
        load_backlog(shared, options.keep_seconds);
    }
    if let Ok(mut state) = shared.write() {
        state.backlog_ready = true;
    }

    let handover = Handover::open(&options.names).ok();
    let mut paused_until = None;
    while !stop.load(Ordering::Relaxed) {
        let paused = paused_until.is_some_and(|until| Instant::now() < until);
        let attempt = if paused {
            Ok(Acquire::Taken)
        } else {
            CaptureOwnership::try_acquire(&options.names)
        };
        match attempt {
            Ok(Acquire::Owned(ownership)) => {
                let yielded = capture(shared, stop, &options, handover.as_ref());
                // Release ownership on the acquiring thread only after recording has flushed and
                // the ETW sessions have ended.
                drop(ownership);
                if yielded {
                    paused_until = Some(Instant::now() + YIELD_PAUSE);
                }
            }
            Ok(Acquire::Denied) => {
                set_role(shared, Role::Waiting(Wait::OtherUser));
                pause(stop, RETRY * 2);
            }
            Ok(Acquire::Taken) | Err(_) if options.follow => {
                follow(shared, stop, &options, handover.as_ref());
            }
            Ok(Acquire::Taken) | Err(_) => {
                set_role(shared, Role::Waiting(Wait::Standby));
                pause(stop, RETRY);
            }
        }
    }
}

/// Derives stream status from shared state.
fn status_of(state: &Shared) -> Status {
    Status {
        mode: state.mode.as_ref().map(to_wire),
        elevated: state.elevated,
        error: state.error.clone(),
        recorder_error: state.recorder_error.clone(),
        tick_ms: state.tick_ms,
    }
}

fn to_wire(mode: &Mode) -> CaptureMode {
    match mode {
        Mode::Basic => CaptureMode::Basic,
        Mode::Full => CaptureMode::Full,
        Mode::FullFailed(reason) => CaptureMode::FullFailed(reason.clone()),
    }
}

/// Collects samples while this process owns capture. Returns `true` when the owner agrees to
/// release capture at another process's request.
fn capture(
    shared: &Arc<RwLock<Shared>>,
    stop: &AtomicBool,
    options: &Options,
    handover: Option<&Handover>,
) -> bool {
    set_role(shared, Role::Capturing);
    // Discard stale requests. A process that still wants capture will ask again.
    if let Some(handover) = handover {
        handover.requested();
    }
    let mut collector = match Collector::new() {
        Ok(collector) => collector,
        Err(error) => {
            if let Ok(mut state) = shared.write() {
                state.error = Some(error);
            }
            pause(stop, RETRY * 4);
            return false;
        }
    };
    // Import metadata so historical frames retain their agent associations.
    if let Ok(state) = shared.read() {
        for meta in state.catalog.iter() {
            collector.catalog.merge(meta);
        }
    }

    // Even the capture owner must hold the write lock to record.
    let recorder_lock = options.record.then(RecorderLock::try_acquire).flatten();
    let recorder = recorder_lock.as_ref().and_then(|_| {
        let requests = mon_platform_windows::instance::FlushRequests::listen();
        start_recorder_thread(shared, move || {
            requests.as_ref().is_some_and(|requests| requests.take())
        })
    });
    let stream = now_ms() ^ (u64::from(std::process::id()) << 32);
    let publisher = Publisher::start(&options.names, stream).ok();
    let mut published: HashSet<ProcKey> = HashSet::new();

    if let Ok(mut state) = shared.write() {
        state.mode = Some(collector.mode().clone());
        state.elevated = collector.elevated;
        state.error = None;
        // Publish capture mode and privileges before the first tick.
        if let Some(publisher) = &publisher {
            publisher.publish_status(status_of(&state));
        }
    }

    let mut yielded = false;
    let mut ticks = 0u64;
    let mut next = Instant::now() + TICK;
    while !stop.load(Ordering::Relaxed) {
        let wait = next.saturating_duration_since(Instant::now());
        // Sleep in short intervals so shutdown needn't wait for a full tick.
        std::thread::sleep(wait.min(Duration::from_millis(100)));
        if Instant::now() < next {
            continue;
        }
        // Keep capture in full mode. Otherwise honor the handover request.
        if handover.is_some_and(Handover::requested) && !matches!(collector.mode(), Mode::Full) {
            yielded = true;
            break;
        }
        // Skip catch-up ticks after a stall. The gap itself is a measurement.
        next = Instant::now() + TICK;
        let begin = Instant::now();

        let frame = match collector.tick() {
            Ok(frame) => frame,
            Err(error) => {
                // Send the error even without a frame so readers can recognize stale data.
                if let Ok(mut state) = shared.write() {
                    state.error = Some(error);
                    if let Some(publisher) = &publisher {
                        publisher.publish_status(status_of(&state));
                    }
                }
                continue;
            }
        };

        let for_recorder = recorder.as_ref().map(|_| frame.clone());
        let for_stream = publisher.as_ref().map(|_| frame.clone());

        let tree = build_tree(&collector.live, &collector.catalog, &collector.live_usage);
        let ports = (ticks.is_multiple_of(PORT_REFRESH_TICKS))
            .then(mon_platform_windows::procinfo::tcp_table);

        let mut status = Status::default();
        if let Ok(mut state) = shared.write() {
            // Clear the previous error on the next successful tick.
            state.error = None;
            push_history(&mut state, vec![frame], options.keep_seconds);
            analyze_recent(&mut state, &collector.catalog);
            state.tree = tree;
            state.live.clone_from(&collector.live);
            state.live_usage.clone_from(&collector.live_usage);
            if let Some(tcp) = ports {
                state.tcp = tcp;
            }
            // Merge new metadata and prune stale entries.
            sync_catalog(&mut state.catalog, &collector.catalog);
            if ticks.is_multiple_of(CATALOG_CLEANUP_TICKS) {
                cleanup_catalog(&mut state, &mut collector.catalog);
                published.retain(|key| collector.catalog.contains(key));
                if let Some(publisher) = &publisher {
                    publisher.prune(|keep| collector.catalog.with_evidence(keep));
                }
            }
            state.tick_ms = begin.elapsed().as_secs_f32() * 1000.0;
            status = status_of(&state);
        }
        if let (Some(publisher), Some(frame)) = (&publisher, for_stream) {
            let metas: Vec<ProcMeta> = collector
                .catalog
                .iter()
                .filter(|meta| published.insert(meta.key))
                .cloned()
                .collect();
            publisher.publish(
                metas,
                frame,
                collector.live.clone(),
                collector
                    .live_usage
                    .iter()
                    .map(|(key, usage)| (*key, *usage))
                    .collect(),
                status,
            );
        }
        // Wait until the catalog includes this frame's new processes.
        if let (Some((sender, _)), Some(frame)) = (&recorder, for_recorder)
            && let Err(TrySendError::Full(_)) = sender.try_send(frame)
            && let Ok(mut state) = shared.write()
        {
            // Allow a gap in the recording to keep capture running.
            state.recorder_error = Some("Recording cannot keep up".to_string());
        }
        ticks += 1;
        if let Some(callback) = &options.on_update {
            callback();
        }
    }

    // Disconnect readers, finish recording and stop the collector and ETW sessions before the
    // caller releases capture.
    drop(publisher);
    if let Some((sender, thread)) = recorder {
        drop(sender);
        let _ = thread.join();
    }
    drop(recorder_lock);
    drop(collector);
    yielded
}

/// Follows the owner's stream until it ends or becomes unusable.
fn follow(
    shared: &Arc<RwLock<Shared>>,
    stop: &AtomicBool,
    options: &Options,
    handover: Option<&Handover>,
) {
    let mut follower = match Follower::connect(&options.names) {
        Ok(follower) => follower,
        Err(ConnectError::OtherUser) => {
            set_role(shared, Role::Waiting(Wait::OtherUser));
            pause(stop, RETRY * 2);
            return;
        }
        Err(_) => {
            set_role(shared, Role::Waiting(Wait::Connecting));
            pause(stop, RETRY);
            return;
        }
    };
    let own_session = mon_ipc::session_of(std::process::id());
    let mut catalog = Catalog::default();
    let mut seq: Option<u64> = None;
    let mut owner_mode = None;
    let mut last_request: Option<Instant> = None;
    let mut ticks = 0u64;
    let mut following = Role::Waiting(Wait::Connecting);
    let mut last_update = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        let messages = match follower.poll() {
            Ok(messages) => messages,
            Err(error) => {
                // Unreadable data indicates a version mismatch. On disconnection alone, retry.
                if error.kind() == std::io::ErrorKind::InvalidData {
                    set_role(shared, Role::Waiting(Wait::OtherVersion));
                    if let Some(handover) = handover {
                        handover.request();
                    }
                    pause(stop, RETRY * 2);
                }
                return;
            }
        };
        for message in messages {
            match message {
                Message::Hello(hello) => {
                    if !hello.compatible() {
                        set_role(shared, Role::Waiting(Wait::OtherVersion));
                        if let Some(handover) = handover {
                            handover.request();
                        }
                        pause(stop, RETRY * 2);
                        return;
                    }
                    following = Role::Following {
                        pid: hello.pid,
                        other_session: hello.session != own_session,
                    };
                    set_role(shared, following.clone());
                    last_update = Instant::now();
                }
                Message::Baseline(update) => {
                    last_update = Instant::now();
                    set_role(shared, following.clone());
                    seq = Some(update.seq);
                    owner_mode.clone_from(&update.status.mode);
                    apply(shared, &mut catalog, update, true, options, ticks);
                }
                Message::Tick(update) => {
                    // Skip updates without a baseline and those already applied.
                    if seq.is_none_or(|last| update.seq <= last) {
                        continue;
                    }
                    seq = Some(update.seq);
                    last_update = Instant::now();
                    set_role(shared, following.clone());
                    owner_mode.clone_from(&update.status.mode);
                    ticks += 1;
                    apply(shared, &mut catalog, update, false, options, ticks);
                    if let Some(callback) = &options.on_update {
                        callback();
                    }
                }
            }
        }
        // The open stream indicates a live owner. Flag the stall and leave capture with the owner.
        if last_update.elapsed() > STALL {
            set_role(shared, Role::Waiting(Wait::Stalled));
        }
        if options.prefer_capture
            && owner_mode == Some(CaptureMode::Basic)
            && last_request.is_none_or(|time| time.elapsed() >= HANDOVER_REPEAT)
            && let Some(handover) = handover
        {
            handover.request();
            last_request = Some(Instant::now());
        }
        std::thread::sleep(FOLLOW_POLL);
    }
}

/// Applies a streamed snapshot like a local tick.
fn apply(
    shared: &Arc<RwLock<Shared>>,
    catalog: &mut Catalog,
    update: Update,
    baseline: bool,
    options: &Options,
    ticks: u64,
) {
    let ports = (baseline || ticks.is_multiple_of(PORT_REFRESH_TICKS))
        .then(mon_platform_windows::procinfo::tcp_table);
    apply_update(
        shared,
        catalog,
        update,
        baseline,
        options.keep_seconds,
        ports,
        ticks,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMIT: Duration = Duration::from_secs(30);

    fn role(engine: &Engine) -> Role {
        engine
            .shared
            .read()
            .map(|state| state.role.clone())
            .unwrap_or_default()
    }

    fn wait_until(engine: &Engine, check: impl Fn(&Shared) -> bool) -> bool {
        let begin = Instant::now();
        while begin.elapsed() < LIMIT {
            if engine.shared.read().is_ok_and(|state| check(&state)) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        false
    }

    fn standby(names: &Names) -> Options {
        Options {
            follow: false,
            ..Options::quiet(names.clone())
        }
    }

    #[test]
    fn only_one_engine_captures_and_the_other_follows_its_values() {
        let names = Names::for_test("engine-two");
        let owner = Engine::start(standby(&names));
        assert!(wait_until(&owner, |state| state.role == Role::Capturing));
        let reader = Engine::start(Options::quiet(names.clone()));
        assert!(
            wait_until(&reader, |state| matches!(
                state.role,
                Role::Following { .. }
            ) && !state.history.is_empty()
                && !state.live.is_empty()),
            "Leser folgt mit Frames und lebenden Prozessen: {:?}",
            role(&reader)
        );
        assert_eq!(role(&owner), Role::Capturing);
        // The reader can take over only after the owner exits.
        drop(owner);
        assert!(
            wait_until(&reader, |state| state.role == Role::Capturing),
            "{:?}",
            role(&reader)
        );
    }

    #[test]
    fn a_standby_engine_never_captures_while_the_owner_lives() {
        let names = Names::for_test("engine-standby");
        let owner = Engine::start(standby(&names));
        assert!(wait_until(&owner, |state| state.role == Role::Capturing));
        let waiting = Engine::start(standby(&names));
        assert!(wait_until(&waiting, |state| state.role == Role::Waiting(Wait::Standby)));
        std::thread::sleep(Duration::from_secs(3));
        assert_eq!(role(&waiting), Role::Waiting(Wait::Standby));
        assert!(waiting.shared.read().unwrap().history.is_empty());
    }

    #[test]
    fn a_broken_stream_does_not_start_a_second_capture() {
        let names = Names::for_test("engine-nostream");
        // Simulate a live owner that publishes nothing.
        let (owned_sender, owned) = std::sync::mpsc::channel();
        let (stop_sender, stop) = std::sync::mpsc::channel::<()>();
        let holder = {
            let names = names.clone();
            std::thread::spawn(move || {
                let ownership = CaptureOwnership::try_acquire(&names).unwrap();
                owned_sender.send(()).unwrap();
                let _ = stop.recv();
                drop(ownership);
            })
        };
        owned.recv().unwrap();
        let reader = Engine::start(Options::quiet(names.clone()));
        std::thread::sleep(Duration::from_secs(3));
        assert_eq!(role(&reader), Role::Waiting(Wait::Connecting));
        stop_sender.send(()).unwrap();
        holder.join().unwrap();
        assert!(wait_until(&reader, |state| state.role == Role::Capturing));
    }

    #[test]
    fn another_version_is_asked_to_hand_over_but_not_replaced() {
        let names = Names::for_test("engine-version");
        let (ready_sender, ready) = std::sync::mpsc::channel();
        let (stop_sender, stop) = std::sync::mpsc::channel::<()>();
        let holder = {
            let names = names.clone();
            std::thread::spawn(move || {
                let ownership = CaptureOwnership::try_acquire(&names).unwrap();
                let handover = Handover::open(&names).unwrap();
                let publisher = Publisher::start_as(&names, 1, "other-build").unwrap();
                ready_sender.send(()).unwrap();
                // Simulate a full-mode owner that sees the request and retains capture.
                let mut asked = false;
                while stop.try_recv().is_err() {
                    asked |= handover.requested();
                    std::thread::sleep(Duration::from_millis(50));
                }
                drop(publisher);
                drop(ownership);
                asked
            })
        };
        ready.recv().unwrap();
        let reader = Engine::start(Options::quiet(names.clone()));
        assert!(wait_until(&reader, |state| state.role
            == Role::Waiting(Wait::OtherVersion)));
        std::thread::sleep(Duration::from_secs(2));
        assert_ne!(role(&reader), Role::Capturing, "keine zweite Erfassung");
        stop_sender.send(()).unwrap();
        assert!(
            holder.join().unwrap(),
            "der Erfasser wurde um Abgabe gebeten"
        );
    }

    #[test]
    fn errors_and_silence_of_the_owner_reach_the_follower_without_a_second_capture() {
        let names = Names::for_test("engine-stall");
        let (ready_sender, ready) = std::sync::mpsc::channel();
        let (error_sender, error) = std::sync::mpsc::channel::<()>();
        let (stop_sender, stop) = std::sync::mpsc::channel::<()>();
        let holder = {
            let names = names.clone();
            std::thread::spawn(move || {
                let ownership = CaptureOwnership::try_acquire(&names).unwrap();
                let publisher = Publisher::start(&names, 1).unwrap();
                let key = ProcKey {
                    pid: 10,
                    start_time: 1,
                };
                publisher.publish(
                    Vec::new(),
                    Frame {
                        time_ms: now_ms(),
                        ..Frame::default()
                    },
                    vec![key],
                    vec![(key, ProcUsage::default())],
                    Status::default(),
                );
                ready_sender.send(()).unwrap();
                error.recv().unwrap();
                // Simulate a stalled collector with a failed tick followed by silence.
                publisher.publish_status(Status {
                    error: Some("collector failed".to_string()),
                    ..Status::default()
                });
                let _ = stop.recv();
                drop(publisher);
                drop(ownership);
            })
        };
        ready.recv().unwrap();
        let reader = Engine::start(Options::quiet(names.clone()));
        assert!(wait_until(&reader, |state| matches!(
            state.role,
            Role::Following { .. }
        )));
        error_sender.send(()).unwrap();
        assert!(wait_until(&reader, |state| state.error.as_deref()
            == Some("collector failed")));
        assert!(
            wait_until(&reader, |state| state.role == Role::Waiting(Wait::Stalled)),
            "{:?}",
            role(&reader)
        );
        assert_ne!(role(&reader), Role::Capturing);
        stop_sender.send(()).unwrap();
        holder.join().unwrap();
        assert!(wait_until(&reader, |state| state.role == Role::Capturing));
    }

    #[test]
    fn a_basic_owner_hands_over_to_an_engine_that_prefers_to_capture() {
        if mon_platform_windows::is_elevated() {
            // When elevated, the first collector already runs in full mode and should retain
            // capture.
            return;
        }
        let names = Names::for_test("engine-handover");
        let owner = Engine::start(standby(&names));
        assert!(wait_until(&owner, |state| state.role == Role::Capturing
            && state.mode == Some(Mode::Basic)));
        let elevated = Engine::start(Options {
            prefer_capture: true,
            ..Options::quiet(names.clone())
        });
        assert!(
            wait_until(&elevated, |state| state.role == Role::Capturing),
            "{:?}",
            role(&elevated)
        );
        assert!(wait_until(&owner, |state| state.role == Role::Waiting(Wait::Standby)));
    }
}
