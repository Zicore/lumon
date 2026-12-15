//! On Linux the app samples `/proc`, records and analyzes data itself. The app lock prevents a
//! second instance. There is no separate background process.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::TrySendError;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use mon_collect::Mode;
use mon_collect::linux::Collector;
use mon_collect::tree::build_tree;
use mon_model::TcpUse;

use crate::*;

pub(crate) fn run(shared: &Arc<RwLock<Shared>>, stop: &AtomicBool, options: Options) {
    if options.load_history {
        load_backlog(shared, options.keep_seconds);
    }
    if let Ok(mut state) = shared.write() {
        state.backlog_ready = true;
    }
    capture(
        shared,
        stop,
        &options,
        mon_platform_linux::host::procinfo::tcp_table,
    );
}

/// Samples once per second until the app exits. `ports` reads TCP connections by process. Tests
/// provide an empty table.
fn capture(
    shared: &Arc<RwLock<Shared>>,
    stop: &AtomicBool,
    options: &Options,
    ports: fn() -> HashMap<u32, TcpUse>,
) {
    set_role(shared, Role::Capturing);
    let mut collector = Collector::new();
    // Import metadata so historical frames retain their program associations.
    if let Ok(state) = shared.read() {
        for meta in state.catalog.iter() {
            if !collector.catalog.contains(&meta.key) {
                collector.catalog.insert(meta.clone());
            }
        }
    }
    // Only the app holds the lock, so no other process requests a flush.
    let recorder = options
        .record
        .then(|| start_recorder_thread(shared, || false))
        .flatten();
    if let Ok(mut state) = shared.write() {
        // Linux relies on polling here and misses short-lived processes between ticks.
        state.mode = Some(Mode::Basic);
        state.elevated = mon_platform_linux::host::is_elevated();
        state.error = None;
    }

    let mut ticks = 0u64;
    let mut next = Instant::now() + TICK;
    while !stop.load(Ordering::Relaxed) {
        let wait = next.saturating_duration_since(Instant::now());
        // Sleep in short intervals so shutdown needn't wait for a full tick.
        std::thread::sleep(wait.min(Duration::from_millis(100)));
        if Instant::now() < next {
            continue;
        }
        // Skip catch-up ticks after a stall. The gap itself is a measurement.
        next = Instant::now() + TICK;
        let begin = Instant::now();
        let frame = match collector.tick() {
            Ok(frame) => frame,
            Err(error) => {
                if let Ok(mut state) = shared.write() {
                    state.error = Some(error);
                }
                continue;
            }
        };
        let for_recorder = recorder.as_ref().map(|_| frame.clone());
        let tree = build_tree(&collector.live, &collector.catalog, &collector.live_usage);
        let tcp = ticks.is_multiple_of(PORT_REFRESH_TICKS).then(ports);
        if let Ok(mut state) = shared.write() {
            state.error = None;
            push_history(&mut state, vec![frame], options.keep_seconds);
            analyze_recent(&mut state, &collector.catalog);
            state.tree = tree;
            state.live.clone_from(&collector.live);
            state.live_usage.clone_from(&collector.live_usage);
            if let Some(tcp) = tcp {
                state.tcp = tcp;
            }
            sync_catalog(&mut state.catalog, &collector.catalog);
            if ticks.is_multiple_of(CATALOG_CLEANUP_TICKS) {
                cleanup_catalog(&mut state, &mut collector.catalog);
            }
            state.tick_ms = begin.elapsed().as_secs_f32() * 1000.0;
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
    if let Some((sender, thread)) = recorder {
        drop(sender);
        let _ = thread.join();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_app_captures_this_computer_and_stops_promptly() {
        let shared = Arc::new(RwLock::new(Shared::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (shared, stop) = (Arc::clone(&shared), Arc::clone(&stop));
            std::thread::spawn(move || {
                capture(
                    &shared,
                    &stop,
                    &Options::quiet(mon_ipc::Names::for_test("linux-capture")),
                    HashMap::new,
                );
            })
        };
        let begin = Instant::now();
        while begin.elapsed() < Duration::from_secs(10) && shared.read().unwrap().history.len() < 2
        {
            std::thread::sleep(Duration::from_millis(100));
        }
        {
            let state = shared.read().unwrap();
            assert_eq!(state.role, Role::Capturing);
            assert_eq!(state.mode, Some(Mode::Basic));
            assert!(state.history.len() >= 2, "Takte: {}", state.history.len());
            assert!(!state.live.is_empty());
            assert!(!state.tree.is_empty());
            let own = std::process::id();
            assert!(state.live.iter().any(|key| key.pid == own));
        }
        let stopping = Instant::now();
        stop.store(true, Ordering::Relaxed);
        thread.join().unwrap();
        assert!(stopping.elapsed() < Duration::from_secs(1));
    }
}
