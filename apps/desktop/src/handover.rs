//! When Lumon is already running, the same build at the same path brings its window forward. A
//! different build identifies itself and offers to replace the running instance so users can open
//! the build they launched.
//!
//! Before showing its window, the lock holder writes its version, build and path to the data
//! directory. Ignore stale records whose PID or start time differs from the running process.
//! Windows can still locate windows of older builds that write no record.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, UNIX_EPOCH};

use eframe::egui::{self, RichText};
use mon_model::ProcKey;

use crate::i18n::{t, tf};
#[cfg(windows)]
use crate::platform::instance::WINDOW_TITLE;
use crate::theme::{colors, icon, icons, regular, semibold};

const RECORD: &str = "app-instance.txt";
/// Maximum wait for the running app to identify itself.
pub const ANNOUNCE_WAIT: Duration = Duration::from_secs(3);
/// Maximum wait for the running app to close after a request.
const CLOSE_WAIT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(100);

/// Identifying information for a Lumon instance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    pub process: ProcKey,
    /// Absent for older builds that never report their identity.
    pub version: Option<String>,
    pub build: Option<String>,
    pub path: Option<PathBuf>,
    /// Executable modification time in milliseconds since 1970. Copying or extracting can change
    /// it, so it cannot establish build time or version order.
    pub file_time: Option<u64>,
}

impl Identity {
    pub fn this() -> Option<Self> {
        let pid = std::process::id();
        let path = std::env::current_exe().ok().map(|path| normalize(&path));
        Some(Self {
            process: ProcKey {
                pid,
                start_time: crate::platform::procinfo::start_time(pid)?,
            },
            version: Some(env!("CARGO_PKG_VERSION").to_string()),
            build: Some(mon_ipc::wire::build_id().to_string()),
            file_time: path.as_deref().and_then(modified),
            path,
        })
    }

    fn encode(&self) -> String {
        format!(
            "pid={}\nstart={}\nversion={}\nbuild={}\nfile_time={}\npath={}\n",
            self.process.pid,
            self.process.start_time,
            self.version.as_deref().unwrap_or_default(),
            self.build.as_deref().unwrap_or_default(),
            self.file_time
                .map(|file_time| file_time.to_string())
                .unwrap_or_default(),
            self.path
                .as_deref()
                .map(Path::to_string_lossy)
                .unwrap_or_default(),
        )
    }

    fn decode(text: &str) -> Option<Self> {
        let value = |key: &str| {
            text.lines()
                .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
                .filter(|value| !value.is_empty())
        };
        let path = value("path").map(PathBuf::from);
        Some(Self {
            process: ProcKey {
                pid: value("pid")?.parse().ok()?,
                start_time: value("start")?.parse().ok()?,
            },
            version: Some(value("version")?.to_string()),
            build: Some(value("build")?.to_string()),
            // Cache this at startup in case a new build replaces the executable at the same path.
            file_time: value("file_time")
                .and_then(|file_time| file_time.parse().ok())
                .or_else(|| path.as_deref().and_then(modified)),
            path,
        })
    }

    /// Require matching version, build and path. Treat an unreported instance as different.
    pub fn same_build(&self, other: &Self) -> bool {
        self.version.is_some()
            && self.build.is_some()
            && self.version == other.version
            && self.build == other.build
            && match (&self.path, &other.path) {
                (Some(own), Some(other)) => same_path(own, other),
                _ => false,
            }
    }
}

/// Compare SemVer versions. Return `None` for missing or invalid versions and distinct prereleases
/// of the same version number.
fn version_order(left: Option<&str>, right: Option<&str>) -> Option<Ordering> {
    fn parse(text: &str) -> Option<([u64; 3], Option<&str>)> {
        // SemVer ignores build metadata after `+` when comparing versions.
        let text = text.split('+').next()?;
        let (core, pre) = match text.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (text, None),
        };
        let mut parts = core.split('.').map(|part| part.parse().ok());
        let numbers = [parts.next()??, parts.next()??, parts.next()??];
        parts.next().is_none().then_some((numbers, pre))
    }
    let (left, right) = (parse(left?)?, parse(right?)?);
    match left.0.cmp(&right.0) {
        Ordering::Equal => match (left.1, right.1) {
            (None, None) => Some(Ordering::Equal),
            // A prerelease precedes the final release with the same version number.
            (Some(_), None) => Some(Ordering::Less),
            (None, Some(_)) => Some(Ordering::Greater),
            (Some(left), Some(right)) => (left == right).then_some(Ordering::Equal),
        },
        order => Some(order),
    }
}

fn modified(path: &Path) -> Option<u64> {
    let time = std::fs::metadata(path).ok()?.modified().ok()?;
    u64::try_from(time.duration_since(UNIX_EPOCH).ok()?.as_millis()).ok()
}

/// Strip the `\\?\` prefix so paths compare consistently across Windows APIs.
fn normalize(path: &Path) -> PathBuf {
    let full = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let text = full.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC\\") => PathBuf::from(rest),
        _ => full,
    }
}

fn same_path(left: &Path, right: &Path) -> bool {
    if cfg!(windows) {
        left.to_string_lossy()
            .eq_ignore_ascii_case(&right.to_string_lossy())
    } else {
        left == right
    }
}

fn record_path() -> PathBuf {
    mon_collect::data_dir().join(RECORD)
}

/// Identify this instance as the lock holder before showing the window.
pub fn publish() {
    let Some(this) = Identity::this() else {
        return;
    };
    let path = record_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(path, this.encode());
}

/// Read only the record matching the running process.
fn announced() -> Option<Identity> {
    let text = std::fs::read_to_string(record_path()).ok()?;
    Identity::decode(&text).filter(|found| {
        found.process.pid != std::process::id()
            && crate::platform::procinfo::is_same_process(found.process)
    })
}

/// A window without a record belongs to an older build. Newer builds report before showing a
/// window.
#[cfg(windows)]
fn unannounced() -> Option<Identity> {
    use crate::platform::procinfo;
    let pid = crate::platform::instance::window_process(WINDOW_TITLE)
        .filter(|pid| *pid != std::process::id())?;
    let path = procinfo::image_path(pid).map(PathBuf::from);
    Some(Identity {
        process: ProcKey {
            pid,
            start_time: procinfo::start_time(pid)?,
        },
        version: None,
        build: None,
        file_time: path.as_deref().and_then(modified),
        path,
    })
}

/// Linux has no universal way to locate other applications' windows.
#[cfg(target_os = "linux")]
fn unannounced() -> Option<Identity> {
    None
}

/// Find the running instance, waiting up to `timeout` if it is still starting.
pub fn find_running(timeout: Duration) -> Option<Identity> {
    let begin = Instant::now();
    loop {
        if let Some(found) = announced().or_else(unannounced) {
            return Some(found);
        }
        if begin.elapsed() >= timeout {
            return None;
        }
        std::thread::sleep(POLL);
    }
}

/// Ask the running app to exit as if the user clicked Close.
#[cfg(windows)]
fn request_close(running: &Identity) -> Result<(), String> {
    crate::platform::instance::close_windows_of(running.process, WINDOW_TITLE)
}

/// Send SIGTERM to this specific process. Lumon handles it like a click on Close.
#[cfg(target_os = "linux")]
fn request_close(running: &Identity) -> Result<(), String> {
    crate::platform::actions::terminate(running.process)
}

#[cfg(windows)]
fn show_running() {
    crate::platform::instance::focus_existing_window(WINDOW_TITLE);
}

/// On Linux, the window manager controls which window comes to the front.
#[cfg(target_os = "linux")]
fn show_running() {}

/// Check for lock release. Open handles can keep a process's PID and start time readable after
/// exit, but its lock is released immediately.
fn lock_free() -> bool {
    #[cfg(windows)]
    let lock = crate::platform::instance::AppLock::try_acquire();
    #[cfg(target_os = "linux")]
    let lock = crate::platform::instance::AppLock::try_acquire(&mon_collect::data_dir());
    lock.is_some()
}

/// Relaunch this build to wait for the old instance's lock.
fn start_this() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|error| error.to_string())?;
    std::process::Command::new(exe)
        .args(
            std::env::args()
                .skip(1)
                .filter(|arg| arg != crate::platform::RELAUNCHED_ARG),
        )
        .arg(crate::platform::RELAUNCHED_ARG)
        .spawn()
        .map(drop)
        .map_err(|error| error.to_string())
}

/// Progress of the switch between builds.
#[derive(Clone, Debug, PartialEq)]
enum Step {
    Ask,
    Closing(Instant),
    /// This build has started and the dialog is closing.
    Started,
    Failed(String),
}

pub struct Prompt {
    this: Identity,
    running: Identity,
    step: Step,
    screenshot: Option<crate::app::ScreenshotJob>,
    /// Tests substitute this to avoid touching the real lock or starting Lumon.
    lock_free: fn() -> bool,
    start: fn() -> Result<(), String>,
}

impl Prompt {
    fn new(this: Identity, running: Identity) -> Self {
        Self {
            this,
            running,
            step: Step::Ask,
            screenshot: crate::app::screenshot_from_args(),
            lock_free,
            start: start_this,
        }
    }

    fn switch(&mut self) {
        self.step = match request_close(&self.running) {
            Ok(()) => Step::Closing(Instant::now()),
            // The switch can also proceed if the running app exited on its own.
            Err(_) if (self.lock_free)() => Step::Closing(Instant::now()),
            Err(error) => Step::Failed(error),
        };
    }

    /// Take over once the previous instance exits.
    fn follow(&mut self, context: &egui::Context) {
        let Step::Closing(since) = self.step else {
            return;
        };
        if (self.lock_free)() {
            match (self.start)() {
                Ok(()) => {
                    // Run once even if more frames arrive before the window closes.
                    self.step = Step::Started;
                    context.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                Err(error) => {
                    self.step = Step::Failed(tf("Could not start this build: {}", &[&error]));
                }
            }
        } else if since.elapsed() >= CLOSE_WAIT {
            self.step = Step::Failed(
                t("The running Lumon did not close. Close it yourself or try again.").to_string(),
            );
        } else {
            context.request_repaint_after(POLL);
        }
    }

    /// Only compare versions. Equal or missing versions give no reliable ordering.
    fn headline(&self) -> &'static str {
        match version_order(
            self.this.version.as_deref(),
            self.running.version.as_deref(),
        ) {
            Some(Ordering::Greater) => "This start is newer than the running Lumon.",
            Some(Ordering::Less) => "This start is older than the running Lumon.",
            _ => "This start differs from the running Lumon.",
        }
    }

    fn show(&mut self, ui: &mut egui::Ui) {
        // Keep buttons visible even when long paths stretch the cards.
        egui::Panel::bottom("switch-actions")
            .frame(
                egui::Frame::new()
                    .fill(colors(ui.ctx()).surface)
                    .inner_margin(egui::Margin::symmetric(20, 12))
                    .stroke(egui::Stroke::new(1.0, colors(ui.ctx()).line)),
            )
            .show(ui, |ui| self.actions(ui));
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(colors(ui.ctx()).surface)
                    .inner_margin(20.0),
            )
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| self.comparison(ui));
            });
    }

    fn comparison(&self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(icon::INFO)
                    .font(icons(18.0))
                    .color(colors(ui.ctx()).accent),
            );
            ui.label(RichText::new(t("Lumon is already running")).font(semibold(18.0)));
        });
        ui.add_space(4.0);
        ui.label(t(self.headline()));
        ui.add(
            egui::Label::new(
                RichText::new(t(
                    "Switching closes the running Lumon as its close button would and opens this build.",
                ))
                .color(colors(ui.ctx()).ink_soft),
            )
            .wrap(),
        );
        ui.add_space(12.0);
        identity_card(ui, "Running Lumon", &self.running, None);
        ui.add_space(8.0);
        identity_card(ui, "This start", &self.this, Some(&self.running));
    }

    fn actions(&mut self, ui: &mut egui::Ui) {
        let busy = matches!(self.step, Step::Closing(_) | Step::Started);
        if let Step::Failed(reason) = &self.step {
            ui.add(
                egui::Label::new(RichText::new(t(reason)).color(colors(ui.ctx()).warning)).wrap(),
            );
            ui.add_space(6.0);
        }
        let mut keep = false;
        let mut switch = false;
        ui.horizontal(|ui| {
            keep = ui
                .add_enabled(!busy, egui::Button::new(t("Keep running Lumon")))
                .clicked();
            let label = if matches!(self.step, Step::Failed(_)) {
                "Try again"
            } else {
                "Switch to this build"
            };
            switch = ui.add_enabled(!busy, egui::Button::new(t(label))).clicked();
            if matches!(self.step, Step::Closing(_)) {
                ui.add(egui::Spinner::new().size(14.0));
                ui.label(
                    RichText::new(t("Closing the running Lumon…")).color(colors(ui.ctx()).ink_soft),
                );
            }
        });
        if keep {
            show_running();
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
        } else if switch {
            self.switch();
        } else if !busy && ui.input(|input| input.key_pressed(egui::Key::Escape)) {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}

/// Show version, build, timestamp and path. Highlight differences from `other` when provided.
fn identity_card(ui: &mut egui::Ui, title: &str, identity: &Identity, other: Option<&Identity>) {
    let palette = colors(ui.ctx());
    egui::Frame::new()
        .fill(palette.raised)
        .stroke(egui::Stroke::new(1.0, palette.line))
        .corner_radius(10)
        .inner_margin(14.0)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width().max(0.0));
            crate::kit::section_title(ui, title);
            ui.add_space(4.0);
            let not_reported = t("Not reported");
            let file_time = identity.file_time.map(date_time);
            let path = identity.path.as_deref().map(Path::to_string_lossy);
            let rows: [(&str, Option<&str>, bool); 4] = [
                (
                    "Version",
                    identity.version.as_deref(),
                    other.is_some_and(|other| other.version != identity.version),
                ),
                (
                    "Build",
                    identity.build.as_deref(),
                    other.is_some_and(|other| other.build != identity.build),
                ),
                (
                    "File date",
                    file_time.as_deref(),
                    other.is_some_and(|other| other.file_time != identity.file_time),
                ),
                (
                    "Location",
                    path.as_deref(),
                    other.is_some_and(|other| match (&other.path, &identity.path) {
                        (Some(left), Some(right)) => !same_path(left, right),
                        _ => true,
                    }),
                ),
            ];
            egui::Grid::new(title)
                .num_columns(2)
                .spacing([16.0, 4.0])
                .show(ui, |ui| {
                    for (label, value, differs) in rows {
                        ui.label(
                            RichText::new(t(label))
                                .font(regular(12.5))
                                .color(palette.ink_soft),
                        );
                        let text = match value {
                            Some(value) => RichText::new(value).color(if differs {
                                palette.accent
                            } else {
                                palette.ink
                            }),
                            None => RichText::new(not_reported).color(palette.ink_soft),
                        };
                        ui.add(egui::Label::new(text.font(regular(12.5))).wrap());
                        ui.end_row();
                    }
                });
        });
}

fn date_time(unix_ms: u64) -> String {
    crate::platform::local_time(unix_ms).map_or_else(
        || "–".to_string(),
        |time| {
            format!(
                "{:02}.{:02}.{} {:02}:{:02}",
                time.day, time.month, time.year, time.hour, time.minute
            )
        },
    )
}

impl eframe::App for Prompt {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if let Some(job) = &mut self.screenshot {
            crate::app::take_screenshot(job, ui.ctx());
        }
        self.show(ui);
        // Poll after handling the button so waiting continues on the next frame.
        self.follow(ui.ctx());
    }
}

/// Ask whether to replace the running app with this build. Return when the dialog closes.
pub fn ask(this: Identity, running: Identity, automated: bool) -> eframe::Result {
    crate::i18n::load();
    let viewport = egui::ViewportBuilder::default()
        .with_title(t("Lumon is already running"))
        .with_app_id("lumon")
        .with_inner_size([600.0, 520.0])
        .with_min_inner_size([440.0, 380.0])
        .with_icon(crate::app_icon());
    let options = eframe::NativeOptions {
        viewport,
        centered: true,
        ..Default::default()
    };
    eframe::run_native(
        "lumon-switch",
        options,
        Box::new(move |creation| {
            crate::theme::install(&creation.egui_ctx);
            crate::theme::load(&creation.egui_ctx, automated);
            Ok(Box::new(Prompt::new(this, running)))
        }),
    )
}

/// `--dialog switch` and `--dialog switch-unreported` simulate a running instance for test
/// screenshots.
pub fn sample_from_args() -> Option<(Identity, Identity)> {
    let args: Vec<String> = std::env::args().collect();
    let dialog = args
        .windows(2)
        .find(|pair| pair[0] == "--dialog")
        .map(|pair| pair[1].as_str())?;
    let this = Identity::this()?;
    let earlier = this
        .file_time
        .map(|file_time| file_time.saturating_sub(4 * 86_400_000 + 3_600_000));
    let path = if cfg!(windows) {
        r"C:\Tools\Lumon\lumon.exe"
    } else {
        "/opt/lumon/lumon"
    };
    let running = match dialog {
        "switch" => Identity {
            process: this.process,
            version: Some("0.1.0".to_string()),
            build: Some("0b62a3b".to_string()),
            path: Some(PathBuf::from(path)),
            file_time: earlier,
        },
        "switch-unreported" => Identity {
            process: this.process,
            version: None,
            build: None,
            path: Some(PathBuf::from(path)),
            file_time: earlier,
        },
        _ => return None,
    };
    Some((this, running))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(pid: u32, build: &str, path: &str) -> Identity {
        Identity {
            process: ProcKey { pid, start_time: 7 },
            version: Some("0.1.1".to_string()),
            build: Some(build.to_string()),
            path: Some(PathBuf::from(path)),
            file_time: None,
        }
    }

    #[test]
    fn a_record_survives_the_round_trip() {
        let mut identity = sample(42, "0b62a3b", "/opt/lumon dir/lumon");
        assert_eq!(Identity::decode(&identity.encode()), Some(identity.clone()));
        identity.file_time = Some(1_794_000_000_000);
        assert_eq!(Identity::decode(&identity.encode()), Some(identity));
        assert_eq!(Identity::decode("pid=1\nstart=2\n"), None, "unvollständig");
        assert_eq!(Identity::decode(""), None);
    }

    #[test]
    fn only_the_same_build_at_the_same_place_counts_as_the_same() {
        let running = sample(1, "0b62a3b", "/opt/lumon/lumon");
        assert!(sample(2, "0b62a3b", "/opt/lumon/lumon").same_build(&running));
        assert!(!sample(2, "4f1c2d9", "/opt/lumon/lumon").same_build(&running));
        assert!(!sample(2, "0b62a3b", "/tmp/lumon/lumon").same_build(&running));
        let mut newer = sample(2, "0b62a3b", "/opt/lumon/lumon");
        newer.version = Some("0.1.2".to_string());
        assert!(!newer.same_build(&running));
        // Older builds never report their identity and always count as different.
        let unreported = Identity {
            version: None,
            build: None,
            ..running.clone()
        };
        assert!(!sample(2, "0b62a3b", "/opt/lumon/lumon").same_build(&unreported));
    }

    #[cfg(windows)]
    #[test]
    fn windows_paths_compare_without_case() {
        assert!(same_path(
            Path::new(r"D:\Tools\Lumon\lumon.exe"),
            Path::new(r"d:\tools\lumon\LUMON.EXE")
        ));
        assert_eq!(
            normalize(Path::new(r"\\?\C:\Windows")),
            PathBuf::from(r"C:\Windows")
        );
    }

    #[test]
    fn this_build_reports_itself() {
        let this = Identity::this().expect("eigener Prozess");
        assert_eq!(this.version.as_deref(), Some(env!("CARGO_PKG_VERSION")));
        assert!(this.path.is_some());
        assert!(this.same_build(&this));
    }

    fn frame(prompt: &mut Prompt, context: &egui::Context, events: Vec<egui::Event>) -> bool {
        let mut output = context.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(560.0, 420.0),
                )),
                events,
                ..Default::default()
            },
            |ui| prompt.show(ui),
        );
        output.textures_delta.clear();
        output
            .viewport_output
            .values()
            .any(|viewport| viewport.commands.contains(&egui::ViewportCommand::Close))
    }

    #[test]
    fn escape_closes_only_the_question() {
        let this = Identity::this().unwrap();
        let mut running = this.clone();
        running.build = Some("0b62a3b".to_string());
        running.process.start_time += 1;
        let mut prompt = Prompt::new(this, running);
        let context = egui::Context::default();
        crate::theme::install(&context);
        assert!(!frame(&mut prompt, &context, Vec::new()));
        assert_eq!(prompt.step, Step::Ask);
        assert!(
            frame(
                &mut prompt,
                &context,
                vec![egui::Event::Key {
                    key: egui::Key::Escape,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }]
            ),
            "Escape schließt nur die Frage"
        );
        assert_eq!(prompt.step, Step::Ask);
    }

    /// A process without a Lumon window cannot accept a close request. Explain this in the dialog
    /// and leave the process running.
    #[cfg(windows)]
    #[test]
    fn a_switch_that_cannot_ask_says_why_and_ends_nothing() {
        let mut child = std::process::Command::new("cmd")
            .args(["/C", "ping", "-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        let running = Identity {
            process: ProcKey {
                pid,
                start_time: crate::platform::procinfo::start_time(pid).unwrap(),
            },
            version: None,
            build: None,
            path: None,
            file_time: None,
        };
        let mut prompt = Prompt::new(Identity::this().unwrap(), running);
        prompt.lock_free = || false;
        prompt.switch();
        assert_eq!(
            prompt.step,
            Step::Failed("The running Lumon has no window to close".to_string())
        );
        assert!(child.try_wait().unwrap().is_none(), "läuft weiter");
        child.kill().unwrap();
        child.wait().unwrap();
    }

    static FREE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    static STARTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    /// After requesting shutdown, check the lock each frame. Launch this build only when the
    /// running app releases it.
    #[test]
    fn a_switch_starts_this_build_only_once_the_lock_is_free() {
        use std::sync::atomic::Ordering;
        let this = Identity::this().unwrap();
        let mut prompt = Prompt::new(this.clone(), this);
        prompt.lock_free = || FREE.load(Ordering::SeqCst);
        prompt.start = || {
            STARTS.fetch_add(1, Ordering::SeqCst);
            Ok(())
        };
        let context = egui::Context::default();
        prompt.step = Step::Closing(Instant::now());
        prompt.follow(&context);
        assert_eq!(STARTS.load(Ordering::SeqCst), 0, "Sperre noch gehalten");
        assert!(
            context.has_requested_repaint(),
            "wartet im nächsten Bild weiter"
        );
        FREE.store(true, Ordering::SeqCst);
        let mut output = context.run_ui(egui::RawInput::default(), |ui| prompt.follow(ui.ctx()));
        output.textures_delta.clear();
        assert_eq!(STARTS.load(Ordering::SeqCst), 1);
        assert!(
            output
                .viewport_output
                .values()
                .any(|viewport| viewport.commands.contains(&egui::ViewportCommand::Close))
        );
        prompt.follow(&context);
        assert_eq!(
            STARTS.load(Ordering::SeqCst),
            1,
            "bis das Fenster zu ist, startet nichts ein zweites Mal"
        );
        prompt.step = Step::Closing(Instant::now() - CLOSE_WAIT);
        FREE.store(false, Ordering::SeqCst);
        prompt.follow(&context);
        assert!(
            matches!(prompt.step, Step::Failed(_)),
            "gibt nach der Frist auf"
        );
    }

    #[test]
    fn versions_order_by_semver_and_unknown_stays_unordered() {
        use Ordering::{Equal, Greater, Less};
        assert_eq!(version_order(Some("0.1.10"), Some("0.1.9")), Some(Greater));
        assert_eq!(version_order(Some("0.2.0"), Some("0.10.0")), Some(Less));
        assert_eq!(
            version_order(Some("1.0.0"), Some("1.0.0-rc.1")),
            Some(Greater)
        );
        assert_eq!(
            version_order(Some("1.0.0+abc"), Some("1.0.0+def")),
            Some(Equal)
        );
        assert_eq!(version_order(Some("1.0.0-alpha"), Some("1.0.0-beta")), None);
        assert_eq!(version_order(Some("0.1.1"), None), None);
        assert_eq!(version_order(Some("0.1"), Some("0.1.1")), None);
        assert_eq!(version_order(Some("dev"), Some("0.1.1")), None);
    }

    /// A later copy date cannot make an older version newer. Equal or unknown versions have no
    /// established order.
    #[test]
    fn the_headline_follows_the_version_not_the_file_date() {
        let mut this = Identity::this().unwrap();
        this.version = Some("0.1.1".to_string());
        this.file_time = Some(1_000);
        let mut running = this.clone();
        running.version = Some("0.1.2".to_string());
        running.file_time = Some(500);
        let mut prompt = Prompt::new(this, running);
        assert_eq!(
            prompt.headline(),
            "This start is older than the running Lumon."
        );
        prompt.running.version = Some("0.1.0".to_string());
        prompt.running.file_time = Some(5_000);
        assert_eq!(
            prompt.headline(),
            "This start is newer than the running Lumon."
        );
        prompt.running.version = Some("0.1.1".to_string());
        prompt.running.build = Some("0b62a3b".to_string());
        assert_eq!(
            prompt.headline(),
            "This start differs from the running Lumon."
        );
        prompt.running.version = None;
        prompt.running.build = None;
        prompt.running.file_time = Some(1);
        assert_eq!(
            prompt.headline(),
            "This start differs from the running Lumon."
        );
    }
}
