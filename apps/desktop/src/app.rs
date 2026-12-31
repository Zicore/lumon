//! Application shell with a left status rail, pages, details and process actions.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use eframe::egui::{self, Align2, Color32, Key, RichText, Sense, pos2, vec2};
use mon_diagnose::{Kind, Symptom};
use mon_model::{ProcKey, SourceId};
use mon_runtime::{Engine, Options, Role, Wait, now_ms};

use crate::charts::TimeRange;
use crate::data::Data;
use crate::i18n::{self, t, tf};
use crate::source::{Action, Picked, Sources, Target};
use crate::theme::{self, colors, icon, icons, regular, semibold, with_alpha};
use crate::{details, history, kit, overview, processes, resources, storage};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Page {
    Computers,
    Overview,
    /// What local agents are working on, with the Agents extension.
    Agents,
    Processes,
    /// On-demand load analysis.
    Analysis,
    Cpu,
    Memory,
    Disks,
    Gpu,
    Network,
    Storage,
    History,
    Autostarts,
    Sensors,
    Settings,
}

impl Page {
    pub fn is_device(self) -> bool {
        matches!(
            self,
            Self::Cpu | Self::Memory | Self::Disks | Self::Gpu | Self::Network | Self::Sensors
        )
    }
}

pub const RANGES: [(u64, &str); 4] = [(60, "1m"), (300, "5m"), (900, "15m"), (3600, "1h")];
const STATUS_SECONDS: u64 = 8;
/// Time allowed for the background process to finish recording and exit.
#[cfg(windows)]
const BACKGROUND_STOP_WAIT: Duration = Duration::from_secs(10);
const RAIL_WIDTH: f32 = 186.0;
const DETAILS_WIDTH: f32 = 330.0;

/// Termination confirmation with a preview of affected processes.
pub struct KillRequest {
    /// Machine the prompt applies to. Valid only while that same machine is displayed.
    pub source: SourceId,
    pub label: String,
    pub targets: Vec<Target>,
    pub protected: usize,
    pub ports: Vec<u16>,
}

pub struct App {
    pub engine: Engine,
    /// Known machines. The view fields below belong to the displayed machine.
    pub sources: Sources,
    pub data: Data,
    pub page: Page,
    pub range_seconds: u64,
    /// Selected time. `None` follows live data.
    pub cursor_ms: Option<u64>,
    pub frozen_end_ms: Option<u64>,
    pub selection: Option<Picked>,
    /// Open command palette.
    pub palette: Option<crate::palette::PaletteState>,
    palette_shown: bool,
    /// Last window placement, saved on exit. Empty for automated runs.
    window: Option<crate::window::Saved>,
    /// Executable path for the selection, read once.
    pub selection_path: Option<(ProcKey, Option<String>)>,
    /// Drive selected for the Disk page charts.
    pub drive: Option<String>,
    /// GPU page adapter index in `SystemMetric::gpus`. `None` selects the primary GPU.
    pub gpu: Option<usize>,
    pub show_all_ports: bool,
    pub lane_metric: history::LaneMetric,
    pub expanded: HashSet<String>,
    pub filter: String,
    pub focus_filter: bool,
    pub throttled: HashSet<ProcKey>,
    pub suspended: HashSet<ProcKey>,
    pub status: Option<(String, Instant, bool)>,
    pub kill_request: Option<KillRequest>,
    pub incidents: history::IncidentState,
    pub recordings: crate::recordings::RecordingState,
    pub order: processes::RowOrder,
    /// Ranking order for each page.
    pub top_orders: std::collections::HashMap<Page, processes::RowOrder>,
    pub storage: storage::StorageState,
    pub autostarts: crate::autostarts::AutostartState,
    pub screenshot: Option<ScreenshotJob>,
    scan_on_start: bool,
    /// On-demand load analysis. Results survive page and machine changes until the next run.
    pub load_analysis: crate::analysis::State,
    /// `--analyze` starts analysis at launch, for example to capture screenshots.
    analyze_on_start: bool,
    select_on_start: Option<String>,
    /// Use sample data in place of measurements.
    pub demo: bool,
    pub show_all_findings: bool,
    /// Hide the all-clear message across restarts until re-enabled in Settings.
    pub all_clear_dismissed: bool,
    /// Show memory as a treemap.
    pub memory_map: bool,
    pub process_view: crate::data::ProcessView,
    /// Include free and unattributed memory in the treemap.
    pub memory_map_free: bool,
    review_on_start: bool,
    #[cfg(windows)]
    pub autostart: bool,
    /// Background recording restart in progress. A worker thread returns the result.
    #[cfg(windows)]
    pub background_job: Option<std::sync::mpsc::Receiver<Result<(), String>>>,
    /// Extensions and the machines they report.
    pub extensions: crate::extensions::Extensions,
    pub agents: crate::agents::AgentsState,
    #[cfg(windows)]
    pub sensors: crate::sensors::SensorState,
}

/// Initial page from the command line, for example `--page cpu`.
fn page_from_args() -> Page {
    let args: Vec<String> = std::env::args().collect();
    let Some(position) = args.iter().position(|arg| arg == "--page") else {
        return Page::Overview;
    };
    match args.get(position + 1).map(String::as_str) {
        Some("computers") => Page::Computers,
        Some("agents") => Page::Agents,
        Some("processes" | "process-tree" | "single-processes") => Page::Processes,
        Some("analysis") => Page::Analysis,
        Some("cpu") => Page::Cpu,
        Some("memory" | "memory-map" | "memory-map-free") => Page::Memory,
        Some("disks") => Page::Disks,
        Some("gpu") => Page::Gpu,
        Some("network") => Page::Network,
        Some("storage") => Page::Storage,
        Some("history" | "recordings") => Page::History,
        Some("autostarts" | "startup") => Page::Autostarts,
        Some("sensors") => Page::Sensors,
        Some("settings") => Page::Settings,
        Some("devices" | "performance") => Page::Cpu,
        _ => Page::Overview,
    }
}

/// Automated startup screenshot for regression tests, e.g. `--screenshot file.bmp --after 8`.
pub struct ScreenshotJob {
    path: std::path::PathBuf,
    at: Instant,
    requested: bool,
}

fn scan_requested() -> bool {
    std::env::args().any(|arg| arg == "--scan")
}

pub fn screenshot_from_args() -> Option<ScreenshotJob> {
    let args: Vec<String> = std::env::args().collect();
    let path = args.iter().position(|arg| arg == "--screenshot")?;
    let seconds: u64 = args
        .iter()
        .position(|arg| arg == "--after")
        .and_then(|position| args.get(position + 1))
        .and_then(|value| value.parse().ok())
        .unwrap_or(5);
    Some(ScreenshotJob {
        path: args.get(path + 1)?.into(),
        at: Instant::now() + Duration::from_secs(seconds),
        requested: false,
    })
}

/// Maximum wait for a drawable window once a screenshot is due.
const SCREENSHOT_PATIENCE: Duration = Duration::from_secs(30);

#[cfg(test)]
impl ScreenshotJob {
    /// For headless tests, schedule a screenshot that is already `overdue`.
    pub fn due(path: &str, overdue: Duration) -> Self {
        Self {
            path: path.into(),
            at: Instant::now() - overdue,
            requested: false,
        }
    }
}

/// Capture when due and the window has pixels, then close it. If the window stays empty for too
/// long, exit without a screenshot.
pub fn take_screenshot(job: &mut ScreenshotJob, context: &egui::Context) {
    if job.requested {
        return;
    }
    let now = Instant::now();
    if now < job.at {
        context.request_repaint_after(Duration::from_millis(250));
        return;
    }
    if !context.input(|input| has_pixels(input.viewport())) {
        if now >= job.at + SCREENSHOT_PATIENCE {
            job.requested = true;
            eprintln!(
                "No screenshot written to {}: the window has no pixels (minimized?)",
                job.path.display()
            );
            context.send_viewport_cmd(egui::ViewportCommand::Close);
        } else {
            context.request_repaint_after(Duration::from_millis(250));
        }
        return;
    }
    job.requested = true;
    let path = job.path.clone();
    let closer = context.clone();
    context.request_screenshot(move |image| {
        save_screenshot(&path, &image);
        closer.send_viewport_cmd(egui::ViewportCommand::Close);
        closer.request_repaint();
    });
}

/// Skip writing an empty image if the window was minimized between request and capture. See
/// `image_from_gl_rows` in `vendor/egui_glow`.
pub(crate) fn save_screenshot(path: &std::path::Path, image: &egui::ColorImage) {
    if image.pixels.is_empty() {
        eprintln!(
            "No screenshot written to {}: the window had no pixels (minimized?)",
            path.display()
        );
        return;
    }
    let _ = write_bmp(path, image);
}

/// Check for a drawable area. On Windows, winit calls `GetClientRect`, which reports 0 × 0 for
/// a minimized window. Assume capture is possible when the size is unknown, as on Wayland.
fn has_pixels(viewport: &egui::ViewportInfo) -> bool {
    viewport.minimized != Some(true)
        && viewport
            .inner_rect
            .is_none_or(|rect| rect.width() > 0.0 && rect.height() > 0.0)
}

/// Write a top-down 32-bit BMP without an extra dependency.
fn write_bmp(path: &std::path::Path, image: &egui::ColorImage) -> std::io::Result<()> {
    let [width, height] = image.size;
    let pixel_bytes = width * height * 4;
    let mut data = Vec::with_capacity(54 + pixel_bytes);
    data.extend_from_slice(b"BM");
    data.extend_from_slice(&((54 + pixel_bytes) as u32).to_le_bytes());
    data.extend_from_slice(&[0; 4]);
    data.extend_from_slice(&54u32.to_le_bytes());
    data.extend_from_slice(&40u32.to_le_bytes());
    data.extend_from_slice(&(width as i32).to_le_bytes());
    data.extend_from_slice(&(-(height as i32)).to_le_bytes());
    data.extend_from_slice(&1u16.to_le_bytes());
    data.extend_from_slice(&32u16.to_le_bytes());
    data.extend_from_slice(&[0; 24]);
    for pixel in &image.pixels {
        data.extend_from_slice(&[pixel.b(), pixel.g(), pixel.r(), 255]);
    }
    std::fs::write(path, data)
}

impl App {
    /// Headless test setup with recording disabled and no history loaded.
    #[cfg(test)]
    pub fn for_test() -> Self {
        let mut app = Self {
            // Use isolated names so tests never follow the machine's active collector.
            engine: Engine::start(Options::quiet(mon_ipc::Names::for_test("app"))),
            sources: Sources::new(crate::source::local_info(false)),
            data: Data::default(),
            page: Page::Overview,
            range_seconds: 60,
            cursor_ms: None,
            frozen_end_ms: None,
            selection: None,
            palette: None,
            palette_shown: false,
            window: None,
            selection_path: None,
            drive: None,
            gpu: None,
            show_all_ports: false,
            lane_metric: history::LaneMetric::default(),
            expanded: HashSet::new(),
            filter: String::new(),
            focus_filter: false,
            throttled: HashSet::new(),
            suspended: HashSet::new(),
            status: None,
            kill_request: None,
            incidents: history::IncidentState::default(),
            recordings: crate::recordings::RecordingState::new(true),
            order: processes::RowOrder::default(),
            top_orders: std::collections::HashMap::new(),
            storage: storage::StorageState::default(),
            // Tests must never read or change real startup entries.
            autostarts: crate::autostarts::AutostartState::demo(),
            screenshot: None,
            scan_on_start: false,
            load_analysis: Default::default(),
            analyze_on_start: false,
            select_on_start: None,
            demo: false,
            show_all_findings: false,
            all_clear_dismissed: false,
            memory_map: false,
            process_view: crate::data::ProcessView::Grouped,
            memory_map_free: false,
            review_on_start: false,
            #[cfg(windows)]
            autostart: false,
            #[cfg(windows)]
            background_job: None,
            extensions: crate::extensions::Extensions::default(),
            agents: Default::default(),
            #[cfg(windows)]
            sensors: crate::sensors::SensorState::default(),
        };
        app.bind_local();
        app
    }

    pub fn new(context: &egui::Context) -> Self {
        theme::install(context);
        i18n::load();
        let repaint = context.clone();
        let demo = std::env::args().any(|arg| arg == "--demo");
        theme::load(
            context,
            demo || std::env::args().any(|arg| arg == "--screenshot"),
        );
        let mut data = Data::default();
        let mut incidents = history::IncidentState::default();
        let mut storage = storage::StorageState::default();
        let mut autostarts = crate::autostarts::AutostartState::default();
        if demo {
            crate::demo::fill(&mut data);
            incidents.use_demo(&data);
            storage.use_demo();
            autostarts.use_demo();
        }
        // Follow the background collector if active. Otherwise capture and record locally. An
        // elevated app requests a handoff from a basic-mode collector.
        let engine = Engine::start(Options {
            record: !demo,
            load_history: !demo,
            keep_seconds: mon_runtime::ANALYSIS_SECONDS,
            on_update: Some(Box::new(move || repaint.request_repaint())),
            follow: true,
            prefer_capture: crate::platform::is_elevated(),
            names: if demo {
                mon_ipc::Names::for_test("demo")
            } else {
                mon_ipc::Names::production()
            },
        });
        let mut app = Self {
            engine,
            sources: Sources::new(crate::source::local_info(!demo)),
            data,
            page: page_from_args(),
            range_seconds: 60,
            cursor_ms: None,
            frozen_end_ms: None,
            selection: None,
            palette: None,
            palette_shown: false,
            window: None,
            selection_path: None,
            drive: None,
            gpu: None,
            show_all_ports: false,
            lane_metric: history::LaneMetric::default(),
            expanded: {
                // `--expand <row>` expands a process row for screenshots.
                let args: Vec<String> = std::env::args().collect();
                args.iter()
                    .position(|arg| arg == "--expand")
                    .and_then(|position| args.get(position + 1))
                    .map(|label| format!("/{label}"))
                    .into_iter()
                    .collect()
            },
            filter: String::new(),
            focus_filter: false,
            throttled: HashSet::new(),
            suspended: HashSet::new(),
            status: None,
            kill_request: None,
            incidents,
            recordings: {
                let mut state = crate::recordings::RecordingState::new(demo);
                let args: Vec<_> = std::env::args().collect();
                state.selected = args
                    .windows(2)
                    .any(|pair| pair[0] == "--page" && pair[1] == "recordings");
                state
            },
            order: processes::RowOrder::default(),
            top_orders: std::collections::HashMap::new(),
            storage,
            autostarts,
            screenshot: screenshot_from_args(),
            scan_on_start: scan_requested(),
            load_analysis: Default::default(),
            analyze_on_start: std::env::args().any(|arg| arg == "--analyze"),
            demo,
            show_all_findings: false,
            all_clear_dismissed: !demo && crate::overview::all_clear_hidden_saved(),
            memory_map: std::env::args().any(|arg| arg.starts_with("memory-map")),
            process_view: if std::env::args().any(|arg| arg == "process-tree") {
                crate::data::ProcessView::Tree
            } else if std::env::args().any(|arg| arg == "single-processes") {
                crate::data::ProcessView::Single
            } else {
                crate::data::ProcessView::Grouped
            },
            memory_map_free: std::env::args().any(|arg| arg == "memory-map-free"),
            review_on_start: std::env::args().any(|arg| arg == "--review-latest"),
            select_on_start: {
                let args: Vec<String> = std::env::args().collect();
                args.iter()
                    .position(|arg| arg == "--select")
                    .and_then(|position| args.get(position + 1).cloned())
            },
            #[cfg(windows)]
            autostart: crate::platform::instance::autostart_enabled(),
            #[cfg(windows)]
            background_job: None,
            extensions: if demo {
                crate::extensions::Extensions::default()
            } else {
                crate::extensions::Extensions::discover(
                    std::env::current_exe()
                        .ok()
                        .and_then(|exe| Some(exe.parent()?.join("plugins")))
                        .unwrap_or_default(),
                    mon_collect::data_dir().join("extensions.txt"),
                    &crate::extensions::release_packages(),
                    Instant::now(),
                )
            },
            agents: crate::agents::AgentsState::new(demo.then(crate::demo::agent_report)),
            #[cfg(windows)]
            sensors: crate::sensors::SensorState::detect(),
        };
        // Add a second demo machine to test switching machines.
        if std::env::args().any(|arg| arg.starts_with("--demo-remote")) {
            let (info, data) = crate::source::demo_remote();
            let id = info.id;
            app.add_source(info, data);
            // `--demo-remote=show` selects it at startup for screenshots.
            if std::env::args().any(|arg| arg == "--demo-remote=show") {
                app.switch_source(id);
            }
        }
        app.bind_local();
        app
    }

    pub fn is_frozen(&self) -> bool {
        self.frozen_end_ms.is_some()
    }

    pub fn is_reviewing(&self) -> bool {
        self.data.review.is_some()
    }

    /// Process actions require a live local view.
    pub fn can_act(&self) -> bool {
        !self.demo
            && self.local().is_some()
            && !self.is_reviewing()
            && self.cursor_ms.is_none()
            && !self.is_frozen()
    }

    /// Toggle throttling based on current state.
    pub fn toggle_throttle(&mut self, targets: &[Target]) {
        if targets
            .iter()
            .any(|target| self.throttled.contains(&target.key()))
        {
            for key in self.act("Unthrottled", targets, Action::Unthrottle) {
                self.throttled.remove(&key);
            }
        } else {
            let done = self.act("Throttled", targets, Action::Throttle);
            self.throttled.extend(done);
        }
    }

    /// Suspend or resume according to current state.
    pub fn toggle_suspend(&mut self, targets: &[Target]) {
        if targets
            .iter()
            .any(|target| self.suspended.contains(&target.key()))
        {
            for key in self.act("Resumed", targets, Action::Resume) {
                self.suspended.remove(&key);
            }
        } else {
            let done = self.act("Suspended", targets, Action::Suspend);
            self.suspended.extend(done);
        }
    }

    /// Open the termination prompt, excluding protected processes.
    pub fn request_end(&mut self, node: &Picked) {
        let (targets, _) = self.targets_of(node);
        if !self.can_act() || targets.is_empty() {
            return;
        }
        let mut ports: Vec<u16> = targets
            .iter()
            .filter_map(|target| self.data.tcp.get(&target.key().pid))
            .flat_map(|tcp| tcp.listening.iter().copied())
            .collect();
        ports.sort_unstable();
        ports.dedup();
        self.kill_request = Some(KillRequest {
            source: self.source().id,
            label: node.label.clone(),
            protected: node.members.len() - targets.len(),
            targets,
            ports,
        });
    }

    /// Visible time range.
    pub fn range(&self) -> TimeRange {
        if let Some(review) = &self.data.review {
            return TimeRange {
                from_ms: review.frames.first().map_or(0, |frame| frame.time_ms),
                to_ms: review.frames.last().map_or(0, |frame| frame.time_ms),
            };
        }
        let end = self.frozen_end_ms.unwrap_or_else(|| {
            self.data
                .frames
                .last()
                .map_or_else(now_ms, |frame| frame.time_ms)
        });
        TimeRange {
            from_ms: end.saturating_sub(self.range_seconds * 1000),
            to_ms: end,
        }
    }

    pub fn set_status(&mut self, text: String, ok: bool) {
        self.status = Some((text, Instant::now(), ok));
    }

    pub fn act(&mut self, done: &str, targets: &[Target], action: Action) -> Vec<ProcKey> {
        // Never pass remote PIDs to local process APIs. Accept only targets selected on this
        // machine that are still alive here.
        let results: Option<Vec<(ProcKey, Result<(), String>)>> = self.local().map(|local| {
            targets
                .iter()
                .map(|target| match local.process(target) {
                    Some(process) => (target.key(), process.apply(action)),
                    None => (target.key(), Err(t("Process not found").to_string())),
                })
                .collect()
        });
        let Some(results) = results else {
            self.set_status(t("Only possible on this computer").to_string(), false);
            return Vec::new();
        };
        let mut succeeded = Vec::new();
        let mut errors = Vec::new();
        for (key, result) in results {
            match result {
                Ok(()) => succeeded.push(key),
                Err(error) => errors.push(error),
            }
        }
        let text = if errors.is_empty() {
            if succeeded.len() == 1 {
                tf("{}: 1 process", &[t(done)])
            } else {
                tf("{}: {} processes", &[t(done), &succeeded.len().to_string()])
            }
        } else {
            tf(
                "{}: {} processes, {} failed ({})",
                &[
                    t(done),
                    &succeeded.len().to_string(),
                    &errors.len().to_string(),
                    &errors[0],
                ],
            )
        };
        self.set_status(text, errors.is_empty());
        succeeded
    }

    /// Switch pages and clear incompatible view state.
    pub fn open(&mut self, page: Page) {
        self.page = page;
    }

    /// Select a node only if it belongs to the displayed data. Ignore delayed commands after a
    /// machine switch.
    pub fn select(&mut self, node: Picked) {
        if self.shows_origin_of(&node) {
            self.selection = Some(node);
        }
    }

    pub(crate) fn page_status(&self, page: Page, context: &egui::Context) -> Option<Color32> {
        let report = self.data.active_report(self.cursor_ms);
        let mut level = None;
        for finding in &report.findings {
            let target = match finding.kind {
                Kind::CpuSaturated
                | Kind::KernelLoad
                | Kind::ProcessStorm
                | Kind::HeatCpu
                | Kind::Throttled => Page::Cpu,
                Kind::MemoryLow | Kind::CommitHigh => Page::Memory,
                Kind::DiskBusy => Page::Disks,
                Kind::GpuFull | Kind::HeatGpu => Page::Gpu,
                Kind::WindowHung | Kind::EventsLost | Kind::Unknown => Page::Overview,
            };
            if target == page {
                let color = if finding.symptom == Symptom::Hang {
                    colors(context).critical
                } else {
                    colors(context).warning
                };
                if level != Some(colors(context).critical) {
                    level = Some(color);
                }
            }
        }
        level
    }

    pub(crate) fn rail(&mut self, ui: &mut egui::Ui) {
        // The top bar shows the machine name and demo indicator.
        ui.add_space(10.0);

        if crate::computers::available(self) {
            self.rail_entry(ui, Page::Computers, icon::COMPUTER, "Computers", None);
            ui.add_space(6.0);
            kit::rule(ui);
            ui.add_space(6.0);
        }

        self.rail_entry(ui, Page::Overview, icon::HOME, "Overview", None);
        if crate::agents::available(self) {
            self.rail_entry(ui, Page::Agents, icon::BOLT, "Agents", None);
        }
        let simple: [(Page, &str, &str); 2] = [
            (Page::Processes, icon::LIST, "Processes"),
            (Page::Cpu, icon::CPU, "Performance"),
        ];
        for (page, glyph, name) in simple {
            self.rail_entry(ui, page, glyph, name, None);
        }
        // Show active measurements on every page.
        let progress = self
            .load_analysis
            .progress()
            .map(|seconds| format!("{seconds}/{} s", crate::analysis::SECONDS));
        self.rail_entry(
            ui,
            Page::Analysis,
            icon::SEARCH,
            "Analysis",
            progress.as_deref(),
        );
        ui.add_space(6.0);
        kit::rule(ui);
        ui.add_space(6.0);
        let extras: [(Page, &str, &str); 3] = [
            (Page::Storage, icon::STORAGE, "Storage"),
            (Page::History, icon::HISTORY, "History"),
            (Page::Autostarts, icon::AUTOSTART, "Autostarts"),
        ];
        for (page, glyph, name) in extras {
            self.rail_entry(ui, page, glyph, name, None);
        }

        ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
            ui.add_space(8.0);
            self.rail_entry(ui, Page::Settings, icon::SETTINGS, "Settings", None);
        });
    }

    fn rail_entry(
        &mut self,
        ui: &mut egui::Ui,
        page: Page,
        glyph: &str,
        name: &str,
        value: Option<&str>,
    ) {
        let performance = name == "Performance";
        let selected = if performance {
            self.page.is_device()
        } else {
            self.page == page
        };
        let (rect, response) =
            ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::click());
        let name = t(name);
        kit::describe(ui, &response, name);
        let painter = ui.painter_at(rect);
        if selected {
            painter.rect_filled(
                rect.shrink2(vec2(6.0, 1.0)),
                4.0,
                with_alpha(colors(ui.ctx()).accent, 40),
            );
        } else if response.hovered() {
            painter.rect_filled(
                rect.shrink2(vec2(6.0, 1.0)),
                4.0,
                with_alpha(colors(ui.ctx()).ink, 12),
            );
        }
        painter.text(
            pos2(rect.left() + 16.0, rect.center().y),
            Align2::LEFT_CENTER,
            glyph,
            icons(14.0),
            if selected {
                colors(ui.ctx()).ink
            } else {
                colors(ui.ctx()).ink_soft
            },
        );
        painter.text(
            pos2(rect.left() + 40.0, rect.center().y),
            Align2::LEFT_CENTER,
            name,
            if selected {
                semibold(13.5)
            } else {
                regular(13.5)
            },
            if selected {
                colors(ui.ctx()).ink
            } else {
                colors(ui.ctx()).ink_soft
            },
        );
        if let Some(value) = value {
            painter.text(
                pos2(rect.right() - 14.0, rect.center().y),
                Align2::RIGHT_CENTER,
                value,
                regular(12.5),
                colors(ui.ctx()).ink_soft,
            );
        }
        let status = if performance {
            [Page::Cpu, Page::Memory, Page::Disks, Page::Gpu]
                .into_iter()
                .filter_map(|page| self.page_status(page, ui.ctx()))
                .reduce(|a, b| if a == colors(ui.ctx()).critical { a } else { b })
        } else {
            self.page_status(page, ui.ctx())
        };
        if let Some(color) = status {
            painter.circle_filled(pos2(rect.right() - 14.0, rect.center().y), 4.0, color);
        }
        if response.clicked() {
            self.open(page);
        }
    }

    /// Remember window placement, preserving the previous size while maximized.
    fn remember_window(&mut self, context: &egui::Context) {
        if self.screenshot.is_some() || self.demo {
            return;
        }
        let (outer, inner, maximized) = context.input(|input| {
            let viewport = input.viewport();
            (
                viewport.outer_rect,
                viewport.inner_rect,
                viewport.maximized.unwrap_or(false),
            )
        });
        let (Some(outer), Some(inner)) = (outer, inner) else {
            return;
        };
        let previous = self.window.unwrap_or_default();
        self.window = Some(if maximized {
            crate::window::Saved {
                maximized,
                ..previous
            }
        } else {
            crate::window::Saved {
                x: outer.left(),
                y: outer.top(),
                width: inner.width(),
                height: inner.height(),
                maximized,
            }
        });
    }

    #[cfg(windows)]
    pub(crate) fn set_autostart(&mut self, enabled: bool) {
        use crate::platform::instance::{disable_autostart, enable_autostart};
        let recorder = std::env::current_exe()
            .ok()
            .map(|exe| exe.with_file_name("collectord.exe"));
        let result = match (enabled, &recorder) {
            (true, Some(path)) if path.exists() => {
                let started = std::process::Command::new(path).spawn().map(|_| ());
                enable_autostart(path).and_then(|()| started.map_err(|error| error.to_string()))
            }
            (true, _) => Err(t("collectord.exe not found next to this program").to_string()),
            (false, _) => {
                // Stop the background process immediately, even before sign-out.
                let result = disable_autostart();
                crate::platform::instance::request_background_stop();
                result
            }
        };
        match result {
            Ok(()) => {
                self.autostart = enabled;
                let text = if enabled {
                    t("Background recording on")
                } else {
                    t("Background recording off")
                };
                self.set_status(text.to_string(), true);
            }
            Err(error) => self.set_status(error, false),
        }
    }

    /// Restart background recording with the executable next to this app, for example after an
    /// update. Wait on a worker thread to keep the window responsive.
    #[cfg(windows)]
    pub(crate) fn restart_background(&mut self) {
        use crate::platform::instance::{background_running, request_background_stop};
        let Some(path) = std::env::current_exe()
            .ok()
            .map(|exe| exe.with_file_name("collectord.exe"))
            .filter(|path| path.exists())
        else {
            self.set_status(
                t("collectord.exe not found next to this program").to_string(),
                false,
            );
            return;
        };
        let Some(recorders) = self.local().map(|local| local.background_recorders()) else {
            self.set_status(t("Only possible on this computer").to_string(), false);
            return;
        };
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            request_background_stop();
            let mut begin = Instant::now();
            let mut recorders = Some(recorders);
            while background_running() {
                if begin.elapsed() > BACKGROUND_STOP_WAIT {
                    // Older versions ignore the request. Try terminating the process once.
                    if let Some(recorders) = recorders.take()
                        && recorders.end()
                    {
                        begin = Instant::now();
                        continue;
                    }
                    let _ = sender.send(Err(t(
                        "The running background recording could not be ended. Sign out and in again.",
                    )
                    .to_string()));
                    return;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            let started = std::process::Command::new(path)
                .spawn()
                .map(|_| ())
                .map_err(|error| error.to_string());
            let _ = sender.send(started);
        });
        self.background_job = Some(receiver);
    }

    /// Register newly reported machines and apply their latest snapshots.
    fn poll_extensions(&mut self, context: &egui::Context) {
        let changes = self.extensions.poll(Instant::now());
        self.apply_extension_changes(changes);
        let local = self.local_data();
        let generation = local.generation;
        if generation != self.agents.watched && self.extensions.follows_agents() {
            let watch = crate::agent_work::watch(&local.tree, &local.catalog);
            self.extensions.watch_agents(watch);
            self.agents.watched = generation;
        }
        if self.extensions.backlog() {
            // Schedule another frame soon, but limit the backlog processed per frame.
            context.request_repaint_after(Duration::from_millis(16));
        } else if self.extensions.any_running() {
            context.request_repaint_after(Duration::from_millis(500));
        }
    }

    pub(crate) fn apply_extension_changes(&mut self, changes: Vec<crate::extensions::Change>) {
        for change in changes {
            match change {
                crate::extensions::Change::Source(info) => self.add_source(info, Data::default()),
                crate::extensions::Change::Reset(id) => self.reset_source(id),
            }
        }
        let feeds: Vec<_> = self
            .extensions
            .feeds()
            .map(|feed| (feed.id, std::sync::Arc::clone(&feed.shared)))
            .collect();
        for (id, shared) in feeds {
            if let Some(data) = self.data_of_mut(id) {
                data.sync(&shared);
            }
        }
    }

    #[cfg(windows)]
    fn poll_background_job(&mut self, context: &egui::Context) {
        let Some(receiver) = &self.background_job else {
            return;
        };
        match receiver.try_recv() {
            Ok(Ok(())) => {
                self.background_job = None;
                self.set_status(t("Background recording restarted").to_string(), true);
            }
            Ok(Err(error)) => {
                self.background_job = None;
                self.set_status(error, false);
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                context.request_repaint_after(Duration::from_millis(300));
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => self.background_job = None,
        }
    }

    /// Page header with title, time range and live or pause controls.
    pub fn page_header(&mut self, ui: &mut egui::Ui, glyph: &str, title: &str) {
        self.page_header_with(ui, glyph, title, None);
    }

    /// Page header with extra text beside the title, such as a device name.
    pub fn page_header_with(
        &mut self,
        ui: &mut egui::Ui,
        glyph: &str,
        title: &str,
        note: Option<&str>,
    ) {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(glyph)
                    .font(icons(16.0))
                    .color(colors(ui.ctx()).ink_soft),
            );
            ui.label(RichText::new(t(title)).font(semibold(18.0)));
            if let Some(note) = note {
                ui.add_space(6.0);
                ui.label(
                    RichText::new(note)
                        .font(regular(12.5))
                        .color(colors(ui.ctx()).ink_faint),
                );
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                self.time_controls(ui);
            });
        });
    }

    fn time_controls(&mut self, ui: &mut egui::Ui) {
        if self.is_reviewing() {
            if kit::icon_button(ui, icon::BACK, "Live", "Back to live view (Esc)").clicked() {
                self.back_to_live();
            }
            if let Some(review) = &self.data.review {
                let ago = now_ms().saturating_sub(review.start_ms) / 1000;
                ui.label(
                    RichText::new(tf("Recording, {} ago", &[&theme::duration(ago)]))
                        .color(colors(ui.ctx()).warning)
                        .font(regular(12.5)),
                );
                if let Some(note) = &review.note {
                    crate::history::incomplete(ui, note);
                }
            }
            return;
        }
        let frozen = self.is_frozen();
        let (glyph, tip) = if frozen {
            (icon::PLAY, "Resume (Space)")
        } else {
            (icon::PAUSE, "Pause (Space)")
        };
        if kit::glyph_button(ui, glyph, tip).clicked() {
            self.toggle_freeze();
        }
        if self.cursor_ms.is_some() || frozen {
            if kit::icon_button(ui, icon::BACK, "Now", "Back to now (Esc)").clicked() {
                self.back_to_live();
            }
        } else {
            let (dot, _) = ui.allocate_exact_size(vec2(8.0, 12.0), Sense::hover());
            ui.painter()
                .circle_filled(dot.center(), 3.0, colors(ui.ctx()).good);
        }
        if let Some(cursor) = self.cursor_ms {
            let end = self
                .data
                .source_frames()
                .last()
                .map_or(cursor, |frame| frame.time_ms);
            ui.label(
                RichText::new(format!(
                    "−{}",
                    theme::duration(end.saturating_sub(cursor) / 1000)
                ))
                .font(semibold(13.0)),
            );
        }
        ui.add_space(6.0);
        for (seconds, name) in RANGES.iter().rev() {
            let selected = self.range_seconds == *seconds;
            let text = RichText::new(*name).font(regular(12.5));
            if ui.selectable_label(selected, text).clicked() {
                self.range_seconds = *seconds;
            }
        }
    }

    pub fn back_to_live(&mut self) {
        self.data.review = None;
        self.incidents.open = None;
        self.incidents.window = None;
        self.cursor_ms = None;
        self.frozen_end_ms = None;
    }

    pub fn toggle_freeze(&mut self) {
        if self.is_reviewing() {
            return;
        }
        if self.is_frozen() {
            self.frozen_end_ms = None;
            self.cursor_ms = None;
        } else {
            self.frozen_end_ms = self.data.frames.last().map(|frame| frame.time_ms);
        }
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        let local = self.local_data();
        ui.horizontal(|ui| {
            if let Some(error) = &local.error {
                ui.label(
                    RichText::new(error)
                        .color(colors(ui.ctx()).critical)
                        .font(regular(12.5)),
                );
            } else if let Some((text, when, ok)) = &self.status {
                if when.elapsed() < Duration::from_secs(STATUS_SECONDS) {
                    let color = if *ok {
                        colors(ui.ctx()).good
                    } else {
                        colors(ui.ctx()).warning
                    };
                    ui.label(RichText::new(text).color(color).font(regular(12.5)));
                }
            } else if let Some(error) = &local.recorder_error {
                ui.label(
                    RichText::new(tf("Recording: {}", &[error]))
                        .color(colors(ui.ctx()).warning)
                        .font(regular(12.5)),
                );
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let faint = colors(ui.ctx()).ink_faint;
                let small = |text: String| RichText::new(text).font(regular(11.5)).color(faint);
                // App CPU usage as a percentage of one core, measured like any other process.
                let own_pid = std::process::id();
                if let Some(frame) = local.frames.last().filter(|_| !self.demo) {
                    let own = frame
                        .usage
                        .iter()
                        .find(|(key, _)| key.pid == own_pid)
                        .map_or(0.0, |(_, usage)| usage.cpu_percent);
                    let core = own * frame.system.logical_cpus as f32;
                    ui.label(small(tf(
                        "Self {} % of a core",
                        &[&crate::i18n::decimal(core, 1)],
                    )));
                }
                ui.label(small(format!("Ctrl+K {}", t("Search"))));
                let keep = theme::duration(self.data.frames.len() as u64);
                ui.label(small(tf("{} history", &[&keep])));
                if !self.demo
                    && let Some((text, tip, warn)) = capture_note(&local.role)
                {
                    let color = if warn {
                        colors(ui.ctx()).warning
                    } else {
                        faint
                    };
                    ui.label(RichText::new(t(text)).font(regular(11.5)).color(color))
                        .on_hover_text(t(tip));
                }
            });
        });
    }

    pub fn kill_dialog(&mut self, context: &egui::Context) {
        let Some(request) = &self.kill_request else {
            return;
        };
        let mut decision = None;
        egui::Modal::new(egui::Id::unique("end-process")).show(context, |ui| {
            ui.set_width(440.0);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(icon::WARNING)
                        .font(icons(16.0))
                        .color(colors(ui.ctx()).warning),
                );
                ui.label(RichText::new(tf("End {}?", &[&request.label])).font(semibold(16.0)));
            });
            ui.add_space(6.0);
            ui.label(if request.targets.len() == 1 {
                t("1 process ends immediately. Unsaved data is lost.").to_string()
            } else {
                tf(
                    "{} processes end immediately. Unsaved data is lost.",
                    &[&request.targets.len().to_string()],
                )
            });
            if !request.ports.is_empty() {
                let ports = request
                    .ports
                    .iter()
                    .map(u16::to_string)
                    .collect::<Vec<_>>()
                    .join(", ");
                ui.label(tf("Frees ports: {}", &[&ports]));
            }
            if request.protected > 0 {
                ui.label(
                    RichText::new(if request.protected == 1 {
                        t("1 protected system process stays running.").to_string()
                    } else {
                        tf(
                            "{} protected system processes stay running.",
                            &[&request.protected.to_string()],
                        )
                    })
                    .color(colors(ui.ctx()).ink_soft),
                );
            }
            ui.add_space(4.0);
            egui::ScrollArea::vertical()
                .max_height(170.0)
                .show(ui, |ui| {
                    let catalog = self.data.source_catalog();
                    for target in &request.targets {
                        let key = target.key();
                        let name = catalog.get(&key).map_or("", |meta| meta.name.as_str());
                        ui.label(
                            RichText::new(format!("{name}  {}", key.pid))
                                .font(regular(12.5))
                                .color(colors(ui.ctx()).ink_soft),
                        );
                    }
                });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button(t("Cancel")).clicked() {
                    decision = Some(false);
                }
                let end = RichText::new(if request.targets.len() == 1 {
                    t("End process").to_string()
                } else {
                    tf("End {} processes", &[&request.targets.len().to_string()])
                })
                .color(colors(ui.ctx()).critical);
                if ui.button(end).clicked() {
                    decision = Some(true);
                }
            });
        });
        if context.input(|input| input.key_pressed(Key::Escape)) {
            decision = Some(false);
        }
        match decision {
            Some(true) => {
                if let Some(request) = self
                    .kill_request
                    .take()
                    .filter(|request| request.source == self.source().id)
                {
                    // Handle children first to prevent respawns.
                    let mut targets = request.targets;
                    targets.reverse();
                    self.act("Ended", &targets, Action::Terminate);
                    self.selection = None;
                }
            }
            Some(false) => self.kill_request = None,
            None => {}
        }
    }

    /// `--select <name>` opens details as soon as data arrives. Use `--dialog palette` and
    /// `--dialog end` for automated dialog checks.
    fn apply_start_dialog(&mut self) {
        let args: Vec<String> = std::env::args().collect();
        let dialog = args
            .iter()
            .position(|arg| arg == "--dialog")
            .and_then(|position| args.get(position + 1));
        match dialog.map(String::as_str) {
            Some("palette") if !self.palette_shown => {
                self.palette_shown = true;
                self.palette = Some(crate::palette::PaletteState::default());
            }
            Some("end") if self.kill_request.is_none() && self.selection.is_some() => {
                if let Some(node) = self.selection.clone() {
                    self.kill_request = Some(KillRequest {
                        source: self.source().id,
                        label: node.label.clone(),
                        targets: self.targets_of(&node).0,
                        protected: 1,
                        ports: vec![3000, 5173],
                    });
                }
            }
            _ => {}
        }
    }

    fn apply_start_selection(&mut self) {
        let Some(wanted) = self.select_on_start.clone() else {
            return;
        };
        // On the Autostarts page, `--select` selects an entry.
        if self.page == Page::Autostarts {
            let entry = self.autostarts.entries.as_ref().and_then(|entries| {
                entries
                    .iter()
                    .find(|entry| entry.name.eq_ignore_ascii_case(&wanted))
            });
            if let Some(entry) = entry {
                self.autostarts.selected = Some(entry.id.clone());
                self.select_on_start = None;
            }
            return;
        }
        let found = self
            .data
            .tree
            .iter()
            .find(|node| node.label.eq_ignore_ascii_case(&wanted))
            .map(|node| self.data.pick(node));
        if let Some(node) = found {
            self.selection = Some(node);
            self.select_on_start = None;
        }
    }

    fn handle_screenshot(&mut self, context: &egui::Context) {
        if let Some(job) = &mut self.screenshot {
            take_screenshot(job, context);
        }
    }

    pub fn keyboard(&mut self, context: &egui::Context) {
        if crate::chart_view::is_open(context) {
            return;
        }
        // Give this shortcut priority even when the filter has focus.
        if self.kill_request.is_none()
            && context.input_mut(|input| input.consume_key(egui::Modifiers::COMMAND, Key::K))
        {
            self.palette = match self.palette {
                Some(_) => None,
                None => Some(crate::palette::PaletteState::default()),
            };
            return;
        }
        if self.palette.is_some() {
            return;
        }
        if context.egui_wants_keyboard_input() || self.kill_request.is_some() {
            if context.input(|input| input.key_pressed(Key::Escape)) && self.kill_request.is_none()
            {
                context.memory_mut(|memory| memory.stop_text_input());
            }
            return;
        }
        let input = context.input(|input| {
            (
                input.key_pressed(Key::Space),
                input.key_pressed(Key::Escape),
                input.key_pressed(Key::Slash),
                [
                    (Key::Num1, Page::Overview),
                    (Key::Num2, Page::Processes),
                    (Key::Num3, Page::Cpu),
                    (Key::Num4, Page::Memory),
                    (Key::Num5, Page::Disks),
                    (Key::Num6, Page::Gpu),
                    (Key::Num7, Page::Network),
                    (Key::Num8, Page::Storage),
                    (Key::Num9, Page::History),
                ]
                .into_iter()
                .find(|(key, _)| input.key_pressed(*key))
                .map(|(_, page)| page),
            )
        });
        let (space, escape, slash, page) = input;
        // Space activates the focused control when navigating by keyboard.
        if space && context.memory(|memory| memory.focused().is_none()) {
            self.toggle_freeze();
        }
        if escape {
            if self.selection.is_some() {
                self.selection = None;
            } else {
                self.back_to_live();
            }
        }
        if slash {
            self.page = Page::Processes;
            self.focus_filter = true;
        }
        if context.input(|input| input.key_pressed(Key::Delete))
            && let Some(node) = self.selection.clone()
        {
            self.request_end(&node);
        }
        if let Some(page) = page {
            self.page = page;
        }
    }

    /// Lays out the whole window.
    pub(crate) fn draw(&mut self, ui: &mut egui::Ui) {
        egui::Panel::top("system_summary")
            .exact_size(crate::topbar::HEIGHT)
            .frame(
                egui::Frame::new()
                    .fill(colors(ui.ctx()).sunken)
                    .inner_margin(egui::Margin::symmetric(12, 0)),
            )
            .show(ui, |ui| crate::topbar::show(self, ui));
        egui::Panel::left("rail")
            .exact_size(RAIL_WIDTH)
            .frame(egui::Frame::new().fill(colors(ui.ctx()).raised))
            .show(ui, |ui| self.rail(ui));
        egui::Panel::bottom("status")
            .frame(
                egui::Frame::new()
                    .fill(colors(ui.ctx()).surface)
                    .inner_margin(egui::Margin::symmetric(12, 2))
                    .stroke(egui::Stroke::new(1.0, colors(ui.ctx()).line)),
            )
            .show(ui, |ui| {
                if self.page == Page::Computers {
                    ui.label(t("Latest received values per computer"));
                } else {
                    self.status_bar(ui);
                }
            });

        // Use the same selection details across pages except for startup entries, which have their
        // own.
        if self.selection.is_some()
            && !matches!(
                self.page,
                Page::Settings | Page::Computers | Page::Autostarts
            )
        {
            egui::Panel::right("details")
                .exact_size(DETAILS_WIDTH)
                .frame(
                    egui::Frame::new()
                        .fill(colors(ui.ctx()).raised)
                        .inner_margin(14.0),
                )
                .show(ui, |ui| details::show(self, ui));
        }

        let device_rail = self.page.is_device() && ui.available_width() >= 950.0;
        if device_rail {
            egui::Panel::left("devices")
                .exact_size(214.0)
                .frame(
                    egui::Frame::new()
                        .fill(colors(ui.ctx()).sunken)
                        .inner_margin(10.0),
                )
                .show(ui, |ui| crate::devices::selector(self, ui));
        }

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(colors(ui.ctx()).surface)
                    .inner_margin(14.0),
            )
            .show(ui, |ui| {
                if self.page.is_device() && !device_rail {
                    crate::devices::compact_selector(self, ui);
                }
                match self.page {
                    Page::Computers => crate::computers::show(self, ui),
                    Page::Overview => overview::show(self, ui),
                    Page::Agents => crate::agents::show(self, ui),
                    Page::Processes => processes::show(self, ui),
                    Page::Analysis => crate::analysis::show(self, ui),
                    Page::Cpu => resources::cpu(self, ui),
                    Page::Memory => resources::memory(self, ui),
                    Page::Disks => resources::disks(self, ui),
                    Page::Gpu => resources::gpu(self, ui),
                    Page::Network => resources::network(self, ui),
                    Page::Storage => storage::show(self, ui),
                    Page::History => history::show(self, ui),
                    Page::Autostarts => crate::autostarts::show(self, ui),
                    Page::Sensors => crate::devices::sensors(self, ui),
                    Page::Settings => crate::settings::show(self, ui),
                }
            });

        let context = ui.ctx().clone();
        self.kill_dialog(&context);
        crate::palette::show(self, &context);
        crate::chart_view::show(&context, self);
    }
}

/// Label, explanation and warning for data from another collector.
fn capture_note(role: &Role) -> Option<(&'static str, &'static str, bool)> {
    match role {
        Role::Capturing | Role::Starting => None,
        Role::Following {
            other_session: false,
            ..
        } => Some((
            "From background recording",
            "Another process of this program captures. This window shows its values instead of measuring twice.",
            false,
        )),
        Role::Following {
            other_session: true,
            ..
        } => Some((
            "Capture in another session",
            "The values come from a capture running in another Windows session of this user. Response times refer to that session.",
            true,
        )),
        Role::Waiting(Wait::OtherUser) => Some((
            "Capture belongs to another user",
            "Another user's copy of this program captures on this computer. Its values are not readable here.",
            true,
        )),
        Role::Waiting(Wait::OtherVersion) => Some((
            "Background recording is another version",
            "It was asked to hand over. If it keeps running, restart it or this computer.",
            true,
        )),
        Role::Waiting(Wait::Stalled) => Some((
            "Capture not responding",
            "The process that captures is still running but sends no new values. The values shown are out of date.",
            true,
        )),
        Role::Waiting(Wait::Connecting | Wait::Standby) => Some((
            "Connecting to capture…",
            "Another process captures; its values arrive in a moment.",
            false,
        )),
    }
}

impl eframe::App for App {
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.load_analysis.close();
        if let Some(saved) = self.window {
            crate::window::save(saved);
        }
    }

    fn logic(&mut self, context: &egui::Context, _frame: &mut eframe::Frame) {
        if !self.demo {
            // Keep local capture running while displaying another machine.
            let shared = std::sync::Arc::clone(&self.engine.shared);
            self.local_data_mut().sync(&shared);
        }
        #[cfg(windows)]
        crate::sensors::poll(self, context);
        #[cfg(windows)]
        self.poll_background_job(context);
        self.poll_extensions(context);
        self.incidents.poll();
        self.data.prepare_cursor(self.cursor_ms);
        self.data.prepare_sparks(self.cursor_ms);
        self.keyboard(context);
        self.handle_screenshot(context);
        // Another build requested shutdown (see `handover`).
        #[cfg(target_os = "linux")]
        if crate::platform::instance::close_requested() {
            context.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        self.remember_window(context);
        if let Some((text, ok)) = self.autostarts.poll() {
            self.set_status(text, ok);
        }
        if self.autostarts.is_loading() {
            context.request_repaint_after(Duration::from_millis(200));
        }
        if self.page == Page::Storage || self.storage.is_scanning() {
            // Progress and sizes can change between data frames.
            context.request_repaint_after(Duration::from_millis(750));
        }
        self.apply_start_selection();
        self.apply_start_dialog();
        if self.review_on_start {
            history::refresh_incidents(self, context);
            if let Some(incident) = self.incidents.list.last().cloned() {
                self.review_on_start = false;
                history::open_incident(self, &incident);
            }
        }
        if self.scan_on_start {
            self.scan_on_start = false;
            self.storage.scan_first_drive();
        }
        if self.analyze_on_start {
            self.analyze_on_start = false;
            crate::analysis::start(self, context);
        }
        // Collect results even when Analysis is hidden and announce them in the status bar.
        if crate::analysis::update(self) && self.page != Page::Analysis {
            let done = matches!(self.load_analysis, crate::analysis::State::Done(_));
            let text = if done {
                t("Analysis finished: the result is under Analysis")
            } else {
                t("Analysis failed: see Analysis")
            };
            self.set_status(text.to_string(), done);
        }
        if self.load_analysis.is_running() {
            context.request_repaint_after(Duration::from_millis(200));
        }

        if let Some((_, when, _)) = &self.status
            && when.elapsed() > Duration::from_secs(STATUS_SECONDS)
        {
            self.status = None;
        }
        if self.status.is_some() {
            context.request_repaint_after(Duration::from_secs(1));
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.draw(ui);
    }
}
