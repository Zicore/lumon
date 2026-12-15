//! Records in the background without administrator privileges so history is available even when the
//! app is closed. Only one collector runs at a time. If this process starts first, the app follows
//! its stream. Otherwise it waits for the app to close and takes over. An elevated app or a
//! different build can request a handoff.

#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

/// Allow the collector to start and take a few samples.
#[cfg(windows)]
const TRIM_AFTER: std::time::Duration = std::time::Duration::from_secs(15);

#[cfg(windows)]
fn main() {
    use std::time::Duration;

    use mon_ipc::Names;
    use mon_platform_windows::instance::{
        RecorderLock, StopRequests, WINDOW_TITLE, focus_existing_window, watch_hotkey,
    };
    use mon_runtime::{ANALYSIS_SECONDS, Engine, Options};

    // Keep a single background process even while waiting.
    let Some(_background) = RecorderLock::try_acquire_background() else {
        return;
    };
    // The app can stop this process when the user turns off background recording.
    let stop = StopRequests::listen();
    let stopped = |timeout: Duration| match &stop {
        Some(stop) => stop.wait(timeout),
        None => {
            std::thread::sleep(timeout);
            false
        }
    };
    mon_platform_windows::stay_responsive();
    // The shortcut opens the app even when no window is open.
    watch_hotkey(|| {
        if !focus_existing_window(WINDOW_TITLE)
            && let Ok(path) = std::env::current_exe()
        {
            let _ = std::process::Command::new(path.with_file_name("lumon.exe")).spawn();
        }
    });
    // If the app is collecting, take over when it closes to keep recording.
    let _engine = Engine::start(Options {
        record: true,
        load_history: false,
        keep_seconds: ANALYSIS_SECONDS,
        on_update: None,
        follow: false,
        prefer_capture: false,
        names: Names::production(),
    });
    // Trim the working set once after startup. `nvmlInit` alone leaves about 20 MB resident. Pages
    // still in use return on demand. See the measurements in ADR 0002.
    if stopped(TRIM_AFTER) {
        return;
    }
    mon_platform_windows::trim_working_set();
    // Wait for a stop request. Shutting down the engine flushes the recording and releases the
    // capture lock.
    while !stopped(Duration::from_secs(3600)) {}
}

#[cfg(not(windows))]
fn main() {
    eprintln!("The recorder runs on Windows only");
}
