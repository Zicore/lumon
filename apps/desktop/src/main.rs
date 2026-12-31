//! Desktop UI.

#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

mod agent_commands;
mod agent_work;
mod agents;
#[cfg(test)]
mod agents_tests;
mod analysis;
mod app;
mod app_icons;
mod autostarts;
mod cache;
mod chart_view;
mod charts;
mod computers;
mod data;
mod demo;
mod details;
mod devices;
mod extensions;
mod handover;
mod history;
mod i18n;
mod investigate;
mod kit;
mod overview;
mod palette;
mod process_columns;
mod process_info;
mod processes;
mod recordings;
mod resources;
#[cfg(windows)]
mod sensors;
mod settings;
#[cfg(test)]
mod snapshot;
mod source;
mod storage;
#[cfg(test)]
mod tests;
mod theme;
mod topbar;
mod treemap;
mod window;

#[cfg(target_os = "linux")]
use mon_platform_linux::host as platform;
/// Expose the same platform API on each operating system.
#[cfg(windows)]
use mon_platform_windows as platform;

/// App icon matching the executable's `.ico`.
pub(crate) const ICON_PNG: &[u8] = include_bytes!("../assets/lumon.png");

fn app_icon() -> eframe::egui::IconData {
    eframe::icon_data::from_png_bytes(ICON_PNG).expect("eingebettetes Programmsymbol")
}

/// Maximum wait for the old window to close when elevating or switching builds.
const RELAUNCH_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// Use `--size 1080x680` for automated small-window checks.
fn size_from_args() -> Option<[f32; 2]> {
    let args: Vec<String> = std::env::args().collect();
    args.iter()
        .position(|arg| arg == "--size")
        .and_then(|position| args.get(position + 1))
        .and_then(|text| text.split_once('x'))
        .and_then(|(width, height)| Some([width.parse().ok()?, height.parse().ok()?]))
}

#[cfg(windows)]
fn main() -> eframe::Result {
    use mon_platform_windows::instance::{
        AppLock, WINDOW_TITLE as TITLE, focus_existing_window, watch_hotkey,
    };

    // Allow parallel test and automation runs while enforcing a single normal instance.
    let automated = std::env::args().any(|arg| arg == "--screenshot" || arg == "--demo");
    if automated && let Some((this, running)) = handover::sample_from_args() {
        return handover::ask(this, running, true);
    }
    let relaunched = std::env::args().any(|arg| arg == mon_platform_windows::RELAUNCHED_ARG);
    let lock = if relaunched {
        AppLock::acquire_waiting(RELAUNCH_WAIT)
    } else {
        AppLock::try_acquire()
    };
    if lock.is_none() && !automated {
        // A different build offers to take over. The same build brings the window forward.
        if !relaunched
            && let Some(running) = handover::find_running(handover::ANNOUNCE_WAIT)
            && let Some(this) = handover::Identity::this()
            && !this.same_build(&running)
        {
            return handover::ask(this, running, false);
        }
        focus_existing_window(TITLE);
        return Ok(());
    }
    if lock.is_some() {
        handover::publish();
    }
    // Hold until exit.
    let _lock = lock;

    mon_platform_windows::stay_responsive();
    if !automated {
        watch_hotkey(|| {
            focus_existing_window(TITLE);
        });
    }

    // Keep automated runs reproducible and leave saved preferences untouched.
    let saved = if automated { None } else { window::load() };
    let (x, y, width, height) = mon_platform_windows::system::virtual_screen();
    let place = window::placement(
        saved,
        window::Screen {
            x: x as f32,
            y: y as f32,
            width: width as f32,
            height: height as f32,
        },
    );
    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_title(TITLE)
        .with_inner_size(size_from_args().unwrap_or(place.size))
        .with_min_inner_size(window::MIN_SIZE)
        .with_maximized(place.maximized)
        .with_icon(app_icon());
    if let Some(position) = place.position {
        viewport = viewport.with_position(position);
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        TITLE,
        options,
        Box::new(|creation| Ok(Box::new(app::App::new(&creation.egui_ctx)))),
    )
}

#[cfg(target_os = "linux")]
fn main() -> eframe::Result {
    use crate::platform::instance::{AppLock, WINDOW_TITLE as TITLE};

    // Only demo mode can run alongside another instance because it neither captures nor writes
    // data. Linux has no shared stream, so two collectors would write to the same recording.
    let demo = std::env::args().any(|arg| arg == "--demo");
    let automated = demo || std::env::args().any(|arg| arg == "--screenshot");
    if automated && let Some((this, running)) = handover::sample_from_args() {
        return handover::ask(this, running, true);
    }
    let relaunched = std::env::args().any(|arg| arg == crate::platform::RELAUNCHED_ARG);
    let lock = if relaunched {
        AppLock::acquire_waiting(&mon_collect::data_dir(), RELAUNCH_WAIT)
    } else {
        AppLock::try_acquire(&mon_collect::data_dir())
    };
    if lock.is_none() && !demo {
        // A different build offers to take over.
        if !automated
            && !relaunched
            && let Some(running) = handover::find_running(handover::ANNOUNCE_WAIT)
            && let Some(this) = handover::Identity::this()
            && !this.same_build(&running)
        {
            return handover::ask(this, running, false);
        }
        eprintln!("{TITLE} is already running for this user");
        return Ok(());
    }
    if lock.is_some() {
        handover::publish();
    }
    // Hold until exit.
    let _lock = lock;
    // Handle another build's shutdown request like a click on Close.
    crate::platform::instance::watch_close_requests();

    // The Linux desktop controls window placement. Save only size and maximized state.
    let saved = if automated { None } else { window::load() };
    let place = window::placement(
        saved,
        window::Screen {
            x: 0.0,
            y: 0.0,
            width: f32::MAX,
            height: f32::MAX,
        },
    );
    let viewport = eframe::egui::ViewportBuilder::default()
        .with_title(TITLE)
        .with_app_id("lumon")
        .with_inner_size(size_from_args().unwrap_or(place.size))
        .with_min_inner_size(window::MIN_SIZE)
        .with_maximized(place.maximized)
        .with_icon(app_icon());
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        TITLE,
        options,
        Box::new(|creation| Ok(Box::new(app::App::new(&creation.egui_ctx)))),
    )
}
