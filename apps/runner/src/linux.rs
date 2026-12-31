//! Local capture from `/proc` on Linux.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mon_collect::linux::Collector;
use mon_platform_linux::snapshot::CAPABILITIES;
use mon_remote::uplink::{Describe, Uplink};

use crate::Options;
use crate::recording::{self, Context};
use crate::window::Window;

const TICK: Duration = Duration::from_secs(1);
/// Keep one day of recordings, up to 256 MiB across all boots.
const RECORD_RETENTION_MS: u64 = 24 * 3600 * 1000;
const RECORD_MAX_BYTES: u64 = 256 * 1024 * 1024;

/// Set on SIGTERM or SIGINT, including when systemd stops the service.
static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn request_stop(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}

/// Flush the last recording block on signal-driven shutdown.
fn listen_for_stop() {
    let handler = request_stop as extern "C" fn(libc::c_int) as libc::sighandler_t;
    // SAFETY: The handler only sets an atomic flag.
    unsafe {
        libc::signal(libc::SIGTERM, handler);
        libc::signal(libc::SIGINT, handler);
    }
}

fn os_name() -> String {
    std::fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|text| {
            text.lines().find_map(|line| {
                Some(
                    line.strip_prefix("PRETTY_NAME=")?
                        .trim_matches('"')
                        .to_string(),
                )
            })
        })
        .unwrap_or_else(|| "Linux".to_string())
}

fn host_name() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .map(|name| name.trim().to_string())
        .ok()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "linux".to_string())
}

pub fn run(options: &Options) -> Result<(), String> {
    listen_for_stop();
    let mut collector = Collector::new();
    let boot_time_s = mon_platform_linux::reader::Reader::new()
        .system()
        .ok()
        .and_then(|system| system.stat.boot_time_s);
    // Report sensor readings only where `hwmon` supplies them. Leave the rest unmeasured.
    let mut capabilities = CAPABILITIES;
    capabilities.sensors = collector.has_sensors();
    capabilities.gpu = collector.has_gpu();
    let reader = collector.reader();
    let constants = reader.constants();
    // Use the start time to distinguish boots if the kernel provides no boot ID.
    let boot_id = reader
        .boot_id()
        .or_else(|| boot_time_s.map(|time| format!("btime-{time}")))
        .unwrap_or_else(|| "unknown".to_string());
    let context = Context {
        boot_id: boot_id.clone(),
        boot_time_s,
        os: os_name(),
        clock_ticks: constants.clock_ticks,
        page_size: constants.page_size,
        capabilities,
    };
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64);
    let mut recorder = options
        .record
        .as_ref()
        .map(|dir| {
            recording::BootRecorder::open(
                dir,
                &context,
                now_ms,
                RECORD_RETENTION_MS,
                RECORD_MAX_BYTES,
            )
            .map_err(|error| format!("{}: {error}", dir.display()))
        })
        .transpose()?;
    println!(
        "mon-runner {} | {} | boot {boot_id} | capture: polling /proc every second{}",
        env!("CARGO_PKG_VERSION"),
        context.os,
        options
            .record
            .as_ref()
            .map(|dir| format!(" | recording to {}", dir.display()))
            .unwrap_or_default(),
    );
    println!(
        "not measured here: {} (no hang or window findings on this computer)",
        recording::missing(&capabilities).join(", ")
    );
    let uplink = options
        .uplink
        .as_ref()
        .map(|dir| {
            Uplink::start(
                dir.clone(),
                Describe {
                    name: host_name(),
                    os: context.os.clone(),
                    boot_id: boot_id.clone(),
                    version: env!("CARGO_PKG_VERSION").to_string(),
                    capabilities: mon_wire::convert::capability_names(&capabilities),
                    platform: "linux".to_string(),
                    cpu_name: collector.reader().cpu_model(),
                    gpu_names: collector.gpu_names(),
                },
                options.share_commands,
                // Read history only from the runner's own recording, in read-only mode.
                options.record.clone().map(|root| {
                    std::sync::Arc::new(
                        move |from, to, overview, answer: &mon_remote::uplink::Answer| {
                            recording::history(
                                &root,
                                from,
                                to,
                                overview,
                                &mut |chunk| {
                                    if answer.send(chunk) {
                                        std::ops::ControlFlow::Continue(())
                                    } else {
                                        std::ops::ControlFlow::Break(())
                                    }
                                },
                                &|| answer.wanted(),
                            );
                        },
                    ) as mon_remote::uplink::HistorySource
                }),
            )
        })
        .transpose()?;
    if let Some(uplink) = &uplink {
        println!(
            "uplink: key {}{}",
            uplink.pin().short(),
            if options.share_commands {
                " | sends command lines, working directories and agent sessions"
            } else {
                " | names and values only"
            }
        );
    }

    let own = std::process::id();
    let begin = Instant::now();
    let mut next = begin;
    let mut last_line = begin;
    let mut window = Window::default();
    while !STOP.load(Ordering::Relaxed) {
        let frame = collector.tick()?;
        let cpus = frame.system.logical_cpus;
        // Skip the first tick in resource accounting because it has no baseline.
        if !window.frames.is_empty()
            && let Some(usage) = collector
                .live_usage
                .iter()
                .find(|(key, _)| key.pid == own)
                .map(|(_, usage)| *usage)
        {
            window.budget.observe(&usage, cpus);
        }
        if let Some(recorder) = &mut recorder {
            recorder
                .record(
                    &frame,
                    |key| collector.catalog.get(key).cloned(),
                    |key| collector.catalog.evidence(key),
                )
                .map_err(|error| format!("recording: {error}"))?;
        }
        if let Some(uplink) = &uplink {
            uplink.offer_tick(
                frame.clone(),
                collector.live.clone(),
                collector
                    .live_usage
                    .iter()
                    .map(|(key, usage)| (*key, *usage))
                    .collect(),
                |key| collector.catalog.get(key).cloned(),
            );
        }
        window.push(frame);
        window.prune(&mut collector.catalog, &collector.live);

        if last_line.elapsed() >= options.every {
            println!(
                "{}",
                window.summary(&collector.catalog, collector.live.len(), None)
            );
            last_line = Instant::now();
        }
        if options
            .seconds
            .is_some_and(|seconds| begin.elapsed() >= Duration::from_secs(seconds))
        {
            break;
        }
        next += TICK;
        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
        } else {
            // When a tick overruns, restart the interval to avoid a burst of catch-up ticks.
            next = now;
        }
    }
    if let Some(recorder) = &mut recorder {
        recorder
            .flush()
            .map_err(|error| format!("recording: {error}"))?;
    }
    println!("{}", window.budget.text());
    Ok(())
}
