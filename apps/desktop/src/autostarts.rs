//! Manage programs that run at sign-in or boot with Task Manager-style toggles. Task Scheduler
//! calls can take hundreds of milliseconds, so a worker thread reads and updates entries and loads
//! icons.

use std::collections::HashMap;
use std::sync::mpsc;

use eframe::egui::{self, Align2, Color32, Rect, RichText, Sense, Stroke, pos2, vec2};
use mon_model::autostart::{Autostart, AutostartKind};
use mon_model::{ProcKey, ProcMeta};

use crate::app::App;
use crate::i18n::{t, tf};
use crate::kit::{self, Stat};
use crate::platform::app_icon;
use crate::theme::{colors, icon, icons, regular, semibold, with_alpha};

const ROW_HEIGHT: f32 = 32.0;
const SECTION_HEIGHT: f32 = 28.0;
const DETAILS_WIDTH: f32 = 330.0;
/// Minimum width for placing details beside the table. Narrower windows show them below.
const SIDE_BY_SIDE: f32 = 900.0;
/// Above this limit, discard cached executable paths for exited processes.
const MAX_PROCESS_IMAGES: usize = 4096;

/// Updated entries, icons and the outcome of any requested change.
struct Done {
    entries: Vec<Autostart>,
    icons: Vec<(String, app_icon::Image)>,
    /// Full executable paths for comparison with running processes.
    resolved: HashMap<String, String>,
    switched: Option<(String, bool, Result<(), String>)>,
}

/// Applies any requested change, then reads entries, icons and executable paths.
fn read(switch: Option<(String, String, bool)>, known: &[String]) -> Done {
    let switched =
        switch.map(|(id, name, on)| (name, on, crate::platform::autostart::set_enabled(&id, on)));
    let mut entries = crate::platform::autostart::list();
    sort(&mut entries);
    let mut icons = Vec::new();
    for program in entries.iter().filter_map(|entry| entry.program.as_deref()) {
        let key = program.to_lowercase();
        if known.contains(&key) || icons.iter().any(|(known, _)| *known == key) {
            continue;
        }
        if let Some(image) = app_icon::load(program) {
            icons.push((key, image));
        }
    }
    let resolved = entries
        .iter()
        .filter_map(|entry| Some((entry.id.clone(), resolve(entry.program.as_deref()?)?)))
        .collect();
    Done {
        entries,
        icons,
        resolved,
        switched,
    }
}

/// Panic message for the page to display.
fn panic_text(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|text| (*text).to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_default()
}

/// Filter for visible table entries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Show {
    #[default]
    All,
    Enabled,
    Disabled,
}

#[derive(Default)]
pub struct AutostartState {
    /// `None` until the first read completes.
    pub entries: Option<Vec<Autostart>>,
    /// Selected entry ID.
    pub selected: Option<String>,
    pub filter: String,
    pub show: Show,
    /// ID of the entry being toggled.
    pending: Option<String>,
    job: Option<mpsc::Receiver<Result<Done, String>>>,
    images: HashMap<String, app_icon::Image>,
    textures: HashMap<String, egui::TextureHandle>,
    /// Full executable path per entry.
    resolved: HashMap<String, String>,
    /// Executable paths read once per running process.
    process_images: HashMap<ProcKey, Option<String>>,
    /// Last failure. Wait for a manual refresh before trying again.
    failed: Option<String>,
    demo: bool,
}

impl AutostartState {
    #[cfg(test)]
    pub fn demo() -> Self {
        let mut state = Self::default();
        state.use_demo();
        state
    }

    pub fn use_demo(&mut self) {
        self.demo = true;
        let entries = crate::demo::autostarts();
        self.resolved = entries
            .iter()
            .filter_map(|entry| Some((entry.id.clone(), normalized(entry.program.as_deref()?))))
            .collect();
        self.entries = Some(entries);
    }

    pub fn is_loading(&self) -> bool {
        self.job.is_some()
    }

    /// Reload the list unless a worker is already running.
    pub fn refresh(&mut self) {
        self.run(None);
    }

    /// Toggle an entry and reload the list. Demo changes and their status messages are immediate.
    pub fn switch(&mut self, entry: &Autostart, on: bool) -> Option<String> {
        if entry.locked.is_some() || self.job.is_some() {
            return None;
        }
        if self.demo {
            if let Some(found) = self
                .entries
                .iter_mut()
                .flatten()
                .find(|found| found.id == entry.id)
            {
                found.enabled = on;
            }
            return Some(switched_text(&entry.name, on));
        }
        self.pending = Some(entry.id.clone());
        self.run(Some((entry.id.clone(), entry.name.clone(), on)));
        None
    }

    fn run(&mut self, switch: Option<(String, String, bool)>) {
        if self.demo || self.job.is_some() {
            return;
        }
        self.failed = None;
        let known: Vec<String> = self.images.keys().cloned().collect();
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            // Surface read failures so the page can leave the loading state.
            let done =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| read(switch, &known)))
                    .map_err(|payload| panic_text(payload.as_ref()));
            let _ = sender.send(done);
        });
        self.job = Some(receiver);
    }

    /// Apply a completed result and return any message about the change.
    pub fn poll(&mut self) -> Option<(String, bool)> {
        let done = match self.job.as_ref()?.try_recv() {
            Ok(Ok(done)) => done,
            Err(mpsc::TryRecvError::Empty) => return None,
            Ok(Err(reason)) => return Some(self.fail(&reason)),
            Err(mpsc::TryRecvError::Disconnected) => return Some(self.fail("")),
        };
        self.job = None;
        self.pending = None;
        self.entries = Some(done.entries);
        self.images.extend(done.icons);
        self.resolved = done.resolved;
        done.switched.map(|(name, on, result)| match result {
            Ok(()) => (switched_text(&name, on), true),
            Err(reason) => (tf("{}: {}", &[&name, t(&reason)]), false),
        })
    }

    /// Keep the previous list and show the reason for the failure.
    fn fail(&mut self, reason: &str) -> (String, bool) {
        self.job = None;
        self.pending = None;
        let text = if reason.is_empty() {
            t("Autostarts could not be read").to_string()
        } else {
            tf("Autostarts could not be read: {}", &[reason])
        };
        self.failed = Some(text.clone());
        (text, false)
    }

    fn texture(&mut self, context: &egui::Context, program: &str) -> Option<egui::TextureId> {
        let key = program.to_lowercase();
        if let Some(texture) = self.textures.get(&key) {
            return Some(texture.id());
        }
        let image = self.images.get(&key)?;
        let image =
            egui::ColorImage::from_rgba_unmultiplied([app_icon::SIZE, app_icon::SIZE], &image.rgba);
        // Keep executable paths out of texture names.
        let texture = context.load_texture("autostart icon", image, egui::TextureOptions::LINEAR);
        let id = texture.id();
        self.textures.insert(key, texture);
        Some(id)
    }
}

fn switched_text(name: &str, on: bool) -> String {
    if on {
        tf(
            "Switched on: {}. Takes effect at the next sign-in.",
            &[name],
        )
    } else {
        tf(
            "Switched off: {}. Takes effect at the next sign-in.",
            &[name],
        )
    }
}

/// Sort by source, then name.
fn sort(entries: &mut [Autostart]) {
    entries.sort_by(|left, right| {
        left.kind
            .cmp(&right.kind)
            .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
    });
}

/// Source label for section headings and table cells, with an explanation.
fn source_text(kind: AutostartKind) -> (&'static str, &'static str, &'static str) {
    match kind {
        AutostartKind::Registry => (
            "Registry",
            "Registry",
            "Run keys of this user and of all users, as in Task Manager.",
        ),
        AutostartKind::RunOnce => (
            "Run once",
            "Run once",
            "Start once at the next sign-in, then remove themselves.",
        ),
        AutostartKind::Folder => (
            "Startup folders",
            "Startup folder",
            "Shortcuts in the startup folders.",
        ),
        AutostartKind::Task => (
            "Scheduled tasks",
            "Scheduled task",
            "Tasks that start at sign-in or system start. Tasks of Windows itself are left out.",
        ),
        AutostartKind::Xdg => (
            "Autostart entries",
            "Autostart entry",
            "Desktop entries in the autostart folders.",
        ),
        AutostartKind::Systemd => (
            "Session services",
            "Session service",
            "systemd user services that start with the session.",
        ),
    }
}

fn scope_text(entry: &Autostart) -> &'static str {
    if entry.all_users {
        "All users"
    } else {
        "This user"
    }
}

/// For programs that run another file, identify the file before inferring running status.
const INTERPRETERS: &[&str] = &[
    "bash",
    "cmd",
    "cscript",
    "dash",
    "dotnet",
    "env",
    "flatpak",
    "java",
    "javaw",
    "mshta",
    "node",
    "lua",
    "perl",
    "php",
    "powershell",
    "pwsh",
    "python",
    "python3",
    "pythonw",
    "ruby",
    "rundll32",
    "sh",
    "snap",
    "wscript",
    "zsh",
];

/// Recognize interpreters even with version suffixes such as `python3.12`, `pythonw3` and
/// `ruby3.2`.
fn is_interpreter(program: &str) -> bool {
    let file = program
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(program)
        .to_lowercase();
    let stem = file.strip_suffix(".exe").unwrap_or(&file);
    let base =
        stem.trim_end_matches(|character: char| character.is_ascii_digit() || character == '.');
    INTERPRETERS.contains(&stem) || INTERPRETERS.contains(&base)
}

/// Normalize paths for comparison. On Windows, ignore case and strip the `\\?\` prefix.
fn normalized(path: &str) -> String {
    let path = path.strip_prefix(r"\\?\").unwrap_or(path);
    if cfg!(windows) {
        path.to_lowercase()
    } else {
        path.to_string()
    }
}

/// Resolve the executable on the worker thread. Search PATH for bare names and follow links to the
/// file. Only an unambiguous path allows a running status.
fn resolve(program: &str) -> Option<String> {
    let path = std::path::Path::new(program);
    let found = if path.is_absolute() {
        path.to_path_buf()
    } else if program.contains(['/', '\\']) {
        return None;
    } else {
        let mut names = vec![program.to_string()];
        if cfg!(windows) && path.extension().is_none() {
            names.insert(0, format!("{program}.exe"));
        }
        let dirs: Vec<std::path::PathBuf> = std::env::var_os("PATH")
            .map(|paths| std::env::split_paths(&paths).collect())
            .unwrap_or_default();
        dirs.iter()
            .flat_map(|dir| names.iter().map(move |name| dir.join(name)))
            .find(|candidate| candidate.is_file())?
    };
    let found = std::fs::canonicalize(&found).unwrap_or(found);
    Some(normalized(&found.to_string_lossy()))
}

/// Split a command into words, keeping quoted text together.
fn words(command: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quoted = false;
    for character in command.chars() {
        match character {
            '"' => quoted = !quoted,
            ' ' | '\t' if !quoted => {
                if !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
            }
            other => word.push(other),
        }
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

/// Arguments after the executable, with secrets removed as in capture. Compare case-insensitively
/// on Windows.
fn arguments(command: &str) -> Vec<String> {
    words(&mon_collect::redact::redact(command))
        .into_iter()
        .skip(1)
        .map(|word| {
            if cfg!(windows) {
                word.to_lowercase()
            } else {
                word
            }
        })
        .collect()
}

/// Check the actual executable path. A matching filename elsewhere or a path passed as an argument
/// is insufficient. For interpreters, require all arguments to match because the script, module and
/// options determine what runs.
fn is_running(
    entry: &Autostart,
    resolved: Option<&str>,
    processes: &[(ProcKey, &ProcMeta)],
    image: &mut dyn FnMut(ProcKey, &ProcMeta) -> Option<String>,
) -> bool {
    let Some(resolved) = resolved else {
        return false;
    };
    let file = resolved
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(resolved)
        .to_lowercase();
    let stem = file.strip_suffix(".exe").unwrap_or(&file).to_string();
    // Also check the name in the entry because resolution may add a version (`python3` to
    // `python3.12`).
    let named = entry.program.as_deref().unwrap_or_default();
    let wanted = if is_interpreter(resolved) || is_interpreter(named) {
        let wanted = arguments(&entry.command);
        if wanted.is_empty() {
            return false;
        }
        Some(wanted)
    } else {
        None
    };
    processes.iter().any(|(key, meta)| {
        let name = meta.name.to_lowercase();
        // Filter by name first. Linux truncates it to 15 characters.
        let candidate =
            name == file || name == stem || (name.len() == 15 && stem.starts_with(&name));
        candidate
            && image(*key, meta).is_some_and(|path| normalized(&path) == resolved)
            && wanted.as_ref().is_none_or(|wanted| {
                meta.command
                    .as_deref()
                    .is_some_and(|command| arguments(command) == *wanted)
            })
    })
}

/// Determine running status for all entries, reading each process's executable path once.
fn running_entries(app: &mut App, entries: &[Autostart]) -> HashMap<String, bool> {
    let mut cache = std::mem::take(&mut app.autostarts.process_images);
    let demo = app.autostarts.demo;
    let data = app.local_data();
    let processes: Vec<(ProcKey, &ProcMeta)> = data
        .live
        .iter()
        .filter_map(|key| Some((*key, data.catalog.get(key)?)))
        .collect();
    if cache.len() > MAX_PROCESS_IMAGES {
        let live: std::collections::HashSet<ProcKey> = data.live.iter().copied().collect();
        cache.retain(|key, _| live.contains(key));
    }
    let mut image = |key: ProcKey, meta: &ProcMeta| -> Option<String> {
        if demo {
            return crate::demo::image_path(&meta.name);
        }
        cache
            .entry(key)
            .or_insert_with(|| {
                crate::platform::procinfo::image_path(key.pid)
                    .filter(|_| crate::platform::procinfo::is_same_process(key))
            })
            .clone()
    };
    let result = entries
        .iter()
        .map(|entry| {
            let resolved = app.autostarts.resolved.get(&entry.id).map(String::as_str);
            (
                entry.id.clone(),
                is_running(entry, resolved, &processes, &mut image),
            )
        })
        .collect();
    app.autostarts.process_images = cache;
    result
}

fn matches(entry: &Autostart, show: Show, filter: &str) -> bool {
    let shown = match show {
        Show::All => true,
        Show::Enabled => entry.enabled,
        Show::Disabled => !entry.enabled,
    };
    shown
        && (filter.is_empty()
            || [
                Some(entry.name.as_str()),
                entry.publisher.as_deref(),
                Some(entry.command.as_str()),
                Some(entry.location.as_str()),
            ]
            .into_iter()
            .flatten()
            .any(|text| text.to_lowercase().contains(filter)))
}

/// Columns after the name, ordered right to left. Narrow windows omit the leftmost of these.
struct Columns {
    publisher: Option<f32>,
    source: Option<f32>,
    scope: Option<f32>,
    status: f32,
    running: f32,
    switch: f32,
    /// Right edge of the name column.
    name_end: f32,
}

impl Columns {
    fn new(rect: Rect) -> Self {
        let width = rect.width();
        let switch = rect.right() - 50.0;
        let running = switch - 86.0;
        let status = running - 96.0;
        let mut x = status;
        let mut take = |show: bool, size: f32| {
            show.then(|| {
                x -= size;
                x
            })
        };
        let scope = take(width >= 560.0, 104.0);
        let source = take(width >= 680.0, 128.0);
        let publisher = take(width >= 820.0, 170.0);
        Self {
            publisher,
            source,
            scope,
            status,
            running,
            switch,
            name_end: x - 10.0,
        }
    }
}

pub fn show(app: &mut App, ui: &mut egui::Ui) {
    if !app.shows_local() {
        app.page_header(ui, icon::AUTOSTART, "Autostarts");
        ui.add_space(8.0);
        ui.label(
            RichText::new(t("Autostarts are shown for this computer only."))
                .font(regular(13.0))
                .color(colors(ui.ctx()).ink_soft),
        );
        return;
    }
    if app.autostarts.entries.is_none() && app.autostarts.failed.is_none() {
        app.autostarts.refresh();
    }
    let entries = app.autostarts.entries.clone().unwrap_or_default();
    let running = running_entries(app, &entries);

    header(app, ui, &entries);
    if let Some(reason) = &app.autostarts.failed {
        ui.label(
            RichText::new(reason)
                .font(regular(13.0))
                .color(colors(ui.ctx()).warning),
        );
        ui.add_space(6.0);
    }
    if app.autostarts.entries.is_none() {
        if app.autostarts.failed.is_none() {
            ui.label(
                RichText::new(t("Reading autostarts…"))
                    .font(regular(13.0))
                    .color(colors(ui.ctx()).ink_soft),
            );
        }
        return;
    }
    let enabled = entries.iter().filter(|entry| entry.enabled).count();
    let starting = entries
        .iter()
        .filter(|entry| entry.enabled && entry.inactive.is_none())
        .count();
    kit::stat_row(
        ui,
        &[
            Stat::new("Start automatically", starting.to_string()),
            Stat::new("Switched off", (entries.len() - enabled).to_string()),
            Stat::new(
                "Running now",
                running
                    .values()
                    .filter(|running| **running)
                    .count()
                    .to_string(),
            ),
            Stat::new(
                "Locked",
                entries
                    .iter()
                    .filter(|entry| entry.locked.is_some())
                    .count()
                    .to_string(),
            ),
        ],
    );
    ui.add_space(10.0);
    toolbar(app, ui, &entries);
    ui.add_space(6.0);

    let filter = app.autostarts.filter.to_lowercase();
    let shown: Vec<&Autostart> = entries
        .iter()
        .filter(|entry| matches(entry, app.autostarts.show, &filter))
        .collect();
    let selected = app
        .autostarts
        .selected
        .as_ref()
        .and_then(|id| entries.iter().find(|entry| &entry.id == id))
        .cloned();
    let mut switch = None;
    if ui.available_width() >= SIDE_BY_SIDE {
        ui.horizontal_top(|ui| {
            let table_width = ui.available_width() - DETAILS_WIDTH - 12.0;
            // Stack content vertically inside each column.
            let column = egui::Layout::top_down(egui::Align::LEFT);
            ui.allocate_ui_with_layout(vec2(table_width, ui.available_height()), column, |ui| {
                table(app, ui, &shown, &running, &mut switch);
            });
            ui.add_space(12.0);
            ui.allocate_ui_with_layout(vec2(DETAILS_WIDTH, ui.available_height()), column, |ui| {
                details(app, ui, selected.as_ref(), &running, &mut switch);
            });
        });
    } else {
        // Let the table grow to just over half the height, leaving room for details below.
        let mut kinds: Vec<AutostartKind> = shown.iter().map(|entry| entry.kind).collect();
        kinds.dedup();
        let spacing = ui.spacing().item_spacing.y;
        let wanted = 22.0
            + shown.len() as f32 * (ROW_HEIGHT + spacing)
            + kinds.len() as f32 * (SECTION_HEIGHT + spacing)
            + 12.0;
        let height = wanted.min(ui.available_height() * 0.55).max(120.0);
        ui.allocate_ui(vec2(ui.available_width(), height), |ui| {
            table(app, ui, &shown, &running, &mut switch);
        });
        ui.add_space(10.0);
        details(app, ui, selected.as_ref(), &running, &mut switch);
    }
    if let Some((entry, on)) = switch
        && let Some(text) = app.autostarts.switch(&entry, on)
    {
        app.set_status(text, true);
    }
}

fn header(app: &mut App, ui: &mut egui::Ui, entries: &[Autostart]) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(icon::AUTOSTART)
                .font(icons(16.0))
                .color(colors(ui.ctx()).ink_soft),
        );
        ui.label(RichText::new(t("Autostarts")).font(semibold(18.0)));
        if !entries.is_empty() {
            ui.label(
                RichText::new(tf("{} entries", &[&entries.len().to_string()]))
                    .font(regular(12.5))
                    .color(colors(ui.ctx()).ink_soft),
            );
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if app.autostarts.is_loading() {
                ui.spinner();
            } else if !app.autostarts.demo
                && kit::icon_button(ui, icon::REFRESH, "Refresh", "").clicked()
            {
                app.autostarts.refresh();
            }
            ui.label(
                RichText::new(t("Changes take effect at the next sign-in"))
                    .font(regular(12.0))
                    .color(colors(ui.ctx()).ink_faint),
            );
        });
    });
    ui.add_space(8.0);
}

fn toolbar(app: &mut App, ui: &mut egui::Ui, entries: &[Autostart]) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(icon::SEARCH)
                .font(icons(13.0))
                .color(colors(ui.ctx()).ink_soft),
        );
        ui.add(
            egui::TextEdit::singleline(&mut app.autostarts.filter)
                .hint_text(t("Name, publisher or command"))
                .desired_width(260.0),
        );
        if !app.autostarts.filter.is_empty()
            && kit::glyph_button(ui, icon::CLOSE, "Clear").clicked()
        {
            app.autostarts.filter.clear();
        }
        ui.add_space(10.0);
        let enabled = entries.iter().filter(|entry| entry.enabled).count();
        for (option, name, count) in [
            (Show::All, "All", entries.len()),
            (Show::Enabled, "On", enabled),
            (Show::Disabled, "Off", entries.len() - enabled),
        ] {
            let text = RichText::new(format!("{} {count}", t(name))).font(regular(12.5));
            if ui
                .selectable_label(app.autostarts.show == option, text)
                .clicked()
            {
                app.autostarts.show = option;
            }
        }
    });
}

fn table(
    app: &mut App,
    ui: &mut egui::Ui,
    shown: &[&Autostart],
    running: &HashMap<String, bool>,
    switch: &mut Option<(Autostart, bool)>,
) {
    let width = ui.available_width();
    let (head, _) = ui.allocate_exact_size(vec2(width, 22.0), Sense::hover());
    let columns = Columns::new(head);
    let painter = ui.painter_at(head);
    let title = |x: f32, text: &str| {
        painter.text(
            pos2(x, head.center().y),
            Align2::LEFT_CENTER,
            t(text),
            regular(12.0),
            colors(ui.ctx()).ink_faint,
        );
    };
    title(head.left() + 40.0, "Name");
    for (x, text) in [
        (columns.publisher, "Publisher"),
        (columns.source, "Source"),
        (columns.scope, "Applies to"),
        (Some(columns.status), "Status"),
        (Some(columns.running), "Running"),
    ] {
        if let Some(x) = x {
            title(x, text);
        }
    }

    egui::ScrollArea::vertical()
        .id_salt("autostarts")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            if shown.is_empty() {
                ui.add_space(12.0);
                ui.label(
                    RichText::new(t(
                        if app.autostarts.entries.as_ref().is_some_and(Vec::is_empty) {
                            "No autostarts found."
                        } else {
                            "No entry matches the filter."
                        },
                    ))
                    .font(regular(13.0))
                    .color(colors(ui.ctx()).ink_soft),
                );
            }
            let mut last = None;
            for entry in shown {
                if last != Some(entry.kind) {
                    last = Some(entry.kind);
                    let count = shown
                        .iter()
                        .filter(|other| other.kind == entry.kind)
                        .count();
                    section(ui, width, entry.kind, count);
                }
                let is_running = running.get(&entry.id).copied().unwrap_or(false);
                if let Some(on) = row(app, ui, width, entry, is_running) {
                    *switch = Some(((*entry).clone(), on));
                }
            }
        });
}

fn section(ui: &mut egui::Ui, width: f32, kind: AutostartKind, count: usize) {
    let (rect, response) =
        ui.allocate_exact_size(vec2(width - 10.0, SECTION_HEIGHT), Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 3.0, with_alpha(colors(ui.ctx()).ink, 8));
    let (title, _, detail) = source_text(kind);
    let drawn = painter.text(
        pos2(rect.left() + 10.0, rect.center().y),
        Align2::LEFT_CENTER,
        t(title),
        semibold(13.0),
        colors(ui.ctx()).ink,
    );
    painter.text(
        pos2(drawn.right() + 8.0, rect.center().y),
        Align2::LEFT_CENTER,
        count.to_string(),
        regular(12.0),
        colors(ui.ctx()).ink_soft,
    );
    response.on_hover_text(t(detail));
}

/// Small text badge for a status or similar label.
fn pill(painter: &egui::Painter, left: f32, y: f32, text: &str, color: Color32) -> Rect {
    let galley = painter.layout_no_wrap(text.to_string(), regular(11.5), color);
    let rect = Rect::from_min_size(pos2(left, y - 10.0), vec2(galley.size().x + 16.0, 20.0));
    painter.rect_filled(rect, 10.0, with_alpha(color, 34));
    painter.galley(
        pos2(rect.left() + 8.0, y - galley.size().y / 2.0),
        galley,
        color,
    );
    rect
}

/// Windows-style toggle with a padlock when locked and a spinner while saving.
fn toggle(
    ui: &mut egui::Ui,
    center: egui::Pos2,
    entry: &Autostart,
    pending: bool,
    busy: bool,
) -> Option<bool> {
    let rect = Rect::from_center_size(center, vec2(36.0, 18.0));
    if pending {
        ui.put(
            Rect::from_center_size(center, vec2(16.0, 16.0)),
            egui::Spinner::new().size(14.0),
        );
        return None;
    }
    let locked = entry.locked.is_some();
    let response = ui.interact(
        rect.expand(4.0),
        ui.scope_id().with(("autostart-switch", &entry.id)),
        if locked || busy {
            Sense::hover()
        } else {
            Sense::click()
        },
    );
    let palette = colors(ui.ctx());
    let on = entry.enabled;
    let (fill, knob) = match (on, locked) {
        (true, false) => (palette.accent, palette.surface),
        (true, true) => (with_alpha(palette.accent, 90), palette.surface),
        (false, _) => (Color32::TRANSPARENT, palette.ink_soft),
    };
    let painter = ui.painter();
    painter.rect_filled(rect, 9.0, fill);
    if !on {
        painter.rect_stroke(
            rect,
            9.0,
            Stroke::new(
                1.2,
                with_alpha(palette.ink_soft, if locked { 90 } else { 200 }),
            ),
            egui::StrokeKind::Inside,
        );
    }
    let knob_x = if on {
        rect.right() - 9.0
    } else {
        rect.left() + 9.0
    };
    painter.circle_filled(
        pos2(knob_x, rect.center().y),
        if response.hovered() && !locked {
            6.0
        } else {
            5.0
        },
        if locked { with_alpha(knob, 140) } else { knob },
    );
    if locked {
        painter.text(
            pos2(rect.left() - 8.0, rect.center().y),
            Align2::RIGHT_CENTER,
            icon::LOCK,
            icons(11.0),
            palette.ink_faint,
        );
    }
    let label = if on {
        tf("Switch off {}", &[&entry.name])
    } else {
        tf("Switch on {}", &[&entry.name])
    };
    kit::describe(ui, &response, &label);
    let response = match &entry.locked {
        Some(reason) => response.on_hover_text(t(reason)),
        None => response.on_hover_text(label),
    };
    response.clicked().then_some(!on)
}

fn row(
    app: &mut App,
    ui: &mut egui::Ui,
    width: f32,
    entry: &Autostart,
    running: bool,
) -> Option<bool> {
    let (rect, response) = ui.allocate_exact_size(vec2(width - 10.0, ROW_HEIGHT), Sense::click());
    let columns = Columns::new(rect);
    let palette = colors(ui.ctx());
    let painter = ui.painter_at(rect);
    let selected = app.autostarts.selected.as_deref() == Some(entry.id.as_str());
    if selected {
        painter.rect_filled(rect, 3.0, with_alpha(palette.accent, 46));
    } else if response.hovered() {
        painter.rect_filled(rect, 3.0, with_alpha(palette.ink, 10));
    }
    painter.line_segment(
        [
            pos2(rect.left(), rect.top()),
            pos2(rect.right(), rect.top()),
        ],
        Stroke::new(1.0, with_alpha(palette.line, 90)),
    );
    kit::describe(ui, &response, &entry.name);
    // Show truncated names and commands in full here and in the details.
    let mut hint = entry.name.clone();
    if !entry.command.is_empty() {
        hint.push('\n');
        hint.push_str(&entry.command);
    }
    if let Some(reason) = entry.inactive.as_ref().filter(|_| entry.enabled) {
        hint.push('\n');
        hint.push_str(t(reason));
    }
    let response = response.on_hover_text(hint);
    if response.clicked() {
        app.autostarts.selected = (!selected).then(|| entry.id.clone());
    }

    let y = rect.center().y;
    let icon_rect = Rect::from_center_size(pos2(rect.left() + 20.0, y), vec2(18.0, 18.0));
    match entry
        .program
        .as_deref()
        .and_then(|program| app.autostarts.texture(ui.ctx(), program))
    {
        Some(texture) => {
            painter.image(
                texture,
                icon_rect,
                Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        }
        None => {
            painter.text(
                icon_rect.center(),
                Align2::CENTER_CENTER,
                icon::FILE,
                icons(14.0),
                palette.ink_faint,
            );
        }
    }
    let ink = if entry.enabled {
        palette.ink
    } else {
        palette.ink_soft
    };
    let clip = |end: f32| {
        painter.with_clip_rect(Rect::from_min_max(rect.min, pos2(end - 8.0, rect.max.y)))
    };
    clip(columns.name_end).text(
        pos2(rect.left() + 40.0, y),
        Align2::LEFT_CENTER,
        &entry.name,
        semibold(13.0),
        ink,
    );
    let mut cells = Vec::new();
    if let Some(x) = columns.publisher {
        cells.push((
            x,
            entry.publisher.clone().unwrap_or_else(|| "–".to_string()),
        ));
    }
    if let Some(x) = columns.source {
        cells.push((x, t(source_text(entry.kind).1).to_string()));
    }
    if let Some(x) = columns.scope {
        cells.push((x, t(scope_text(entry)).to_string()));
    }
    let ends: Vec<f32> = cells
        .iter()
        .skip(1)
        .map(|(x, _)| *x)
        .chain(Some(columns.status))
        .collect();
    for ((x, text), end) in cells.into_iter().zip(ends) {
        clip(end).text(
            pos2(x, y),
            Align2::LEFT_CENTER,
            text,
            regular(12.0),
            palette.ink_soft,
        );
    }
    match (entry.enabled, &entry.inactive) {
        (true, None) => {
            pill(&painter, columns.status, y, t("On"), palette.good);
        }
        (true, Some(_)) => {
            pill(
                &painter,
                columns.status,
                y,
                t("Won't start"),
                palette.warning,
            );
        }
        (false, _) => {
            pill(&painter, columns.status, y, t("Off"), palette.ink_soft);
        }
    }
    if running {
        painter.circle_filled(pos2(columns.running + 4.0, y), 3.5, palette.good);
        painter.text(
            pos2(columns.running + 13.0, y),
            Align2::LEFT_CENTER,
            t("Running"),
            regular(12.0),
            palette.ink_soft,
        );
    }
    let pending = app.autostarts.pending.as_deref() == Some(entry.id.as_str());
    let busy = app.autostarts.is_loading();
    toggle(ui, pos2(columns.switch + 22.0, y), entry, pending, busy)
}

fn caption(ui: &mut egui::Ui, title: &str, action: impl FnOnce(&mut egui::Ui)) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(t(title))
                .font(regular(11.5))
                .color(colors(ui.ctx()).ink_faint),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), action);
    });
}

fn soft_text(ui: &mut egui::Ui, text: &str) {
    ui.add(
        egui::Label::new(
            RichText::new(text)
                .font(regular(11.5))
                .color(colors(ui.ctx()).ink_soft),
        )
        .wrap(),
    );
}

/// Selected entry's status, lock reason, command, executable and source location.
fn details(
    app: &mut App,
    ui: &mut egui::Ui,
    entry: Option<&Autostart>,
    running: &HashMap<String, bool>,
    switch: &mut Option<(Autostart, bool)>,
) {
    egui::Frame::new()
        .fill(colors(ui.ctx()).raised)
        .corner_radius(10)
        .inner_margin(14.0)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            let Some(entry) = entry else {
                ui.label(
                    RichText::new(t(
                        "Select an entry to see its command and where it is defined.",
                    ))
                    .font(regular(12.5))
                    .color(colors(ui.ctx()).ink_soft),
                );
                return;
            };
            egui::ScrollArea::vertical()
                .id_salt("autostart-details")
                .auto_shrink([false, true])
                .show(ui, |ui| detail_body(app, ui, entry, running, switch));
        });
}

fn detail_body(
    app: &mut App,
    ui: &mut egui::Ui,
    entry: &Autostart,
    running: &HashMap<String, bool>,
    switch: &mut Option<(Autostart, bool)>,
) {
    let palette = colors(ui.ctx());
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(32.0, 32.0), Sense::hover());
        match entry
            .program
            .as_deref()
            .and_then(|program| app.autostarts.texture(ui.ctx(), program))
        {
            Some(texture) => {
                ui.painter().image(
                    texture,
                    rect,
                    Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                    Color32::WHITE,
                );
            }
            None => {
                ui.painter().text(
                    rect.center(),
                    Align2::CENTER_CENTER,
                    icon::FILE,
                    icons(24.0),
                    palette.ink_faint,
                );
            }
        }
        ui.vertical(|ui| {
            ui.add(egui::Label::new(RichText::new(&entry.name).font(semibold(16.0))).wrap());
            if let Some(publisher) = &entry.publisher {
                ui.label(
                    RichText::new(publisher)
                        .font(regular(12.0))
                        .color(palette.ink_soft),
                );
            }
        });
    });
    ui.add_space(8.0);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::hover());
    let painter = ui.painter_at(rect);
    let y = rect.center().y;
    let status = if entry.enabled && entry.inactive.is_some() {
        pill(&painter, rect.left(), y, t("Won't start"), palette.warning)
    } else if entry.enabled {
        pill(
            &painter,
            rect.left(),
            y,
            t("Starts automatically"),
            palette.good,
        )
    } else {
        pill(
            &painter,
            rect.left(),
            y,
            t("Switched off"),
            palette.ink_soft,
        )
    };
    if running.get(&entry.id).copied().unwrap_or(false) {
        pill(
            &painter,
            status.right() + 6.0,
            y,
            t("Running now"),
            palette.accent,
        );
    }
    ui.add_space(8.0);

    if let Some(reason) = entry.inactive.as_ref().filter(|_| entry.enabled) {
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(icon::WARNING)
                    .font(icons(12.0))
                    .color(palette.warning),
            );
            ui.label(
                RichText::new(t(reason))
                    .font(regular(12.0))
                    .color(palette.warning),
            );
        });
        ui.add_space(4.0);
    }
    if let Some(reason) = &entry.locked {
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(icon::LOCK)
                    .font(icons(12.0))
                    .color(palette.warning),
            );
            ui.label(
                RichText::new(t(reason))
                    .font(regular(12.0))
                    .color(palette.warning),
            );
        });
        ui.add_space(6.0);
    } else {
        let pending = app.autostarts.pending.as_deref() == Some(entry.id.as_str());
        ui.horizontal(|ui| {
            let (glyph, text) = if entry.enabled {
                (icon::PAUSE, "Switch off")
            } else {
                (icon::PLAY, "Switch on")
            };
            if ui
                .add_enabled_ui(!app.autostarts.is_loading(), |ui| {
                    kit::icon_button(ui, glyph, text, "")
                })
                .inner
                .clicked()
            {
                *switch = Some((entry.clone(), !entry.enabled));
            }
            if pending {
                ui.spinner();
            }
        });
        ui.add_space(6.0);
    }

    for (title, value) in [
        ("Source", t(source_text(entry.kind).1).to_string()),
        ("Applies to", t(scope_text(entry)).to_string()),
    ] {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(t(title))
                    .font(regular(12.0))
                    .color(palette.ink_soft),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(RichText::new(value).font(semibold(12.5)));
            });
        });
    }
    ui.add_space(8.0);

    if !entry.command.is_empty() {
        let mut copy = false;
        caption(ui, "Command", |ui| {
            copy = kit::glyph_button(ui, icon::COPY, "Copy").clicked();
        });
        if copy {
            ui.ctx().copy_text(entry.command.clone());
            app.set_status(t("Copied").to_string(), true);
        }
        soft_text(ui, &entry.command);
        ui.add_space(6.0);
    }
    if let Some(program) = &entry.program {
        let mut open = false;
        let openable = std::path::Path::new(program).is_file() && app.local().is_some();
        caption(ui, "Program", |ui| {
            if openable {
                open = kit::glyph_button(ui, icon::FOLDER, "Show in folder").clicked();
            }
        });
        soft_text(ui, program);
        if open && let Some(local) = app.local() {
            local.show_in_explorer(program, true);
        }
        ui.add_space(6.0);
    }
    let mut copy = false;
    caption(ui, "Defined in", |ui| {
        copy = kit::glyph_button(ui, icon::COPY, "Copy").clicked();
    });
    if copy {
        ui.ctx().copy_text(entry.location.clone());
        app.set_status(t("Copied").to_string(), true);
    }
    soft_text(ui, &entry.location);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Subsequent frames preserve the previous list without retrying a failed read.
    #[test]
    fn a_failed_read_stays_stopped_across_frames_and_keeps_entries() {
        let mut app = App::for_test();
        app.autostarts = AutostartState::default();
        let context = egui::Context::default();
        crate::theme::install(&context);
        for keep_old in [false, true] {
            app.autostarts.entries = keep_old.then(|| vec![entry("example.exe", "example.exe")]);
            app.autostarts.fail("read failed");
            for _ in 0..3 {
                let mut output = context.run_ui(egui::RawInput::default(), |ui| show(&mut app, ui));
                output.textures_delta.clear();
                assert!(!app.autostarts.is_loading());
                assert!(app.autostarts.failed.is_some());
                assert_eq!(
                    app.autostarts.entries.as_ref().map(Vec::len),
                    keep_old.then_some(1)
                );
            }
        }
    }

    /// Show read errors without retrying indefinitely.
    #[test]
    fn a_failed_read_is_reported_and_not_retried() {
        let mut state = AutostartState::default();
        let (sender, receiver) = mpsc::channel();
        let panic = std::panic::catch_unwind(|| panic!("Task Scheduler broke"));
        sender
            .send(Err(panic_text(panic.unwrap_err().as_ref())))
            .unwrap();
        state.job = Some(receiver);
        let (text, ok) = state.poll().expect("Meldung");
        assert!(!ok);
        assert_eq!(text, "Autostarts could not be read: Task Scheduler broke");
        assert_eq!(state.failed.as_deref(), Some(text.as_str()));
        assert!(!state.is_loading());

        // Treat a worker that exits without a result as a failure too.
        let (sender, receiver) = mpsc::channel::<Result<Done, String>>();
        drop(sender);
        state.job = Some(receiver);
        assert_eq!(
            state.poll().map(|(text, _)| text).as_deref(),
            Some("Autostarts could not be read")
        );
    }

    /// Mark the entry as running when its executable is running.
    #[test]
    fn a_running_program_is_recognised() {
        let mut app = App::for_test();
        crate::demo::fill(&mut app.data);
        let entries = crate::demo::autostarts();
        let running = running_entries(&mut app, &entries);
        let names: Vec<&str> = entries
            .iter()
            .filter(|entry| running[&entry.id])
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(names, ["Browser"]);
    }

    fn process(pid: u32, name: &str, command: &str) -> (ProcKey, ProcMeta) {
        let key = ProcKey { pid, start_time: 1 };
        (
            key,
            ProcMeta {
                key,
                parent: None,
                parent_pid: 0,
                name: name.to_string(),
                session: 1,
                command: Some(command.to_string()),
                directory: None,
                inherited: Default::default(),
            },
        )
    }

    fn entry(program: &str, command: &str) -> Autostart {
        Autostart {
            id: "test".to_string(),
            name: "Test".to_string(),
            kind: AutostartKind::Registry,
            command: command.to_string(),
            program: Some(program.to_string()),
            publisher: None,
            location: String::new(),
            all_users: false,
            enabled: true,
            inactive: None,
            locked: None,
        }
    }

    /// Reject same-named programs elsewhere and paths passed as arguments. Match the entire
    /// invocation for interpreters.
    #[test]
    fn only_the_started_program_file_counts_as_running() {
        let python = r"C:\Python\pythonw.exe";
        let powershell = r"C:\Windows\PowerShell\powershell.exe";
        let images: HashMap<u32, &str> = HashMap::from([
            (1, r"C:\Program Files\Browser\firefox.exe"),
            (2, r"C:\Tools\editor.exe"),
            (3, python),
            (4, python),
            (5, powershell),
        ]);
        let list = [
            process(1, "firefox.exe", "firefox.exe"),
            process(
                2,
                "editor.exe",
                r#"editor.exe "C:\UnrelatedApp\firefox.exe""#,
            ),
            process(
                3,
                "pythonw.exe",
                r#""C:\Python\pythonw.exe" C:\Scripts\Sync.py"#,
            ),
            process(
                4,
                "pythonw.exe",
                r"pythonw.exe C:\Scripts\other.py --input C:\Scripts\report.py",
            ),
            process(
                5,
                "powershell.exe",
                r"powershell.exe -ExecutionPolicy Bypass -File C:\Scripts\other.ps1",
            ),
        ];
        let processes: Vec<(ProcKey, &ProcMeta)> =
            list.iter().map(|(key, meta)| (*key, meta)).collect();
        let check = |program: &str, command: &str| {
            let mut image =
                |key: ProcKey, _: &ProcMeta| images.get(&key.pid).map(|path| path.to_string());
            is_running(
                &entry(program, command),
                Some(&normalized(program)),
                &processes,
                &mut image,
            )
        };
        assert!(check(
            r"C:\Program Files\Browser\firefox.exe",
            "firefox.exe"
        ));
        assert!(!check(
            r"C:\UnrelatedApp\firefox.exe",
            r#""C:\UnrelatedApp\firefox.exe" --unrelated"#
        ));
        // Accept equivalent executable paths for the same command, including case differences on
        // Windows.
        assert!(check(python, r"C:\Python\pythonw.exe C:\Scripts\Sync.py"));
        assert_eq!(
            check(python, r"C:\Python\pythonw.exe C:\Scripts\sync.py"),
            cfg!(windows)
        );
        // Reject another script that takes this script as an argument.
        assert!(!check(python, r"pythonw.exe C:\Scripts\report.py"));
        // Different scripts can share the same options.
        assert!(!check(
            powershell,
            r"powershell.exe -ExecutionPolicy Bypass -File C:\Scripts\sync.ps1"
        ));
        assert!(check(
            powershell,
            r"powershell.exe -ExecutionPolicy Bypass -File C:\Scripts\other.ps1"
        ));
        // A resolved, versioned Python executable is still an interpreter.
        let versioned = entry("/usr/bin/python3", "/usr/bin/python3 /opt/sync.py");
        let (key, meta) = process(9, "python3.12", "/usr/bin/python3 /opt/other.py");
        let mut image = |_: ProcKey, _: &ProcMeta| Some("/usr/bin/python3.12".to_string());
        assert!(!is_running(
            &versioned,
            Some("/usr/bin/python3.12"),
            &[(key, &meta)],
            &mut image
        ));
        let (key, meta) = process(9, "python3.12", "/usr/bin/python3 /opt/sync.py");
        assert!(is_running(
            &versioned,
            Some("/usr/bin/python3.12"),
            &[(key, &meta)],
            &mut image
        ));
        for name in [
            "python3.12",
            "pythonw3",
            "ruby3.2",
            r"C:\Python312\python3.12.exe",
        ] {
            assert!(is_interpreter(name), "{name}");
        }
        assert!(!is_interpreter("steam.exe") && !is_interpreter("firefox"));
        // An interpreter without arguments cannot identify a script.
        assert!(!check(python, python));
        // Running status requires a resolved executable.
        let mut none = |_: ProcKey, _: &ProcMeta| None;
        assert!(!is_running(
            &entry("firefox.exe", "firefox.exe"),
            None,
            &processes,
            &mut none
        ));
    }

    #[test]
    fn search_and_filter_narrow_the_list() {
        let entries = crate::demo::autostarts();
        let names = |show, filter: &str| -> Vec<String> {
            entries
                .iter()
                .filter(|entry| matches(entry, show, filter))
                .map(|entry| entry.name.clone())
                .collect()
        };
        assert_eq!(names(Show::Disabled, ""), ["Game Launcher"]);
        assert_eq!(names(Show::All, "cloud sync inc"), ["Cloud Sync"]);
        assert_eq!(names(Show::All, "/logon"), ["Vendor Updater"]);
        assert!(names(Show::Enabled, "launcher").is_empty());
    }
}
