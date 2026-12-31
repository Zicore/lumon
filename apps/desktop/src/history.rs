//! Resource usage by application over time and recorded incidents.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align2, Color32, CornerRadius, Rect, RichText, Sense, Stroke, pos2, vec2,
};
use mon_collect::catalog::Catalog;
use mon_collect::tree::{Owner, owner_of};
use mon_diagnose::{Incident, Symptom, find_incidents};
use mon_model::{Frame, ProcKey, ProcUsage};
use mon_recorder::load;
use mon_runtime::{now_ms, recordings_dir};

use crate::app::{App, Page};
use crate::chart_view::{self, Mark, Plot, Series, Unit};
use crate::charts::{TimeRange, draw_axis};
use crate::data::Review;
use crate::i18n::{self, t, tf};
use crate::kit;
use crate::theme::{self, bytes, colors, icon, icons, rate, regular, semibold, with_alpha};

const LOOKBACK_MS: u64 = 24 * 3_600_000;
const REFRESH: Duration = Duration::from_secs(60);
/// Time to show before and after each incident in review mode.
const CONTEXT_MS: u64 = 120_000;
const LABEL_WIDTH: f32 = 170.0;
const LANE_HEIGHT: f32 = 22.0;
const INCIDENT_DURATION_WIDTH: f32 = 640.0;
const MAX_LANES: usize = 12;
/// CPU share at which a cell becomes fully opaque.
const FULL_CELL_PERCENT: f32 = 25.0;

/// Background result containing incidents, frame count and minute summaries.
type Scan = (Vec<Incident>, usize, Vec<Bucket>);

#[derive(Default)]
pub struct IncidentState {
    pub list: Vec<Incident>,
    pub frames_scanned: usize,
    pending: Option<Receiver<Scan>>,
    loaded: Option<Instant>,
    /// Fixed list that never reloads.
    frozen: bool,
    /// Incident under investigation.
    pub open: Option<Incident>,
    /// Per-minute overview for the last 24 hours.
    pub overview: Vec<Bucket>,
    /// Keep the reason for missing minutes visible with the overview.
    pub overview_note: Option<String>,
    /// Center time of the interval requested from a remote machine.
    remote_center: Option<u64>,
    /// Interval selected in the overview.
    pub window: Option<(u64, u64)>,
    /// Event list filter.
    pub symptom: Option<Symptom>,
    pub search: String,
    /// Show repeated events individually.
    pub separate: bool,
    /// Expanded groups keyed by the newest event's start time.
    pub expanded: std::collections::HashSet<u64>,
}

fn catalog_from(
    metas: std::collections::HashMap<mon_model::ProcKey, mon_model::ProcMeta>,
) -> Catalog {
    let mut catalog = Catalog::default();
    for meta in metas.into_values() {
        catalog.insert(meta);
    }
    catalog
}

impl IncidentState {
    /// Use demo incidents in place of recorded ones.
    pub fn use_demo(&mut self, data: &crate::data::Data) {
        self.list = find_incidents(&data.frames, &data.catalog);
        self.frames_scanned = data.frames.len();
        self.overview = buckets(&data.frames);
        self.frozen = true;
    }

    pub fn poll(&mut self) {
        if let Some(receiver) = &self.pending
            && let Ok((list, frames, overview)) = receiver.try_recv()
        {
            self.list = list;
            self.frames_scanned = frames;
            self.overview = overview;
            self.pending = None;
            self.loaded = Some(Instant::now());
        }
    }

    /// Whether a recording read is in progress.
    #[cfg(test)]
    pub fn is_loading(&self) -> bool {
        self.pending.is_some()
    }

    /// Whether the list comes from disk recordings or in-memory data.
    #[cfg(test)]
    pub fn reads_recordings(&self) -> bool {
        !self.frozen
    }

    /// Read this machine's recordings. Only [`refresh_incidents`] calls this after checking the
    /// displayed machine.
    fn refresh_from_disk(&mut self, context: &egui::Context) {
        if self.frozen
            || self.pending.is_some()
            || self.loaded.is_some_and(|time| time.elapsed() < REFRESH)
        {
            return;
        }
        let (sender, receiver) = channel();
        let repaint = context.clone();
        std::thread::spawn(move || {
            let now = now_ms();
            let recording = load(&recordings_dir(), now.saturating_sub(LOOKBACK_MS), now);
            let frames = recording.frames;
            let catalog = catalog_from(recording.metas);
            let list = find_incidents(&frames, &catalog);
            let _ = sender.send((list, frames.len(), buckets(&frames)));
            repaint.request_repaint();
        });
        self.pending = Some(receiver);
    }
}

/// Refresh incidents when due. Disk recordings belong to the local machine. Remote machines supply
/// overviews and intervals from their own recordings.
pub fn refresh_incidents(app: &mut App, context: &egui::Context) {
    // Keep state with the machine's view when switching machines.
    let shown = app.sources.active().id;
    if app.shows_local() {
        app.incidents.refresh_from_disk(context);
        return;
    }
    if !app.extensions.can_query_history(shown) {
        return;
    }
    context.request_repaint_after(Duration::from_millis(250));
    if let Some(answer) = app.extensions.take_history(shown, Instant::now()) {
        receive_remote(app, answer);
    } else if app.incidents.remote_center.is_some() && !app.extensions.history_pending(shown) {
        // A request for another machine replaced this interval request.
        app.incidents.remote_center = None;
        app.set_status(t("This period was not loaded").to_string(), false);
    }
    let due = app
        .incidents
        .loaded
        .is_none_or(|time| time.elapsed() >= REFRESH);
    if due && !app.extensions.history_pending(shown) && app.incidents.remote_center.is_none() {
        let now = now_ms();
        if app
            .extensions
            .request_history(
                shown,
                now.saturating_sub(LOOKBACK_MS),
                now,
                true,
                Instant::now(),
            )
            .is_ok()
        {
            app.incidents.loaded = Some(Instant::now());
        }
    }
}

/// Apply a completed remote history response. Use minute summaries for the overview and restrict
/// detailed intervals to the boot containing the selected time.
fn receive_remote(app: &mut App, answer: crate::extensions::HistoryRequest) {
    // Translate known notes from the runner, extension and app. Any note indicates incomplete data
    // even when some values are present.
    let notes = answer
        .notes
        .iter()
        .map(|note| t(note))
        .collect::<Vec<_>>()
        .join("; ");
    let incomplete = (!notes.is_empty()).then(|| tf("Incomplete: {}", &[&notes]));
    if answer.overview {
        app.incidents.overview = answer
            .answers
            .iter()
            .flat_map(|part| part.minutes.iter())
            .filter_map(|minute| {
                Some(Bucket {
                    time_ms: minute.time_ms,
                    cpu: minute.cpu_percent?,
                    memory: minute.memory_percent,
                    response_ms: None,
                })
            })
            .collect();
        app.incidents.overview.sort_by_key(|bucket| bucket.time_ms);
        app.incidents.overview_note = incomplete.clone();
        if app.incidents.overview.is_empty() && !notes.is_empty() {
            app.set_status(notes, false);
        } else if let Some(incomplete) = incomplete {
            app.set_status(incomplete, false);
        }
        return;
    }
    let Some(center) = app.incidents.remote_center.take() else {
        return;
    };
    // Boot with the ticks closest to the selected time.
    let boot = answer
        .answers
        .iter()
        .flat_map(|part| {
            part.frames
                .iter()
                .map(move |frame| (part.boot, frame.time_ms))
        })
        .min_by_key(|(_, time)| time.abs_diff(center))
        .map(|(boot, _)| boot);
    let Some(boot) = boot else {
        // Clear ticks from the previous interval when the new one is empty.
        app.data.review = None;
        app.incidents.window = None;
        app.cursor_ms = None;
        let text = if notes.is_empty() {
            t("This period is no longer recorded").to_string()
        } else {
            notes
        };
        app.set_status(text, false);
        return;
    };
    let mut frames = Vec::new();
    let mut catalog = Catalog::for_platform(app.data.catalog.platform());
    let mut other_boots = false;
    for part in answer.answers {
        if part.boot != boot {
            other_boots |= !part.frames.is_empty();
            continue;
        }
        frames.extend(part.frames);
        for meta in part.metas {
            catalog.insert(meta);
        }
    }
    frames.sort_by_key(|frame| frame.time_ms);
    let status: Vec<String> = other_boots
        .then(|| {
            t("The computer restarted in this period; only the part around the chosen time is shown")
                .to_string()
        })
        .into_iter()
        .chain(incomplete)
        .collect();
    let note = (!status.is_empty()).then(|| status.join(" · "));
    if let Some(note) = &note {
        app.set_status(note.clone(), false);
    }
    app.data.review = Some(Review {
        frames,
        catalog,
        start_ms: answer.from_ms,
        note,
    });
    app.cursor_ms = Some(center);
}

/// Mark incomplete data and show the reason in a tooltip.
pub fn incomplete(ui: &mut egui::Ui, note: &str) {
    ui.label(
        RichText::new(t("Incomplete"))
            .font(regular(12.5))
            .color(colors(ui.ctx()).warning),
    )
    .on_hover_text(note);
}

/// Open an incident in History, load the surrounding recording and set the selected time across all
/// pages.
pub fn open_incident(app: &mut App, incident: &Incident) {
    app.lane_metric = crate::investigate::lane_metric_for(incident.kind);
    app.recordings.selected = false;
    if app.demo || !app.shows_local() {
        // Demo and remote data are already in memory. Jump directly to the selected time.
        app.cursor_ms = Some(incident.end_ms);
        app.range_seconds = 900;
        app.incidents.open = Some(incident.clone());
        app.open(Page::History);
        return;
    }
    let recording = load(
        &recordings_dir(),
        incident.start_ms.saturating_sub(CONTEXT_MS),
        incident.end_ms + CONTEXT_MS,
    );
    if recording.frames.is_empty() {
        app.set_status(t("This period is no longer recorded").to_string(), false);
        return;
    }
    app.data.review = Some(Review {
        frames: recording.frames,
        catalog: catalog_from(recording.metas),
        start_ms: incident.start_ms,
        note: None,
    });
    app.cursor_ms = Some(incident.end_ms);
    app.incidents.open = Some(incident.clone());
    app.open(Page::History);
}

/// Resource shown in the tracks, for example to identify which app was using the disk.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LaneMetric {
    #[default]
    Cpu,
    Memory,
    Disk,
    Gpu,
}

impl LaneMetric {
    const ALL: [Self; 4] = [Self::Cpu, Self::Memory, Self::Disk, Self::Gpu];

    fn title(self) -> &'static str {
        match self {
            Self::Cpu => "CPU",
            Self::Memory => "Memory",
            Self::Disk => "Disks",
            Self::Gpu => "GPU",
        }
    }

    fn color(self, context: &egui::Context) -> Color32 {
        match self {
            Self::Cpu => colors(context).cpu,
            Self::Memory => colors(context).memory,
            Self::Disk => colors(context).disk,
            Self::Gpu => colors(context).heat,
        }
    }

    fn value(self, usage: &ProcUsage) -> f32 {
        match self {
            Self::Cpu => usage.cpu_percent,
            Self::Memory => usage.private_bytes as f32,
            Self::Disk => usage.read_bytes_per_s + usage.write_bytes_per_s,
            Self::Gpu => usage.gpu_percent,
        }
    }

    fn text(self, value: f32) -> String {
        match self {
            Self::Cpu | Self::Gpu => format!("{} %", crate::i18n::decimal(value, 1)),
            Self::Memory => bytes(f64::from(value)),
            Self::Disk => rate(value),
        }
    }

    /// Value at full color intensity. Scale memory and I/O to the interval peak with a minimum
    /// scale so idle usage never looks like full load.
    fn full_value(self, largest: f32) -> f32 {
        match self {
            Self::Cpu => FULL_CELL_PERCENT,
            Self::Gpu => 100.0,
            Self::Memory => largest.max(1024.0 * 1024.0 * 1024.0),
            Self::Disk => largest.max(10.0 * 1024.0 * 1024.0),
        }
    }
}

pub struct Lane {
    pub owner: Owner,
    total: f32,
    pub cells: Vec<f32>,
}

/// All lanes use the same half-open intervals. The final interval also
/// contains the right endpoint, including the newest frame in a live view.
struct LaneColumn {
    start_ms: u64,
    count: u32,
    sample_ms: u64,
}

pub struct LaneChart {
    pub lanes: Vec<Lane>,
    columns: Vec<LaneColumn>,
    metric: LaneMetric,
    range: TimeRange,
}

pub fn build_lanes(
    frames: &[Frame],
    catalog: &Catalog,
    range: TimeRange,
    columns: usize,
    metric: LaneMetric,
) -> LaneChart {
    let start = frames.partition_point(|frame| frame.time_ms < range.from_ms);
    let span = range.to_ms.saturating_sub(range.from_ms);
    let columns = (columns as u64).min(span).max(1) as usize;
    let mut intervals: Vec<_> = (0..columns)
        .map(|i| LaneColumn {
            start_ms: range.from_ms
                + (u128::from(span) * i as u128).div_ceil(columns as u128) as u64,
            count: 0,
            sample_ms: 0,
        })
        .collect();
    let mut owners: HashMap<ProcKey, Owner> = HashMap::new();
    let mut cache: HashMap<ProcKey, Option<ProcKey>> = HashMap::new();
    let mut lanes: HashMap<ProcKey, Vec<f32>> = HashMap::new();
    let mut column = 0;

    for frame in &frames[start..] {
        if frame.time_ms > range.to_ms {
            break;
        }
        while intervals
            .get(column + 1)
            .is_some_and(|next| next.start_ms <= frame.time_ms)
        {
            column += 1;
        }
        intervals[column].count += 1;
        intervals[column].sample_ms = frame.time_ms;
        for (key, usage) in &frame.usage {
            let value = metric.value(usage);
            if value <= 0.01 {
                continue;
            }
            let owner_key = *cache.entry(*key).or_insert_with(|| {
                let owner = owner_of(*key, catalog)?;
                let id = owner.key;
                owners.entry(id).or_insert(owner);
                Some(id)
            });
            if let Some(owner_key) = owner_key {
                lanes.entry(owner_key).or_insert_with(|| vec![0.0; columns])[column] += value;
            }
        }
        // Only CPU time is available for exited processes.
        for group in frame.churn.iter().filter(|_| metric == LaneMetric::Cpu) {
            let owner = group
                .parent
                .and_then(|parent| owner_of(parent, catalog))
                .unwrap_or_else(|| Owner::unknown(&group.name));
            let id = owner.key;
            owners.entry(id).or_insert(owner);
            lanes.entry(id).or_insert_with(|| vec![0.0; columns])[column] += group.cpu_percent;
        }
    }

    // Combine programs with the same name into one track, such as all `rustc` invocations.
    let mut by_label: HashMap<String, Lane> = HashMap::new();
    for (key, mut cells) in lanes {
        let Some(owner) = owners.remove(&key) else {
            continue;
        };
        // Average samples when several seconds share a column.
        for (cell, interval) in cells.iter_mut().zip(&intervals) {
            *cell /= interval.count.max(1) as f32;
        }
        let total: f32 = cells.iter().sum();
        match by_label.entry(owner.label.clone()) {
            Entry::Occupied(mut existing) => {
                let lane = existing.get_mut();
                lane.total += total;
                for (sum, cell) in lane.cells.iter_mut().zip(&cells) {
                    *sum += cell;
                }
            }
            Entry::Vacant(slot) => {
                slot.insert(Lane {
                    owner,
                    total,
                    cells,
                });
            }
        }
    }
    let mut result: Vec<Lane> = by_label.into_values().collect();
    result.sort_by(|left, right| {
        right
            .total
            .total_cmp(&left.total)
            .then_with(|| left.owner.label.cmp(&right.owner.label))
    });
    result.truncate(MAX_LANES);
    LaneChart {
        lanes: result,
        columns: intervals,
        metric,
        range,
    }
}

fn cell_color(value: f32, full: f32, color: Color32) -> Color32 {
    let share = (value / full).clamp(0.0, 1.0);
    // Use a square root scale to keep light loads visible.
    with_alpha(color, (40.0 + share.sqrt() * 215.0) as u8)
}

pub fn show(app: &mut App, ui: &mut egui::Ui) {
    if app.recordings.selected {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(icon::HISTORY)
                    .font(icons(16.0))
                    .color(colors(ui.ctx()).ink_soft),
            );
            ui.label(RichText::new(t("History")).font(semibold(18.0)));
        });
    } else {
        app.page_header(ui, icon::HISTORY, "History");
    }
    // On-disk recordings belong to this machine alone.
    if app.shows_local() {
        ui.horizontal(|ui| {
            ui.selectable_value(&mut app.recordings.selected, false, t("Activity"));
            ui.selectable_value(&mut app.recordings.selected, true, t("Recordings"));
        });
        ui.add_space(8.0);
    } else {
        app.recordings.selected = false;
    }
    if app.recordings.selected {
        app.recordings.show(ui);
        return;
    }
    let context = ui.ctx().clone();
    refresh_incidents(app, &context);
    if let Some(incident) = app.incidents.open.clone() {
        crate::investigate::show(app, ui, &incident);
        return;
    }

    egui::ScrollArea::vertical()
        .id_salt("history_page")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            overview(app, ui);
            ui.add_space(12.0);
            activity(app, ui);
            ui.add_space(12.0);
            incidents(app, ui);
            ui.add_space(8.0);
        });
}

/// One minute in the daily recording overview.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Bucket {
    /// Start of the minute.
    pub time_ms: u64,
    /// Mean CPU utilization as a percentage.
    pub cpu: f32,
    /// Mean percentage of memory in use, if measured.
    pub memory: Option<f32>,
    /// Worst response time in the minute, if measured.
    pub response_ms: Option<f32>,
}

const BUCKET_MS: u64 = 60_000;

/// Aggregate frames into minutes, oldest first.
pub fn buckets(frames: &[Frame]) -> Vec<Bucket> {
    let mut result: Vec<Bucket> = Vec::new();
    let mut count = 0u32;
    let finish = |bucket: &mut Bucket, count: u32| {
        bucket.cpu /= count.max(1) as f32;
        if let Some(memory) = &mut bucket.memory {
            *memory /= count.max(1) as f32;
        }
    };
    for frame in frames {
        let start = frame.time_ms - frame.time_ms % BUCKET_MS;
        let system = &frame.system;
        match result.last_mut() {
            Some(last) if last.time_ms == start => {
                count += 1;
                last.cpu += system.cpu_percent;
                if let Some(memory) = &mut last.memory {
                    *memory += system.memory_used_percent();
                }
                last.response_ms = Some(
                    last.response_ms
                        .unwrap_or(0.0)
                        .max(system.probes.sched_normal_ms),
                );
            }
            _ => {
                if let Some(last) = result.last_mut() {
                    finish(last, count);
                }
                result.push(Bucket {
                    time_ms: start,
                    cpu: system.cpu_percent,
                    memory: Some(system.memory_used_percent()),
                    response_ms: Some(system.probes.sched_normal_ms),
                });
                count = 1;
            }
        }
    }
    if let Some(last) = result.last_mut() {
        finish(last, count);
    }
    result
}

/// Duration selected by clicking the overview.
const PERIOD_MS: u64 = 10 * 60_000;
const OVERVIEW_HEIGHT: f32 = 64.0;
const MARKER_HEIGHT: f32 = 8.0;
const MIN_OVERVIEW_SPAN_MS: u64 = 3_600_000;

/// Load a recorded interval around `center` for the tracks and list. Apply the selected time across
/// pages.
pub fn open_period(app: &mut App, center: u64) {
    let from = center.saturating_sub(PERIOD_MS / 2);
    let to = from + PERIOD_MS;
    app.incidents.open = None;
    let shown = app.sources.active().id;
    if !app.demo && !app.shows_local() && app.extensions.can_query_history(shown) {
        // Ask the remote machine and clear the previous interval until `refresh_incidents` receives
        // the response.
        app.data.review = None;
        app.cursor_ms = None;
        app.incidents.window = Some((from, to));
        app.incidents.remote_center = Some(center);
        if let Err(error) = app
            .extensions
            .request_history(shown, from, to, false, Instant::now())
        {
            app.incidents.remote_center = None;
            app.set_status(error, false);
        }
        return;
    }
    if app.demo || !app.shows_local() {
        app.cursor_ms = Some(center);
        app.incidents.window = Some((from, to));
        return;
    }
    let recording = load(&recordings_dir(), from, to);
    if recording.frames.is_empty() {
        app.set_status(t("This period is no longer recorded").to_string(), false);
        return;
    }
    app.data.review = Some(Review {
        frames: recording.frames,
        catalog: catalog_from(recording.metas),
        start_ms: from,
        note: None,
    });
    app.cursor_ms = Some(center);
    app.incidents.window = Some((from, to));
}

/// Full day of recorded CPU, memory and incidents. Click to select an interval.
fn overview(app: &mut App, ui: &mut egui::Ui) {
    let palette = *colors(ui.ctx());
    let buckets = app.incidents.overview.clone();
    let now = now_ms();
    let first = buckets.first().map_or(now, |bucket| bucket.time_ms);
    let from = first
        .max(now.saturating_sub(LOOKBACK_MS))
        .min(now.saturating_sub(MIN_OVERVIEW_SPAN_MS));
    let range = TimeRange {
        from_ms: from,
        to_ms: now,
    };
    let mut chosen = None;
    let title = t("Timeline of the last 24 hours");
    let mut expand = false;
    egui::Frame::new()
        .fill(palette.raised)
        .stroke(Stroke::new(1.0, palette.line))
        .corner_radius(10)
        .inner_margin(egui::Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(tf("Since {}", &[&theme::clock_short(from)]))
                        .font(semibold(14.0)),
                );
                if app.incidents.pending.is_some()
                    || app.extensions.history_pending(app.sources.active().id)
                {
                    ui.spinner();
                }
                if let Some(note) = &app.incidents.overview_note {
                    incomplete(ui, note);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    expand = kit::expand_inline(ui, title);
                    for (label, color) in [
                        ("Heat load", palette.heat),
                        ("Hang", palette.critical),
                        ("Memory", palette.memory),
                        ("CPU", palette.cpu),
                    ] {
                        ui.label(
                            RichText::new(t(label))
                                .font(regular(11.5))
                                .color(palette.ink_soft),
                        );
                        let (dot, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
                        ui.painter().rect_filled(dot.shrink(1.0), 2.0, color);
                        ui.add_space(6.0);
                    }
                });
            });
            ui.add_space(4.0);
            let width = ui.available_width();
            let (rect, response) = ui.allocate_exact_size(
                vec2(width, OVERVIEW_HEIGHT + MARKER_HEIGHT + 22.0),
                Sense::click(),
            );
            let painter = ui.painter_at(rect);
            let plot = Rect::from_min_size(rect.min, vec2(width, OVERVIEW_HEIGHT));
            let markers = Rect::from_min_size(
                pos2(rect.left(), plot.bottom() + 3.0),
                vec2(width, MARKER_HEIGHT),
            );
            painter.rect_filled(plot, 3.0, palette.sunken);
            if buckets.is_empty() {
                painter.text(
                    plot.center(),
                    Align2::CENTER_CENTER,
                    t(if app.incidents.pending.is_some() {
                        "Reading the recording …"
                    } else {
                        "Nothing recorded yet"
                    }),
                    regular(12.5),
                    palette.ink_faint,
                );
            }
            let y = |percent: f32| {
                plot.bottom() - (percent / 100.0).clamp(0.0, 1.0) * (plot.height() - 4.0)
            };
            // Join consecutive minutes and leave gaps empty.
            let mut segments: Vec<Vec<&Bucket>> = Vec::new();
            for bucket in buckets.iter().filter(|bucket| bucket.time_ms >= from) {
                match segments.last_mut() {
                    Some(segment)
                        if segment
                            .last()
                            .is_some_and(|last| bucket.time_ms - last.time_ms <= 2 * BUCKET_MS) =>
                    {
                        segment.push(bucket);
                    }
                    _ => segments.push(vec![bucket]),
                }
            }
            for segment in &segments {
                let cpu: Vec<egui::Pos2> = segment
                    .iter()
                    .map(|bucket| pos2(range.x(plot, bucket.time_ms), y(bucket.cpu)))
                    .collect();
                let mut mesh = egui::Mesh::default();
                for (index, point) in cpu.iter().enumerate() {
                    mesh.colored_vertex(*point, with_alpha(palette.cpu, 90));
                    mesh.colored_vertex(pos2(point.x, plot.bottom()), with_alpha(palette.cpu, 14));
                    if index > 0 {
                        let base = index as u32 * 2;
                        mesh.add_triangle(base - 2, base - 1, base);
                        mesh.add_triangle(base - 1, base, base + 1);
                    }
                }
                painter.add(egui::Shape::mesh(mesh));
                if cpu.len() >= 2 {
                    painter.add(egui::Shape::line(cpu, Stroke::new(1.5, palette.cpu)));
                    // Break the line where memory readings are missing.
                    for run in segment.split(|bucket| bucket.memory.is_none()) {
                        let memory: Vec<egui::Pos2> = run
                            .iter()
                            .filter_map(|bucket| {
                                Some(pos2(range.x(plot, bucket.time_ms), y(bucket.memory?)))
                            })
                            .collect();
                        if memory.len() >= 2 {
                            painter
                                .add(egui::Shape::line(memory, Stroke::new(1.25, palette.memory)));
                        }
                    }
                }
            }
            // Draw incident markers at least 3 px wide below the chart.
            for incident in &app.incidents.list {
                if incident.end_ms < from {
                    continue;
                }
                let left = range.x(plot, incident.start_ms.max(from));
                let right = range.x(plot, incident.end_ms).max(left + 3.0);
                let color = match incident.symptom {
                    Symptom::Hang => palette.critical,
                    Symptom::Heat => palette.heat,
                };
                painter.rect_filled(
                    Rect::from_min_max(pos2(left, markers.top()), pos2(right, markers.bottom())),
                    1.0,
                    color,
                );
            }
            if let Some((start, end)) = app.incidents.window {
                let left = range.x(plot, start.max(from));
                let right = range.x(plot, end.min(now)).max(left + 3.0);
                let span =
                    Rect::from_min_max(pos2(left, plot.top()), pos2(right, markers.bottom()));
                painter.rect_filled(span, 2.0, with_alpha(palette.accent, 40));
                painter.rect_stroke(
                    span,
                    2.0,
                    Stroke::new(1.5, palette.accent),
                    egui::StrokeKind::Inside,
                );
            }
            if let Some(cursor) = app.cursor_ms.filter(|cursor| *cursor >= from) {
                let x = range.x(plot, cursor);
                painter.line_segment(
                    [pos2(x, plot.top()), pos2(x, markers.bottom())],
                    Stroke::new(1.5, palette.ink),
                );
            }
            // Space time labels evenly below the axis.
            let labels = ((width / 110.0) as u64).clamp(2, 9);
            for step in 0..=labels {
                let time = from + (now - from) * step / labels;
                let x = range.x(plot, time);
                let align = if step == 0 {
                    Align2::LEFT_TOP
                } else if step == labels {
                    Align2::RIGHT_TOP
                } else {
                    Align2::CENTER_TOP
                };
                painter.text(
                    pos2(x, markers.bottom() + 4.0),
                    align,
                    theme::clock_short(time),
                    regular(11.0),
                    palette.ink_faint,
                );
            }
            if let Some(pointer) = response.hover_pos() {
                let time = range.time(plot, pointer.x);
                painter.line_segment(
                    [
                        pos2(pointer.x, plot.top()),
                        pos2(pointer.x, markers.bottom()),
                    ],
                    Stroke::new(1.0, with_alpha(palette.ink, 90)),
                );
                let nearest = buckets
                    .iter()
                    .min_by_key(|bucket| bucket.time_ms.abs_diff(time))
                    .filter(|bucket| bucket.time_ms.abs_diff(time) <= 2 * BUCKET_MS);
                let text = match nearest {
                    Some(bucket) => format!(
                        "{}\n{} {} %\n{} {} %\n{} {} ms\n{}",
                        theme::clock_short(bucket.time_ms),
                        t("CPU (1 min average)"),
                        i18n::decimal(f64::from(bucket.cpu), 0),
                        t("RAM (1 min average)"),
                        bucket.memory.map_or_else(
                            || "–".to_string(),
                            |memory| i18n::decimal(f64::from(memory), 0)
                        ),
                        t("Response time (1 min maximum)"),
                        bucket
                            .response_ms
                            .map_or_else(|| "–".to_string(), |ms| i18n::decimal(f64::from(ms), 0)),
                        t("Click to view these 10 minutes"),
                    ),
                    None => format!("{}\n{}", theme::clock_short(time), t("No data")),
                };
                response.clone().on_hover_text_at_pointer(text);
            }
            if response.clicked()
                && let Some(pointer) = response.interact_pointer_pos()
            {
                chosen = Some(range.time(plot, pointer.x));
            }
            if expand {
                let series = |label: &str, color, read: fn(&Bucket) -> f32| Series {
                    label: t(label).into(),
                    color,
                    samples: buckets
                        .iter()
                        .filter(|b| (from..=now).contains(&b.time_ms))
                        .map(|b| (b.time_ms, read(b)))
                        .collect(),
                };
                let mut detail = Plot::new(
                    range,
                    Unit::Percent,
                    100.0,
                    series("CPU (1 min average)", palette.cpu, |b| b.cpu),
                );
                detail
                    .series
                    .push(series("RAM (1 min average)", palette.memory, |b| {
                        b.memory.unwrap_or(f32::NAN)
                    }));
                detail.gap_ms = 2 * BUCKET_MS;
                detail.note = app.incidents.overview_note.clone();
                detail.source = Some(app.source().name.clone());
                detail.response_ms = buckets
                    .iter()
                    .filter_map(|b| Some((b.time_ms, b.response_ms?)))
                    .collect();
                for incident in &app.incidents.list {
                    let (label, color) = match incident.symptom {
                        Symptom::Hang => ("Hang", palette.critical),
                        Symptom::Heat => ("Heat load", palette.heat),
                    };
                    detail.marks.push(Mark {
                        start: incident.start_ms,
                        end: incident.end_ms,
                        color,
                        label: t(label).into(),
                    });
                }
                if let Some((start, end)) = app.incidents.window {
                    detail.marks.push(Mark {
                        start,
                        end,
                        color: palette.accent,
                        label: t("Activity").into(),
                    });
                }
                detail.open(ui, title, app.cursor_ms);
            }
            kit::describe(ui, &response, title);
        });
    if let Some(time) = chosen {
        open_period(app, time);
    }
}

/// Per-application tracks and response times for the selected interval or the last few minutes.
fn activity(app: &mut App, ui: &mut egui::Ui) {
    let range = app.range();
    ui.horizontal(|ui| {
        kit::section_title(ui, "Activity");
        let text = match app.incidents.window {
            Some((from, to)) => format!("{}–{}", theme::clock(from), theme::clock(to)),
            None => tf("last {}", &[&theme::duration(range.seconds())]),
        };
        ui.label(
            RichText::new(text)
                .font(regular(12.5))
                .color(colors(ui.ctx()).ink_soft),
        );
        if app.incidents.window.is_some()
            && kit::icon_button(ui, icon::BACK, "Live", "Back to live view (Esc)").clicked()
        {
            app.back_to_live();
        }
    });
    lanes_with_selector(app, ui);
    let response = |frame: &Frame| frame.system.probes.sched_normal_ms;
    let frames = app.data.source_frames();
    let max = crate::charts::auto_max(frames, range, &response, 50.0);
    let current = app
        .data
        .index_at(app.cursor_ms)
        .map(|index| frames[index].system.probes.sched_normal_ms);
    let track = crate::charts::Track {
        unit: crate::chart_view::Unit::Milliseconds,
        title: t("Response time"),
        value_text: current.map_or_else(String::new, |value| {
            format!("{} ms", i18n::decimal(f64::from(value), 0))
        }),
        color: colors(ui.ctx()).ink_soft,
        max,
        scale_text: Some(format!("{} ms", i18n::decimal(f64::from(max), 0))),
        value: &response,
        threshold: Some(25.0),
    };
    let live = !app.is_frozen() && !app.is_reviewing();
    let input = crate::charts::track_stack(
        ui,
        &[track],
        frames,
        range,
        app.cursor_ms,
        live,
        LABEL_WIDTH,
        48.0,
        None,
    );
    if let Some(time) = input.set_cursor {
        app.cursor_ms = Some(time);
    }
}

/// Application tracks with a resource selector above them.
pub fn lanes_with_selector(app: &mut App, ui: &mut egui::Ui) {
    let mut expand = false;
    ui.horizontal(|ui| {
        kit::section_title(ui, "By application");
        ui.add_space(8.0);
        for metric in LaneMetric::ALL {
            let label = RichText::new(t(metric.title())).font(regular(12.0));
            if ui
                .selectable_label(app.lane_metric == metric, label)
                .clicked()
            {
                app.lane_metric = metric;
            }
        }
        let title = format!("{} · {}", t("By application"), t(app.lane_metric.title()));
        expand = kit::expand_inline(ui, &title);
    });
    let width = ui.available_width();
    let range = app.range();
    let plot_width = (width - LABEL_WIDTH).max(10.0);
    let columns = (plot_width.min(range.seconds().max(10) as f32) as usize).max(2);
    let frames = app.data.source_frames();
    let metric = app.lane_metric;
    let chart = build_lanes(frames, app.data.source_catalog(), range, columns, metric);
    let live = !app.is_frozen() && !app.is_reviewing();
    chart.draw(ui, &mut app.cursor_ms, false, live);
    if expand {
        let title = format!("{} · {}", t("By application"), t(metric.title()));
        chart_view::open(ui, &title, app.cursor_ms, None, move |ui, cursor| {
            chart.draw(ui, cursor, true, false);
        });
    }
}

// Group boundaries need not fall on whole seconds.
fn lane_time(ms: u64) -> String {
    let clock = theme::clock(ms);
    let fraction = ms % 1000;
    if fraction == 0 {
        return clock;
    }
    let separator = if i18n::is_german() { ',' } else { '.' };
    format!("{clock}{separator}{fraction:03}")
}

impl LaneChart {
    fn edge(&self, plot: Rect, index: usize) -> f32 {
        self.columns
            .get(index)
            .map_or(plot.right(), |col| self.range.x(plot, col.start_ms))
    }

    fn column_at(&self, plot: Rect, x: f32) -> usize {
        self.columns
            .partition_point(|col| self.range.x(plot, col.start_ms) <= x)
            .saturating_sub(1)
    }

    // Rounding the inverse projection at a boundary can put the cursor
    // one millisecond before the cell under the pointer.
    fn cursor_time(&self, plot: Rect, x: f32) -> u64 {
        let index = self.column_at(plot, x);
        let last = self
            .columns
            .get(index + 1)
            .map_or(self.range.to_ms, |next| next.start_ms - 1);
        self.range
            .time(plot, x)
            .clamp(self.columns[index].start_ms, last)
    }

    fn tooltip(&self, lane: &Lane, index: usize, enlarged: bool) -> String {
        let col = &self.columns[index];
        let value = self.metric.text(lane.cells[index]);
        let name = &lane.owner.label;
        match col.count {
            0 => format!("{name} · {}", t("No data")),
            1 if enlarged => format!("{name} · {} · {value}", lane_time(col.sample_ms)),
            1 => tf(
                "{}\n{}, {} ago",
                &[
                    name,
                    &value,
                    &theme::duration(self.range.to_ms.saturating_sub(col.sample_ms) / 1000),
                ],
            ),
            _ => {
                let end = self
                    .columns
                    .get(index + 1)
                    .map_or(self.range.to_ms, |next| next.start_ms);
                format!(
                    "{name} · {}–{} · {}",
                    lane_time(col.start_ms),
                    lane_time(end),
                    tf("Average {}", &[&value])
                )
            }
        }
    }

    fn draw(&self, ui: &mut egui::Ui, cursor: &mut Option<u64>, enlarged: bool, live: bool) {
        let width = ui.available_width();
        let lanes = &self.lanes;
        let range = self.range;
        let metric = self.metric;
        let lane_height = if enlarged {
            ((ui.available_height() - 25.0) / lanes.len().max(1) as f32).max(16.0)
        } else {
            LANE_HEIGHT
        };
        let largest = lanes
            .iter()
            .flat_map(|lane| lane.cells.iter().copied())
            .fold(0.0, f32::max);
        let full = metric.full_value(largest);

        let height = lane_height * lanes.len().max(1) as f32 + 20.0;
        let (rect, response) = ui.allocate_exact_size(vec2(width, height), Sense::click_and_drag());
        let painter = ui.painter_at(rect);
        let plot = Rect::from_min_max(
            pos2(rect.left() + LABEL_WIDTH, rect.top()),
            pos2(rect.right(), rect.bottom() - 18.0),
        );
        if lanes.is_empty() {
            painter.text(
                pos2(plot.left() + 8.0, rect.top() + 4.0),
                Align2::LEFT_TOP,
                t("No data in this period"),
                regular(12.5),
                colors(ui.ctx()).ink_soft,
            );
        }
        for (position, lane) in lanes.iter().enumerate() {
            let top = rect.top() + lane_height * position as f32;
            painter
                .with_clip_rect(Rect::from_min_size(
                    pos2(rect.left(), top),
                    vec2(LABEL_WIDTH - 8.0, lane_height),
                ))
                .text(
                    pos2(rect.left(), top + lane_height / 2.0),
                    Align2::LEFT_CENTER,
                    &lane.owner.label,
                    regular(12.5),
                    colors(ui.ctx()).ink,
                );
            let band = Rect::from_min_max(
                pos2(plot.left(), top + 2.0),
                pos2(plot.right(), top + lane_height - 2.0),
            );
            painter.rect_filled(band, CornerRadius::same(2), colors(ui.ctx()).sunken);
            for (column, value) in lane.cells.iter().enumerate() {
                if *value < 0.05 {
                    continue;
                }
                let left = self.edge(band, column);
                painter.rect_filled(
                    Rect::from_min_max(
                        pos2(left, band.top()),
                        pos2(self.edge(band, column + 1), band.bottom()),
                    ),
                    CornerRadius::ZERO,
                    cell_color(*value, full, metric.color(ui.ctx())),
                );
            }
        }
        if enlarged {
            // Space whole-second labels at least a second apart. A single
            // sample has no intervals and gets just the left-hand label.
            let span = range.to_ms.saturating_sub(range.from_ms);
            let intervals = if span == 0 {
                0
            } else {
                range.seconds().clamp(1, 4)
            };
            for i in 0..=intervals {
                let time = range.from_ms + span * i / intervals.max(1);
                painter.text(
                    pos2(range.x(plot, time), plot.bottom() + 3.0),
                    if i == 0 {
                        Align2::LEFT_TOP
                    } else if i == intervals {
                        Align2::RIGHT_TOP
                    } else {
                        Align2::CENTER_TOP
                    },
                    if span < 1000 {
                        lane_time(time)
                    } else {
                        theme::clock(time)
                    },
                    regular(12.0),
                    colors(ui.ctx()).ink_soft,
                );
            }
        } else {
            draw_axis(&painter, plot, plot.bottom() + 3.0, range, live);
        }
        if let Some(cursor) = *cursor {
            let x = range.x(plot, cursor);
            painter.line_segment(
                [pos2(x, plot.top()), pos2(x, plot.bottom())],
                Stroke::new(1.5, colors(ui.ctx()).ink),
            );
        }
        let mut hover_text = None;
        if let Some(pointer) = response.hover_pos()
            && plot.contains(pointer)
        {
            let lane_index = ((pointer.y - rect.top()) / lane_height) as usize;
            if let Some(lane) = lanes.get(lane_index) {
                let column = self.column_at(plot, pointer.x);
                hover_text = Some(self.tooltip(lane, column, enlarged));
            }
        }
        if let Some(pointer) = response.interact_pointer_pos()
            && plot.contains(pointer)
            && (response.dragged() || response.clicked())
        {
            *cursor = Some(self.cursor_time(plot, pointer.x));
        }
        if response.double_clicked() {
            *cursor = None;
        }
        if let Some(text) = hover_text {
            response.on_hover_text_at_pointer(text);
        }
    }
}

/// Maximum gap for grouping identical events into one row.
const BUNDLE_GAP_MS: u64 = 30 * 60_000;
const EVENT_ROW_HEIGHT: f32 = 30.0;

/// One event list row.
enum EventLine {
    Day(String),
    Single(Incident, usize),
    Bundle(Vec<Incident>),
}

/// Group consecutive identical events, newest first, with headings for each day.
fn event_lines(items: &[Incident], bundle: bool, now: u64) -> Vec<EventLine> {
    let mut groups: Vec<Vec<Incident>> = Vec::new();
    for incident in items {
        match groups.last_mut() {
            Some(group)
                if bundle
                    && group[0].title == incident.title
                    && group[0].symptom == incident.symptom
                    && group
                        .last()
                        .is_some_and(|newer| newer.start_ms <= incident.end_ms + BUNDLE_GAP_MS) =>
            {
                group.push(incident.clone());
            }
            _ => groups.push(vec![incident.clone()]),
        }
    }
    let mut lines = Vec::new();
    let mut day = String::new();
    for group in groups {
        let label = theme::day_label(group[0].start_ms, now);
        if label != day {
            lines.push(EventLine::Day(label.clone()));
            day = label;
        }
        if group.len() == 1 {
            lines.push(EventLine::Single(group[0].clone(), 0));
        } else {
            lines.push(EventLine::Bundle(group));
        }
    }
    lines
}

fn incident_matches(incident: &Incident, state: &IncidentState) -> bool {
    if state
        .symptom
        .is_some_and(|symptom| symptom != incident.symptom)
    {
        return false;
    }
    if let Some((from, to)) = state.window
        && (incident.end_ms < from || incident.start_ms > to)
    {
        return false;
    }
    let search = state.search.trim().to_lowercase();
    search.is_empty()
        || crate::investigate::incident_title(incident)
            .to_lowercase()
            .contains(&search)
        || incident.title.to_lowercase().contains(&search)
        || incident
            .consumer
            .as_deref()
            .is_some_and(|consumer| consumer.to_lowercase().contains(&search))
}

fn incidents(app: &mut App, ui: &mut egui::Ui) {
    let palette = *colors(ui.ctx());
    let now = now_ms();
    let mut items: Vec<Incident> = app
        .incidents
        .list
        .iter()
        .rev()
        .filter(|incident| incident_matches(incident, &app.incidents))
        .cloned()
        .collect();
    items.sort_by_key(|incident| std::cmp::Reverse(incident.start_ms));

    ui.horizontal(|ui| {
        kit::section_title(
            ui,
            if app.incidents.window.is_some() {
                "Events in the period"
            } else {
                "Events, last 24 h"
            },
        );
        ui.label(
            RichText::new(tf("{} events", &[&items.len().to_string()]))
                .font(regular(12.5))
                .color(palette.ink_soft),
        );
        if app.incidents.window.is_some() && ui.button(t("Show all of the last 24 h")).clicked() {
            app.back_to_live();
        }
    });
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(icon::SEARCH)
                .font(icons(13.0))
                .color(palette.ink_soft),
        );
        ui.add(
            egui::TextEdit::singleline(&mut app.incidents.search)
                .hint_text(t("Event or process"))
                .desired_width(220.0),
        );
        ui.add_space(8.0);
        for (symptom, name) in [
            (None, "All"),
            (Some(Symptom::Hang), "Hangs"),
            (Some(Symptom::Heat), "Heat load"),
        ] {
            let text = RichText::new(t(name)).font(regular(12.5));
            if ui
                .selectable_label(app.incidents.symptom == symptom, text)
                .clicked()
            {
                app.incidents.symptom = symptom;
            }
        }
        ui.add_space(8.0);
        let mut bundle = !app.incidents.separate;
        if ui
            .checkbox(&mut bundle, t("Bundle repeats"))
            .on_hover_text(t(
                "Combines the same event when it recurs within 30 minutes.",
            ))
            .changed()
        {
            app.incidents.separate = !bundle;
        }
    });
    ui.add_space(4.0);

    if items.is_empty() {
        let text = if !app.incidents.list.is_empty() {
            t("No events match the filter").to_string()
        } else if app.incidents.pending.is_some() {
            t("Reading the recording …").to_string()
        } else {
            tf(
                "None in {} recorded",
                &[&theme::duration(app.incidents.frames_scanned as u64)],
            )
        };
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(icon::CHECK)
                    .font(icons(12.0))
                    .color(palette.good),
            );
            ui.label(
                RichText::new(text)
                    .font(regular(12.5))
                    .color(palette.ink_soft),
            );
        });
        return;
    }

    let lines = event_lines(&items, !app.incidents.separate, now);
    let width = ui.available_width();
    let mut chosen = None;
    let mut toggle = None;
    for line in &lines {
        match line {
            EventLine::Day(label) => {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(label)
                        .font(semibold(12.5))
                        .color(palette.ink_soft),
                );
            }
            EventLine::Single(incident, depth) => {
                let response = event_row(ui, width, incident, *depth, None, &palette);
                if response.clicked() {
                    chosen = Some(incident.clone());
                }
                if let Some(kind) = incident.kind {
                    response.on_hover_text(t(crate::overview::explain(kind)));
                }
            }
            EventLine::Bundle(group) => {
                let key = group[0].start_ms;
                let open = app.incidents.expanded.contains(&key);
                let response = event_row(ui, width, &group[0], 0, Some((group, open)), &palette);
                if response.clicked() {
                    toggle = Some(key);
                }
                if open {
                    for incident in group {
                        let response = event_row(ui, width, incident, 1, None, &palette);
                        if response.clicked() {
                            chosen = Some(incident.clone());
                        }
                    }
                }
            }
        }
    }
    if let Some(key) = toggle
        && !app.incidents.expanded.remove(&key)
    {
        app.incidents.expanded.insert(key);
    }
    if let Some(incident) = chosen {
        open_incident(app, &incident);
    }
}

/// Show time, symbol, event, cause, duration and count. Grouped rows show the time span and an
/// expand arrow.
fn event_row(
    ui: &mut egui::Ui,
    width: f32,
    incident: &Incident,
    depth: usize,
    bundle: Option<(&Vec<Incident>, bool)>,
    palette: &theme::Colors,
) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(vec2(width - 10.0, EVENT_ROW_HEIGHT), Sense::click());
    let title = crate::investigate::incident_title(incident);
    kit::describe(ui, &response, &title);
    let painter = ui.painter_at(rect);
    if response.hovered() {
        painter.rect_filled(rect, 3.0, with_alpha(palette.ink, 10));
    }
    painter.line_segment(
        [
            pos2(rect.left(), rect.top()),
            pos2(rect.right(), rect.top()),
        ],
        Stroke::new(1.0, with_alpha(palette.line, 120)),
    );
    let y = rect.center().y;
    let indent = rect.left() + 8.0 + depth as f32 * 18.0;
    let (start, end) = match bundle {
        Some((group, _)) => (
            group
                .last()
                .map_or(incident.start_ms, |oldest| oldest.start_ms),
            incident.end_ms,
        ),
        None => (incident.start_ms, incident.end_ms),
    };
    if let Some((_, open)) = bundle {
        painter.text(
            pos2(indent, y),
            Align2::LEFT_CENTER,
            if open {
                icon::EXPANDED
            } else {
                icon::COLLAPSED
            },
            icons(9.0),
            palette.ink_soft,
        );
    }
    let time = if bundle.is_some() {
        format!("{}–{}", theme::clock_short(start), theme::clock_short(end))
    } else {
        theme::clock(start)
    };
    painter.text(
        pos2(indent + 16.0, y),
        Align2::LEFT_CENTER,
        time,
        regular(12.5),
        palette.ink_soft,
    );
    let (glyph, color) = crate::investigate::incident_mark(incident, ui.ctx());
    let x = rect.left() + 150.0 + depth as f32 * 18.0;
    painter.text(pos2(x, y), Align2::LEFT_CENTER, glyph, icons(12.0), color);
    painter
        .with_clip_rect(Rect::from_min_max(
            rect.min,
            pos2(rect.left() + width * 0.46 - 8.0, rect.bottom()),
        ))
        .text(
            pos2(x + 22.0, y),
            Align2::LEFT_CENTER,
            title,
            semibold(13.0),
            palette.ink,
        );
    painter
        .with_clip_rect(Rect::from_min_max(
            pos2(rect.left() + width * 0.46, rect.top()),
            pos2(rect.left() + width * 0.70 - 8.0, rect.bottom()),
        ))
        .text(
            pos2(rect.left() + width * 0.46, y),
            Align2::LEFT_CENTER,
            incident.consumer.as_deref().unwrap_or("–"),
            regular(13.0),
            palette.ink_soft,
        );
    // Prioritize count over duration when space is limited.
    if width >= INCIDENT_DURATION_WIDTH {
        painter.text(
            pos2(rect.left() + width * 0.70, y),
            Align2::LEFT_CENTER,
            theme::duration(end.saturating_sub(start).max(1000) / 1000),
            regular(13.0),
            palette.ink_soft,
        );
    }
    if let Some((group, _)) = bundle {
        let badge = Rect::from_center_size(pos2(rect.right() - 24.0, y), vec2(30.0, 20.0));
        painter.rect_filled(badge, 10.0, with_alpha(palette.accent, 40));
        painter.text(
            badge.center(),
            Align2::CENTER_CENTER,
            group.len().to_string(),
            semibold(12.0),
            palette.accent,
        );
    } else {
        painter.text(
            pos2(rect.right() - 8.0, y),
            Align2::RIGHT_CENTER,
            tf(
                "{} ago",
                &[&theme::duration(now_ms().saturating_sub(start) / 1000)],
            ),
            regular(12.0),
            palette.ink_faint,
        );
    }
    response
}

#[cfg(test)]
mod tests {
    use super::{BUCKET_MS, EventLine, buckets, event_lines, receive_remote};
    use crate::app::App;
    use crate::extensions::HistoryRequest;
    use mon_model::{ProcKey, ProcMeta, ProcUsage, SourceId};
    use mon_plugin::protocol::{HistoryAnswer, Minute};

    const PID: ProcKey = ProcKey {
        pid: 812,
        start_time: 4000,
    };

    /// One chunk with a process named `name` and ticks at the given times.
    fn part(boot: u64, name: &str, times: &[u64]) -> HistoryAnswer {
        HistoryAnswer {
            source: 1,
            boot,
            frames: times
                .iter()
                .map(|&time_ms| Frame {
                    time_ms,
                    usage: vec![(PID, ProcUsage::default())],
                    ..Frame::default()
                })
                .collect(),
            metas: vec![ProcMeta {
                key: PID,
                parent: None,
                parent_pid: 0,
                name: name.to_string(),
                session: 0,
                command: None,
                directory: None,
                inherited: Default::default(),
            }],
            ..HistoryAnswer::default()
        }
    }

    fn remote_app() -> (App, SourceId) {
        let mut app = App::for_test();
        app.demo = false;
        let (info, data) = crate::source::demo_remote();
        let remote = info.id;
        app.add_source(info, data);
        app.switch_source(remote);
        (app, remote)
    }

    /// Two machines share PIDs and timestamps, and one reboots during the interval. Show only the
    /// selected boot and its process names in the selected machine's view.
    #[test]
    fn a_remote_period_shows_the_boot_of_the_chosen_time_only_on_that_computer() {
        let (mut app, remote) = remote_app();
        let center = 1_000_000;
        app.incidents.remote_center = Some(center);
        let answer = HistoryRequest::answered(
            remote,
            false,
            center - 300_000,
            vec![
                part(7, "old-daemon", &[center - 290_000, center - 280_000]),
                part(8, "postgres", &[center - 1000, center, center + 1000]),
            ],
            Vec::new(),
        );
        receive_remote(&mut app, answer);
        let review = app.data.review.as_ref().expect("Untersuchung");
        let times: Vec<u64> = review.frames.iter().map(|frame| frame.time_ms).collect();
        assert_eq!(times, vec![center - 1000, center, center + 1000]);
        assert_eq!(review.catalog.get(&PID).unwrap().name, "postgres");
        assert_eq!(app.cursor_ms, Some(center));
        assert!(
            app.status
                .as_ref()
                .is_some_and(|(text, ..)| text.contains("restarted"))
        );

        // The local machine stays live and has no record of this process.
        app.switch_source(SourceId::LOCAL);
        assert!(app.data.review.is_none());
        assert!(app.data.catalog.get(&PID).is_none());
        app.switch_source(remote);
        assert!(app.data.review.is_some());
    }

    #[test]
    fn a_remote_period_without_ticks_says_why_and_shows_nothing() {
        let (mut app, remote) = remote_app();
        app.incidents.remote_center = Some(5000);
        let answer = HistoryRequest::answered(
            remote,
            false,
            0,
            vec![HistoryAnswer {
                source: 1,
                last: true,
                note: "not recorded on this computer".to_string(),
                ..HistoryAnswer::default()
            }],
            vec!["not recorded on this computer".to_string()],
        );
        receive_remote(&mut app, answer);
        assert!(app.data.review.is_none());
        assert!(app.incidents.remote_center.is_none());
        assert!(
            app.status
                .as_ref()
                .is_some_and(|(text, ..)| text.contains("not recorded"))
        );
    }

    /// An empty interval must clear the previous ticks.
    #[test]
    fn an_empty_new_period_does_not_keep_the_previous_recording() {
        let (mut app, remote) = remote_app();
        app.incidents.remote_center = Some(1000);
        let first = vec![part(7, "old-period", &[1000])];
        receive_remote(
            &mut app,
            HistoryRequest::answered(remote, false, 0, first, Vec::new()),
        );
        assert!(app.data.review.is_some());
        app.incidents.remote_center = Some(1_000_000);
        app.incidents.window = Some((900_000, 1_500_000));
        receive_remote(
            &mut app,
            HistoryRequest::answered(
                remote,
                false,
                900_000,
                Vec::new(),
                vec!["nothing recorded in this period".to_string()],
            ),
        );
        assert!(app.data.review.is_none());
        assert!(app.incidents.window.is_none() && app.cursor_ms.is_none());
        assert!(
            app.status
                .as_ref()
                .is_some_and(|(text, ..)| text.contains("nothing recorded"))
        );
    }

    /// Keep the reason for missing data visible alongside partial results and any reboot notice.
    #[test]
    fn a_partial_answer_says_it_is_incomplete_next_to_its_values() {
        let (mut app, remote) = remote_app();
        let minutes = vec![Minute {
            time_ms: 60_000,
            cpu_percent: Some(10.0),
            memory_percent: None,
        }];
        receive_remote(
            &mut app,
            HistoryRequest::answered(
                remote,
                true,
                0,
                vec![HistoryAnswer {
                    source: 1,
                    minutes,
                    ..HistoryAnswer::default()
                }],
                vec!["answer dropped: the app is not keeping up".to_string()],
            ),
        );
        assert_eq!(app.incidents.overview.len(), 1);
        // Keep the note on the overview after the status message disappears.
        assert!(
            app.incidents
                .overview_note
                .as_ref()
                .is_some_and(|note| note.contains("answer dropped"))
        );
        let status = |app: &App| app.status.as_ref().map(|(text, ..)| text.clone());
        assert!(
            status(&app).is_some_and(
                |text| text.starts_with("Incomplete") && text.contains("answer dropped")
            )
        );

        app.incidents.remote_center = Some(1000);
        receive_remote(
            &mut app,
            HistoryRequest::answered(
                remote,
                false,
                0,
                vec![part(7, "a", &[1000]), part(8, "b", &[900_000])],
                vec!["answer cut at 8 MiB".to_string()],
            ),
        );
        let text = status(&app).unwrap();
        assert!(
            text.contains("restarted") && text.contains("answer cut at 8 MiB"),
            "{text}"
        );
        app.status = None;
        let note = app
            .data
            .review
            .as_ref()
            .and_then(|review| review.note.clone());
        assert_eq!(note.as_deref(), Some(text.as_str()));
        // A complete overview clears the note.
        receive_remote(
            &mut app,
            HistoryRequest::answered(remote, true, 0, Vec::new(), Vec::new()),
        );
        assert!(app.incidents.overview_note.is_none());
    }

    /// Preserve missing overview values as gaps.
    #[test]
    fn a_remote_overview_keeps_missing_values_missing() {
        let (mut app, remote) = remote_app();
        let minute = |time_ms, cpu_percent, memory_percent| Minute {
            time_ms,
            cpu_percent,
            memory_percent,
        };
        let answer = HistoryRequest::answered(
            remote,
            true,
            0,
            vec![HistoryAnswer {
                source: 1,
                minutes: vec![
                    minute(120_000, Some(30.0), None),
                    minute(0, Some(10.0), Some(50.0)),
                    minute(60_000, None, Some(40.0)),
                ],
                last: true,
                ..HistoryAnswer::default()
            }],
            Vec::new(),
        );
        receive_remote(&mut app, answer);
        let overview = &app.incidents.overview;
        assert_eq!(overview.len(), 2);
        assert_eq!((overview[0].time_ms, overview[0].memory), (0, Some(50.0)));
        assert_eq!((overview[1].time_ms, overview[1].memory), (120_000, None));
        assert!(overview.iter().all(|bucket| bucket.response_ms.is_none()));
        assert!(app.data.review.is_none());
    }
    use mon_diagnose::{Incident, Symptom};
    use mon_model::Frame;

    fn frame(time_ms: u64, cpu: f32) -> Frame {
        let mut frame = Frame {
            time_ms,
            ..Frame::default()
        };
        frame.system.cpu_percent = cpu;
        frame.system.probes.sched_normal_ms = cpu / 10.0;
        frame
    }

    #[test]
    fn enlarged_lane_axis_keeps_short_recordings_distinct_and_readable() {
        use super::{LaneMetric, TimeRange, build_lanes, lane_time};
        use eframe::egui::{self, Shape};

        let context = egui::Context::default();
        crate::theme::install(&context);
        let start = 120_000;
        for offsets in [
            &[0][..],
            &[0, 250],
            &[0, 1000],
            &[0, 1000, 2000],
            &[0, 1000, 2000, 3000],
            &[0, 15_000, 30_000, 45_000, 60_000],
        ] {
            let times: Vec<_> = offsets.iter().map(|offset| start + offset).collect();
            let mut data = part(1, "sample", &times);
            let mut catalog = mon_collect::catalog::Catalog::default();
            catalog.insert(data.metas.pop().unwrap());
            data.frames[0].usage[0].1.cpu_percent = 10.0;
            let range = TimeRange {
                from_ms: start,
                to_ms: *times.last().unwrap(),
            };
            let chart = build_lanes(&data.frames, &catalog, range, 10, LaneMetric::Cpu);
            let mut output = context.run_ui(egui::RawInput::default(), |ui| {
                ui.set_width(924.0);
                ui.set_height(350.0);
                chart.draw(ui, &mut None, true, false);
            });
            output.textures_delta.clear();
            let mut labels = Vec::new();
            let mut right = 0.0;
            for shape in &output.shapes {
                if let Shape::Text(text) = &shape.shape
                    && text.galley.text().contains(':')
                {
                    assert!(text.pos.x > right);
                    right = text.pos.x + text.galley.size().x;
                    labels.push(text.galley.text());
                }
            }
            assert_eq!(labels, times.into_iter().map(lane_time).collect::<Vec<_>>());
        }
    }

    #[test]
    fn lane_spikes_match_the_drawn_interval_and_tooltip_through_the_right_edge() {
        use super::{LaneMetric, TimeRange, build_lanes};
        use crate::theme::clock;
        use eframe::egui::{Rect, pos2, vec2};

        let range = TimeRange {
            from_ms: 120_000,
            to_ms: 180_000,
        };
        let times: Vec<_> = (0..=60).map(|s| range.from_ms + s * 1000).collect();
        let mut data = part(1, "sample", &times);
        let mut catalog = mon_collect::catalog::Catalog::default();
        catalog.insert(data.metas.pop().unwrap());
        let plot = Rect::from_min_size(pos2(170.0, 0.0), vec2(913.0, 50.0));
        for (second, index, expected) in [(30, 30, 80.0), (60, 59, 40.0)] {
            data.frames[second].usage[0].1.cpu_percent = 80.0;
            let chart = build_lanes(&data.frames, &catalog, range, 60, LaneMetric::Cpu);
            let lane = &chart.lanes[0];
            let x = range.x(plot, times[second]);
            assert_eq!(chart.column_at(plot, x), index);
            assert_eq!(chart.cursor_time(plot, x), times[second]);
            assert_eq!(chart.edge(plot, index), range.x(plot, times[index]));
            assert_eq!(chart.edge(plot, index + 1), range.x(plot, times[index + 1]));
            assert_eq!(lane.cells[index], expected);
            assert_eq!(lane.cells[index - 1], 0.0);
            let tip = chart.tooltip(lane, index, true);
            assert!(tip.contains(&clock(times[second])), "{tip}");
            if second == 60 {
                // Both the 59 s and 60 s samples belong to the final cell.
                assert!(
                    tip.contains(&format!(
                        "{}–{} · Average 40.0 %",
                        clock(times[59]),
                        clock(times[60])
                    )),
                    "{tip}"
                );
            } else {
                assert!(tip.contains("80.0 %"), "{tip}");
                assert_eq!(chart.column_at(plot, x - 0.1), 29);
                assert_eq!(lane.cells[31], 0.0);
            }
            data.frames[second].usage[0].1.cpu_percent = 0.0;
        }
    }

    #[test]
    fn buckets_average_per_minute_and_keep_the_worst_response() {
        let base = 100 * BUCKET_MS;
        let frames = [
            frame(base, 10.0),
            frame(base + 1_000, 30.0),
            frame(base + BUCKET_MS, 50.0),
        ];
        let result = buckets(&frames);
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].time_ms, base);
        assert_eq!(result[0].cpu, 20.0);
        assert_eq!(result[0].response_ms, Some(3.0));
        assert_eq!(result[1].cpu, 50.0);
        assert!(buckets(&[]).is_empty());
    }

    fn incident(start_ms: u64, title: &str) -> Incident {
        Incident {
            symptom: Symptom::Hang,
            start_ms,
            end_ms: start_ms + 5_000,
            title: title.to_string(),
            kind: None,
            consumer: None,
        }
    }

    #[test]
    fn repeats_within_half_an_hour_are_bundled_and_others_stay_apart() {
        let now = 1_800_000_000_000;
        let minute = 60_000;
        // Newest first.
        let items = [
            incident(now - minute, "CPU saturated"),
            incident(now - 10 * minute, "CPU saturated"),
            incident(now - 20 * minute, "Memory low"),
            incident(now - 25 * minute, "CPU saturated"),
        ];
        let rows: Vec<String> = event_lines(&items, true, now)
            .iter()
            .filter_map(|line| match line {
                EventLine::Day(_) => None,
                EventLine::Single(incident, _) => Some(incident.title.clone()),
                EventLine::Bundle(group) => Some(format!("{} x{}", group[0].title, group.len())),
            })
            .collect();
        assert_eq!(rows, ["CPU saturated x2", "Memory low", "CPU saturated"]);
        let separate = event_lines(&items, false, now)
            .iter()
            .filter(|line| !matches!(line, EventLine::Day(_)))
            .count();
        assert_eq!(separate, 4);
    }
}
