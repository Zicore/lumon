//! Overview of current issues, likely causes and recent events.

use crate::source::Picked;
use eframe::egui::{
    self, Align2, Color32, CornerRadius, Rect, RichText, Sense, Stroke, pos2, vec2,
};
use mon_diagnose::{Certainty, Finding, Kind, Report, Symptom};
use mon_model::{Frame, SystemMetric};
use mon_runtime::now_ms;

use crate::app::{App, Page};
use crate::chart_view::{Plot, Unit};
use crate::charts::{TimeRange, auto_max, draw_axis, draw_series};
use crate::i18n::{self, t, tf};
use crate::kit;
use crate::processes::SortKey;
use crate::theme::{self, bytes, colors, icon, icons, rate, regular, semibold, with_alpha};

const MIN_CARD_HEIGHT: f32 = 190.0;
const MAX_CARD_HEIGHT: f32 = 230.0;
const MIB: f32 = 1024.0 * 1024.0;
/// Reserve space below the tiles for at least five process group rows.
const TABLE_ROOM: f32 = 230.0;
/// Width of scale labels to the left of the chart.
const SCALE_WIDTH: f32 = 54.0;
const REACTION_MAX_MS: f32 = 100.0;
const REACTION_MARK_MS: f32 = 25.0;
/// Minimum disk latency scale to keep noise from looking like a spike.
const DISK_MIN_MAX_MS: f32 = 10.0;
const DISK_QUEUE_WARN: f32 = 2.0;
const PAGING_PRESSURE_PER_S: f32 = 1000.0;
const MEMORY_PRESSURE_PERCENT: f32 = 90.0;
const MAX_CARDS_PER_ROW: usize = 3;
const MIN_CARD_WIDTH: f32 = 250.0;

pub fn show(app: &mut App, ui: &mut egui::Ui) {
    let context = ui.ctx().clone();
    crate::history::refresh_incidents(app, &context);
    let report = app.data.active_report(app.cursor_ms).clone();
    app.page_header(ui, icon::HOME, "Overview");
    ui.add_space(8.0);
    // Scroll below the header as on performance pages so the list remains reachable in small
    // windows.
    egui::ScrollArea::vertical()
        .id_salt("overview_page")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            verdict(app, ui, &report);
            ui.add_space(10.0);
            dashboard(app, ui);
            ui.add_space(10.0);
            top_consumers(app, ui);
        });
}

fn all_clear_path() -> std::path::PathBuf {
    mon_collect::data_dir().join("all-clear-hidden.txt")
}

/// Was “All clear” previously hidden?
pub fn all_clear_hidden_saved() -> bool {
    !cfg!(test) && all_clear_path().exists()
}

/// Set “All clear” visibility and remember it across launches.
pub fn set_all_clear_hidden(app: &mut App, hidden: bool) {
    app.all_clear_dismissed = hidden;
    if app.demo || cfg!(test) {
        return;
    }
    let _ = if hidden {
        std::fs::write(all_clear_path(), "hidden")
    } else {
        std::fs::remove_file(all_clear_path())
    };
}

/// Cards need room for the label and value side by side.
fn cards_per_row(width: f32) -> usize {
    ((width / MIN_CARD_WIDTH).floor() as usize).clamp(1, MAX_CARDS_PER_ROW)
}

fn finding_color(finding: &Finding, context: &egui::Context) -> Color32 {
    match finding.symptom {
        Symptom::Hang => colors(context).critical,
        Symptom::Heat => colors(context).warning,
    }
}

fn finding_glyph(kind: Kind) -> &'static str {
    match kind {
        Kind::CpuSaturated | Kind::HeatCpu | Kind::Throttled | Kind::KernelLoad => icon::CPU,
        Kind::MemoryLow | Kind::CommitHigh => icon::MEMORY,
        Kind::DiskBusy => icon::DISK,
        Kind::GpuFull | Kind::HeatGpu => icon::GPU,
        Kind::ProcessStorm => icon::BOLT,
        Kind::WindowHung | Kind::EventsLost | Kind::Unknown => icon::WARNING,
    }
}

fn verdict(app: &mut App, ui: &mut egui::Ui, report: &Report) {
    let width = ui.available_width();
    let findings: Vec<&Finding> = report
        .findings
        .iter()
        .filter(|finding| finding.kind != Kind::EventsLost)
        .collect();

    if findings.is_empty() {
        let waiting = app.data.frames.is_empty() && !app.is_reviewing();
        if app.all_clear_dismissed && !waiting {
            return;
        }
        let (rect, response) = ui.allocate_exact_size(vec2(width, 44.0), Sense::click());
        let painter = ui.painter_at(rect);
        let (glyph, color, text) = if waiting {
            (
                icon::REFRESH,
                colors(ui.ctx()).ink_faint,
                t("Starting capture"),
            )
        } else {
            (icon::CHECK, colors(ui.ctx()).good, t("All clear"))
        };
        painter.rect_filled(rect, CornerRadius::same(8), with_alpha(color, 26));
        painter.rect_stroke(
            rect,
            CornerRadius::same(8),
            Stroke::new(1.0, with_alpha(color, 70)),
            egui::StrokeKind::Inside,
        );
        painter.text(
            pos2(rect.left() + 14.0, rect.center().y),
            Align2::LEFT_CENTER,
            glyph,
            icons(15.0),
            color,
        );
        painter.text(
            pos2(rect.left() + 38.0, rect.center().y),
            Align2::LEFT_CENTER,
            text,
            semibold(15.0),
            colors(ui.ctx()).ink,
        );
        if !waiting {
            let summary = app.incidents.list.last().map_or_else(
                || t("No incidents in the last 24 h").to_string(),
                |incident| {
                    let ago = now_ms().saturating_sub(incident.end_ms) / 1000;
                    tf("Last incident {} ago  ›", &[&theme::duration(ago)])
                },
            );
            let close = ui.put(
                Rect::from_center_size(
                    pos2(rect.right() - 22.0, rect.center().y),
                    vec2(26.0, 26.0),
                ),
                |ui: &mut egui::Ui| kit::glyph_button(ui, icon::CLOSE, "Dismiss"),
            );
            if close.clicked() {
                set_all_clear_hidden(app, true);
            }
            painter.text(
                pos2(rect.right() - 44.0, rect.center().y),
                Align2::RIGHT_CENTER,
                summary,
                regular(12.5),
                colors(ui.ctx()).ink_soft,
            );
            if response.clicked() && !close.clicked() && !app.incidents.list.is_empty() {
                app.open(Page::History);
            }
        }
        return;
    }

    // Show the most important findings first and keep the rest one click away.
    let per_row = cards_per_row(width);
    let shown = if app.show_all_findings {
        findings.len()
    } else {
        findings.len().min(per_row)
    };
    let gap = 8.0;
    let columns = per_row as f32;
    let cell = (width - gap * (columns - 1.0)) / columns;
    // Size cards to the longest finding so every step remains visible.
    let steps = findings
        .iter()
        .take(shown)
        .map(|finding| finding.chain.len())
        .max()
        .unwrap_or(0)
        .max(3);
    let height = 104.0 + (steps - 3) as f32 * 19.0;
    let rows = shown.div_ceil(per_row);
    let (area, _) = ui.allocate_exact_size(
        vec2(width, rows as f32 * height + (rows as f32 - 1.0) * gap),
        Sense::hover(),
    );
    let mut pick: Option<Picked> = None;
    let mut page: Option<Page> = None;
    for (position, finding) in findings.iter().take(shown).enumerate() {
        let rect = Rect::from_min_size(
            pos2(
                area.left() + (cell + gap) * (position % per_row) as f32,
                area.top() + (height + gap) * (position / per_row) as f32,
            ),
            vec2(cell, height),
        );
        let owner = finding.consumers.first().map(|consumer| consumer.owner.key);
        let node = owner.and_then(|owner_key| {
            app.data
                .active_tree(app.cursor_ms)
                .iter()
                .find(|node| {
                    node.key == owner_key
                        || node.members.contains(&owner_key)
                        || (owner_key == mon_collect::tree::SYSTEM_OWNER
                            && node.kind == mon_collect::tree::NodeKind::System)
                })
                .map(|node| app.data.pick(node))
        });
        let response = ui.interact(
            rect,
            ui.scope_id().with(("finding", position)),
            Sense::click(),
        );
        let painter = ui.painter_at(rect);
        painter.rect_filled(
            rect,
            CornerRadius::same(4),
            if response.hovered() {
                colors(ui.ctx()).raised_more
            } else {
                colors(ui.ctx()).raised
            },
        );
        let color = finding_color(finding, ui.ctx());
        painter.rect_filled(
            Rect::from_min_max(rect.min, pos2(rect.left() + 3.0, rect.bottom())),
            CornerRadius::same(1),
            color,
        );
        painter.text(
            pos2(rect.left() + 14.0, rect.top() + 17.0),
            Align2::LEFT_CENTER,
            finding_glyph(finding.kind),
            icons(14.0),
            color,
        );
        painter
            .with_clip_rect(Rect::from_min_max(
                rect.min,
                pos2(rect.right() - 60.0, rect.bottom()),
            ))
            .text(
                pos2(rect.left() + 36.0, rect.top() + 17.0),
                Align2::LEFT_CENTER,
                i18n::finding_title(&finding.title),
                semibold(14.0),
                colors(ui.ctx()).ink,
            );
        if finding.since_seconds > 0 {
            painter.text(
                pos2(rect.right() - 12.0, rect.top() + 17.0),
                Align2::RIGHT_CENTER,
                theme::duration(u64::from(finding.since_seconds)),
                regular(11.5),
                colors(ui.ctx()).ink_soft,
            );
        }
        let clip = painter.with_clip_rect(rect.shrink(4.0));
        for (row, step) in finding.chain.iter().enumerate() {
            let y = rect.top() + 43.0 + row as f32 * 19.0;
            // Shorten the label first to preserve the value.
            let value = clip.text(
                pos2(rect.right() - 12.0, y),
                Align2::RIGHT_CENTER,
                i18n::finding_value(step),
                regular(12.5),
                colors(ui.ctx()).ink,
            );
            clip.with_clip_rect(Rect::from_min_max(
                rect.min,
                pos2(value.left() - 8.0, rect.bottom()),
            ))
            .text(
                pos2(rect.left() + 14.0, y),
                Align2::LEFT_CENTER,
                t(step.role),
                regular(11.5),
                colors(ui.ctx()).ink_faint,
            );
        }
        let tip = match (&node, finding.certainty) {
            (Some(_), Certainty::Correlated) => {
                "Click to inspect. Largest consumer at the same time: a likely cause, not proof."
            }
            (Some(_), Certainty::Measured) => "Click to inspect. Measured directly.",
            (None, _) => "Click to open the resource.",
        };
        kit::describe(ui, &response, &i18n::finding_title(&finding.title));
        let clicked = response.clicked();
        response.on_hover_text(format!("{}\n\n{}", t(explain(finding.kind)), t(tip)));
        if clicked {
            if let Some(node) = node {
                pick = Some(node);
            } else {
                page = page_for(finding.kind);
            }
        }
    }
    ui.horizontal(|ui| {
        if findings.len() > per_row {
            let hidden = findings.len() - per_row;
            let text = if app.show_all_findings {
                t("Show fewer").to_string()
            } else {
                tf("+{} more", &[&hidden.to_string()])
            };
            let toggle = ui.add(
                egui::Label::new(
                    RichText::new(text)
                        .font(regular(12.0))
                        .color(colors(ui.ctx()).ink_soft),
                )
                .sense(Sense::click()),
            );
            if toggle.clicked() {
                app.show_all_findings = !app.show_all_findings;
            }
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if kit::glyph_button(ui, icon::COPY, "Copy report").clicked() {
                ui.ctx().copy_text(report.to_text());
                app.set_status(t("Report copied").to_string(), true);
            }
        });
    });
    if let Some(node) = pick {
        app.select(node);
    }
    if let Some(page) = page {
        app.open(page);
    }
}

/// Explain the finding and its trigger threshold.
pub fn explain(kind: Kind) -> &'static str {
    match kind {
        Kind::CpuSaturated => {
            "The processor was 85 % busy or more over the last seconds. Programs wait for computing time and react late. Not attributed is CPU time that no measured process explains, such as processes that started and ended between two measurements; a process storm at the same time is only a hint where it may come from, and its most frequent starter counts only the starts Lumon saw as processes."
        }
        Kind::MemoryLow => {
            "Only 5 % of RAM or less is free, or less than 15 % while Windows reads a lot back from the page file. Programs slow down because their data is swapped out."
        }
        Kind::CommitHigh => {
            "Programs have reserved 90 % or more of what RAM and page file can hold. At the limit, programs fail to get memory and may crash."
        }
        Kind::DiskBusy => {
            "An access on this drive takes 30 ms or more on average, or the app's small test read takes 100 ms or more. Programs waiting for the drive stall."
        }
        Kind::KernelLoad => {
            "Drivers and hardware interrupts take 15 % of the CPU or more, or high-priority threads start late although the CPU is not full. Usually a driver or device is the cause."
        }
        Kind::ProcessStorm => {
            "20 or more new processes start per second. Every start costs CPU and disk time. Often a script, build or updater starting programs in a loop; listed are who starts them and the most frequent program."
        }
        Kind::WindowHung => {
            "The window in front has stopped handling input; Windows marks it as not responding. Listed is what it waits for, if known."
        }
        Kind::GpuFull => {
            "Graphics load and video memory are both at 95 % or more. Games and video stutter, other programs drawing with the GPU slow down."
        }
        Kind::HeatCpu => {
            "The CPU averaged 40 % load or more over the last two minutes, or is at 85 °C or more. That is what makes fans loud; listed is who causes the load."
        }
        Kind::HeatGpu => "The graphics card is at 80 °C or more, or its fan runs at 60 % or more.",
        Kind::Throttled => {
            "The processor runs below 95 % of its rated performance, usually because of heat or a power limit."
        }
        Kind::EventsLost => {
            "Windows dropped some process events, so counts of started processes can be too low."
        }
        Kind::Unknown => {
            "The system reacts late (timer, test read or taskbar answer slowly), but no resource is clearly overloaded."
        }
    }
}

fn page_for(kind: Kind) -> Option<Page> {
    match kind {
        Kind::CpuSaturated
        | Kind::KernelLoad
        | Kind::ProcessStorm
        | Kind::HeatCpu
        | Kind::Throttled => Some(Page::Cpu),
        Kind::MemoryLow | Kind::CommitHigh => Some(Page::Memory),
        Kind::DiskBusy => Some(Page::Disks),
        Kind::GpuFull | Kind::HeatGpu => Some(Page::Gpu),
        Kind::WindowHung | Kind::EventsLost | Kind::Unknown => None,
    }
}

/// Overview tile with a prominent value, interpretation and chart with axes.
struct Card<'a> {
    page: Page,
    glyph: &'static str,
    title: &'static str,
    color: Color32,
    value: String,
    detail: String,
    /// Header status icon with a tooltip. `true` indicates a warning.
    badge: Option<(String, bool)>,
    /// Fraction shown in a thin bar below the explanation, such as memory in use.
    bar: Option<f32>,
    unit: Unit,
    series: &'a dyn Fn(&Frame) -> f32,
    max: f32,
    scale: &'a dyn Fn(f32) -> String,
    /// Dashed line marking the threshold for unusual values.
    threshold: Option<f32>,
    /// Header tooltip for titles that need clarification.
    hint: Option<&'static str>,
}

fn percent_scale(value: f32) -> String {
    format!("{value:.0} %")
}

fn ms_scale(value: f32) -> String {
    if value < 10.0 && value.fract() != 0.0 {
        format!("{} ms", i18n::decimal(value, 1))
    } else {
        format!("{value:.0} ms")
    }
}

/// Use three columns in wide windows, two or one as space shrinks.
fn dashboard_columns(width: f32) -> usize {
    if width >= 900.0 {
        3
    } else if width >= 560.0 {
        2
    } else {
        1
    }
}

fn dashboard(app: &mut App, ui: &mut egui::Ui) {
    let width = ui.available_width();
    let range: TimeRange = app.range();
    let index = app.data.index_at(app.cursor_ms);
    let frames: &[Frame] = app.data.source_frames();
    let at: Option<SystemMetric> = index.map(|index| frames[index].system.clone());

    let cpu = |frame: &Frame| frame.system.cpu_percent;
    let memory = |frame: &Frame| {
        crate::devices::Metric::Memory
            .value(frame)
            .unwrap_or(f32::NAN)
    };
    let disk_latency = |frame: &Frame| {
        frame
            .system
            .worst_disk()
            .map_or(0.0, |disk| disk.latency_ms)
            .max(frame.system.probes.io_ms)
    };
    let network = |frame: &Frame| frame.system.net_down_per_s + frame.system.net_up_per_s;
    let gpu = |frame: &Frame| {
        frame
            .system
            .main_gpu()
            .and_then(|gpu| gpu.utilization_percent)
            .unwrap_or(f32::NAN)
    };
    let reaction = |frame: &Frame| frame.system.probes.sched_normal_ms;
    let rate_scale = |value: f32| {
        if value < 1.0 {
            "0 B/s".to_string()
        } else {
            rate(value)
        }
    };

    let disk_max = auto_max(frames, range, &disk_latency, DISK_MIN_MAX_MS);
    // Round in MiB for readable scale labels such as 2 MB/s.
    let network_max = auto_max(frames, range, &|frame| network(frame) / MIB, 1.0) * MIB;
    let missing = || "–".to_string();

    let mut cards = vec![
        Card {
            page: Page::Cpu,
            glyph: icon::CPU,
            title: "CPU",
            color: colors(ui.ctx()).cpu,
            value: at
                .as_ref()
                .map_or_else(missing, |system| format!("{:.0} %", system.cpu_percent)),
            detail: at.as_ref().map_or_else(String::new, |system| {
                let mut parts = vec![i18n::ghz(system.cpu_mhz)];
                if let Some(sensors) = &system.sensors {
                    if let Some(power) = sensors.cpu_power_w {
                        parts.push(format!("{power:.0} W"));
                    }
                    if let Some(temperature) = sensors.cpu_c {
                        parts.push(format!("{temperature:.0} °C"));
                    }
                }
                parts.join(" · ")
            }),
            badge: None,
            bar: None,
            unit: Unit::Percent,
            series: &cpu,
            max: 100.0,
            scale: &percent_scale,
            threshold: None,
            hint: None,
        },
        Card {
            page: Page::Memory,
            glyph: icon::MEMORY,
            title: "Memory",
            color: colors(ui.ctx()).memory,
            value: at.as_ref().map_or_else(missing, |system| {
                format!("{:.0} %", system.memory_used_percent())
            }),
            detail: at.as_ref().map_or_else(String::new, |system| {
                format!(
                    "{} / {}",
                    bytes(
                        system
                            .memory_total_bytes
                            .saturating_sub(system.memory_available_bytes)
                            as f64
                    ),
                    bytes(system.memory_total_bytes as f64)
                )
            }),
            badge: at.as_ref().map(|system| {
                let pressure = system.pages_in_per_s >= PAGING_PRESSURE_PER_S
                    || system.memory_used_percent() >= MEMORY_PRESSURE_PERCENT;
                if pressure {
                    (t("Memory pressure").to_string(), true)
                } else {
                    (t("No memory pressure").to_string(), false)
                }
            }),
            bar: at
                .as_ref()
                .map(|system| system.memory_used_percent() / 100.0),
            unit: Unit::Percent,
            series: &memory,
            max: 100.0,
            scale: &percent_scale,
            threshold: None,
            hint: None,
        },
        Card {
            page: Page::Disks,
            glyph: icon::DISK,
            title: "Disks",
            color: colors(ui.ctx()).disk,
            value: at.as_ref().map_or_else(missing, |system| {
                ms_scale(
                    system
                        .worst_disk()
                        .map_or(0.0, |disk| disk.latency_ms)
                        .max(system.probes.io_ms),
                )
            }),
            detail: at.as_ref().map_or_else(String::new, |system| {
                let total: f32 = system
                    .disks
                    .iter()
                    .map(|disk| disk.read_per_s + disk.write_per_s)
                    .sum();
                tf("I/O latency · {}", &[&rate(total)])
            }),
            badge: at.as_ref().map(|system| {
                let queue = system.worst_disk().map_or(0.0, |disk| disk.queue);
                if queue >= DISK_QUEUE_WARN {
                    (tf("Queue {}", &[&format!("{queue:.0}")]), true)
                } else {
                    (t("No queue").to_string(), false)
                }
            }),
            bar: None,
            unit: Unit::Milliseconds,
            series: &disk_latency,
            max: disk_max,
            scale: &ms_scale,
            threshold: None,
            hint: Some(
                "Average time a read or write takes on the slowest drive, or a small test read by the app if that takes longer.",
            ),
        },
        Card {
            page: Page::Network,
            glyph: icon::NETWORK,
            title: "Network",
            color: colors(ui.ctx()).network,
            value: at.as_ref().map_or_else(missing, |system| {
                rate(system.net_down_per_s + system.net_up_per_s)
            }),
            detail: at.as_ref().map_or_else(String::new, |system| {
                format!(
                    "↓ {}   ↑ {}",
                    rate(system.net_down_per_s),
                    rate(system.net_up_per_s)
                )
            }),
            badge: None,
            bar: None,
            unit: Unit::Rate,
            series: &network,
            max: network_max,
            scale: &rate_scale,
            threshold: None,
            hint: None,
        },
    ];
    // Show the primary GPU here and all adapters on the performance page.
    if let Some(info) = at.as_ref().and_then(|system| system.main_gpu()) {
        cards.push(Card {
            page: Page::Gpu,
            glyph: icon::GPU,
            title: "GPU",
            color: colors(ui.ctx()).heat,
            value: info
                .utilization_percent
                .map_or_else(|| "–".to_string(), |load| format!("{load:.0} %")),
            // Omit missing measurements to distinguish them from zero.
            detail: [
                info.temperature_c.map(|celsius| format!("{celsius:.0} °C")),
                info.memory_used_bytes
                    .map(|used| format!("{} VRAM", bytes(used as f64))),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · "),
            badge: None,
            bar: None,
            unit: Unit::Percent,
            series: &gpu,
            max: 100.0,
            scale: &percent_scale,
            threshold: None,
            hint: None,
        });
    }
    // Only show response time when measured. Linux provides no reading.
    let measures_response = app.source().capabilities.response_time;
    cards.extend(measures_response.then(|| Card {
        page: Page::Cpu,
        glyph: icon::HISTORY,
        title: "Response time",
        color: colors(ui.ctx()).ink_soft,
        value: at
            .as_ref()
            .map_or_else(missing, |system| ms_scale(system.probes.sched_normal_ms)),
        detail: t("Scheduler delay").to_string(),
        badge: None,
        bar: None,
        unit: Unit::Milliseconds,
        series: &reaction,
        max: REACTION_MAX_MS,
        scale: &ms_scale,
        threshold: Some(REACTION_MARK_MS),
        hint: Some(
            "How late a thread at normal priority starts when it is due. Checked every 50 ms, the worst value per second is shown. Above 25 ms (dashed line) input and windows start to lag.",
        ),
    }));

    let per_row = dashboard_columns(width);
    let rows = cards.len().div_ceil(per_row);
    let gap = 12.0;
    let cell = (width - gap * (per_row as f32 - 1.0)) / per_row as f32;
    // Shorten the tiles in small windows to keep process groups visible.
    let height = ((ui.available_height() - TABLE_ROOM - gap * (rows as f32 - 1.0)) / rows as f32)
        .clamp(MIN_CARD_HEIGHT, MAX_CARD_HEIGHT);
    let mut open = None;
    let mut cursor = None;
    for row in cards.chunks(per_row) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for card in row {
                let (rect, response) =
                    ui.allocate_exact_size(vec2(cell, height), Sense::click_and_drag());
                let on_header = response
                    .hover_pos()
                    .is_some_and(|pointer| pointer.y < rect.top() + 40.0);
                let on_status = response
                    .hover_pos()
                    .is_some_and(|pointer| status_rect(rect).contains(pointer));
                let response = if let Some((text, _)) = card.badge.as_ref().filter(|_| on_status) {
                    response.on_hover_text(text)
                } else if let Some(hint) = card.hint.filter(|_| on_header) {
                    response.on_hover_text(t(hint))
                } else {
                    response
                };
                if let Some(action) = draw_card(app, ui, &response, rect, card, range) {
                    match action {
                        CardAction::Open(page) => open = Some(page),
                        CardAction::Cursor(time) => cursor = Some(time),
                    }
                }
            }
        });
        ui.add_space(gap);
    }
    if let Some(time) = cursor {
        app.cursor_ms = time;
    }
    if let Some(page) = open {
        app.open(page);
    }
}

enum CardAction {
    Open(Page),
    /// Select a time. `None` returns to live data.
    Cursor(Option<u64>),
}

fn status_rect(card: Rect) -> Rect {
    Rect::from_center_size(
        pos2(card.right() - 74.0, card.top() + 21.0),
        vec2(24.0, 24.0),
    )
}

fn draw_card(
    app: &App,
    ui: &egui::Ui,
    response: &egui::Response,
    rect: Rect,
    card: &Card,
    range: TimeRange,
) -> Option<CardAction> {
    let frames = app.data.source_frames();
    let live = !app.is_frozen() && !app.is_reviewing();
    let cursor_ms = app.cursor_ms;
    let painter = ui.painter_at(rect);
    let header = Rect::from_min_max(rect.min, pos2(rect.right(), rect.top() + 40.0));
    let pointer = response.hover_pos();
    let on_header = pointer.is_some_and(|pointer| header.contains(pointer));
    painter.rect_filled(rect, 10.0, colors(ui.ctx()).raised);
    painter.rect_stroke(
        rect,
        10.0,
        Stroke::new(
            1.0,
            if on_header {
                with_alpha(card.color, 140)
            } else {
                colors(ui.ctx()).line
            },
        ),
        egui::StrokeKind::Inside,
    );
    let left = rect.left() + 16.0;
    painter.text(
        pos2(left, rect.top() + 21.0),
        Align2::LEFT_CENTER,
        card.glyph,
        icons(17.0),
        card.color,
    );
    let title_right = if let Some((_, warn)) = &card.badge {
        let status = status_rect(rect);
        let color = if *warn {
            colors(ui.ctx()).warning
        } else {
            colors(ui.ctx()).good
        };
        painter.rect_filled(status, 6.0, with_alpha(color, 24));
        painter.text(
            status.center(),
            Align2::CENTER_CENTER,
            if *warn { icon::WARNING } else { icon::CHECK },
            icons(14.0),
            color,
        );
        status.left() - 8.0
    } else {
        rect.right() - 60.0
    };
    painter
        .with_clip_rect(Rect::from_min_max(
            header.min,
            pos2(title_right, header.bottom()),
        ))
        .text(
            pos2(left + 28.0, rect.top() + 21.0),
            Align2::LEFT_CENTER,
            t(card.title),
            semibold(15.0),
            colors(ui.ctx()).ink,
        );
    painter.text(
        pos2(rect.right() - 16.0, rect.top() + 21.0),
        Align2::RIGHT_CENTER,
        icon::COLLAPSED,
        icons(10.0),
        if on_header {
            colors(ui.ctx()).ink
        } else {
            colors(ui.ctx()).ink_soft
        },
    );

    let bounds = Rect::from_min_max(
        pos2(rect.left(), rect.top() + 9.0),
        pos2(rect.right() - 35.0, rect.bottom()),
    );
    if kit::expand_button(ui, bounds, t(card.title)) {
        let mut detail = Plot::frames(frames, range, card.series, card.color, card.unit, card.max);
        detail.threshold = card.threshold;
        detail.open(ui, t(card.title), cursor_ms);
    }

    // Separate the value and explanation with a divider, leaving the full width for readings.
    let value_top = rect.top() + 44.0;
    let value = painter.text(
        pos2(left, value_top),
        Align2::LEFT_TOP,
        &card.value,
        semibold(28.0),
        card.color,
    );
    let divider = value.right() + 14.0;
    painter.line_segment(
        [
            pos2(divider, value_top + 4.0),
            pos2(divider, value_top + 32.0),
        ],
        Stroke::new(1.0, colors(ui.ctx()).line),
    );
    let detail_right = rect.right() - 16.0;
    let detail_clip = painter.with_clip_rect(Rect::from_min_max(
        pos2(divider + 12.0, value_top),
        pos2(detail_right, value_top + 40.0),
    ));
    detail_clip.text(
        pos2(divider + 14.0, value_top + 6.0),
        Align2::LEFT_TOP,
        &card.detail,
        regular(13.0),
        colors(ui.ctx()).ink_soft,
    );
    if let Some(share) = card.bar {
        let track = Rect::from_min_max(
            pos2(divider + 14.0, value_top + 27.0),
            pos2(detail_right.min(divider + 14.0 + 180.0), value_top + 32.0),
        );
        if track.width() > 20.0 {
            painter.rect_filled(track, 3.0, colors(ui.ctx()).sunken);
            let filled = Rect::from_min_max(
                track.min,
                pos2(
                    track.left() + track.width() * share.clamp(0.0, 1.0),
                    track.bottom(),
                ),
            );
            painter.rect_filled(filled, 3.0, card.color);
            if kit::expand_button(ui, track.expand2(vec2(0.0, 6.5)), t("In use")) {
                crate::chart_view::bars(
                    ui,
                    app,
                    t(card.title),
                    vec![(t("In use").into(), card.detail.clone(), share, card.color)],
                );
            }
        }
    }

    // Chart with a scale on the left and a time axis below.
    let plot = Rect::from_min_max(
        pos2(left + SCALE_WIDTH, value_top + 50.0),
        pos2(rect.right() - 16.0, rect.bottom() - 26.0),
    );
    if plot.height() < 30.0 || plot.width() < 60.0 {
        return None;
    }
    for step in 0..=4 {
        let share = step as f32 / 4.0;
        let y = plot.bottom() - plot.height() * share;
        painter.line_segment(
            [pos2(plot.left(), y), pos2(plot.right(), y)],
            Stroke::new(
                1.0,
                with_alpha(colors(ui.ctx()).ink, if step == 0 { 40 } else { 14 }),
            ),
        );
        painter.text(
            pos2(plot.left() - 6.0, y),
            Align2::RIGHT_CENTER,
            (card.scale)(card.max * share),
            regular(10.5),
            colors(ui.ctx()).ink_faint,
        );
    }
    for step in 1..6 {
        let x = plot.left() + plot.width() * step as f32 / 6.0;
        painter.line_segment(
            [pos2(x, plot.top()), pos2(x, plot.bottom())],
            Stroke::new(1.0, with_alpha(colors(ui.ctx()).ink, 10)),
        );
    }
    if let Some(threshold) = card.threshold.filter(|value| *value < card.max) {
        let y = plot.bottom() - plot.height() * threshold / card.max;
        painter.add(egui::Shape::dashed_line(
            &[pos2(plot.left(), y), pos2(plot.right(), y)],
            Stroke::new(1.0, with_alpha(colors(ui.ctx()).warning, 150)),
            5.0,
            4.0,
        ));
    }
    draw_series(
        &painter,
        plot,
        frames,
        range,
        card.series,
        card.max,
        card.color,
    );
    draw_axis(&painter, plot, plot.bottom() + 5.0, range, live);
    if let Some(time) = cursor_ms.filter(|time| *time >= range.from_ms && *time <= range.to_ms) {
        let x = range.x(plot, time);
        painter.line_segment(
            [pos2(x, plot.top()), pos2(x, plot.bottom())],
            Stroke::new(1.5, colors(ui.ctx()).ink),
        );
    }
    if let Some(pointer) = pointer.filter(|pointer| plot.contains(*pointer)) {
        painter.line_segment(
            [pos2(pointer.x, plot.top()), pos2(pointer.x, plot.bottom())],
            Stroke::new(1.0, with_alpha(colors(ui.ctx()).ink, 70)),
        );
        let time = range.time(plot, pointer.x);
        let value = frames
            .partition_point(|frame| frame.time_ms <= time)
            .checked_sub(1)
            .and_then(|index| frames.get(index))
            .filter(|frame| time.saturating_sub(frame.time_ms) <= 4000)
            .map(|frame| (card.series)(frame))
            .filter(|value| value.is_finite());
        if let Some(value) = value {
            response
                .clone()
                .on_hover_text_at_pointer((card.scale)(value));
        }
    }
    kit::describe(
        ui,
        response,
        &format!(
            "{}: {} {}{}",
            t(card.title),
            card.value,
            card.detail,
            card.badge
                .as_ref()
                .map_or_else(String::new, |(text, _)| format!(". {text}")),
        ),
    );

    if response.double_clicked() {
        return Some(CardAction::Cursor(None));
    }
    if let Some(pointer) = response.interact_pointer_pos() {
        if header.contains(pointer) && response.clicked() {
            return Some(CardAction::Open(card.page));
        }
        if plot.contains(pointer) && (response.clicked() || response.dragged()) {
            return Some(CardAction::Cursor(Some(range.time(plot, pointer.x))));
        }
    }
    None
}

/// Process groups in a separate tile below the charts.
fn top_consumers(app: &mut App, ui: &mut egui::Ui) {
    egui::Frame::new()
        .fill(colors(ui.ctx()).raised)
        .stroke(Stroke::new(1.0, colors(ui.ctx()).line))
        .corner_radius(10)
        .inner_margin(egui::Margin::symmetric(14, 12))
        .show(ui, |ui| {
            ui.set_min_width((ui.available_width() - 1.0).max(0.0));
            consumer_list(app, ui);
        });
}

fn consumer_list(app: &mut App, ui: &mut egui::Ui) {
    ui.horizontal(|ui| {
        kit::section_title(ui, "Top consumers");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let all = ui.add(
                egui::Label::new(
                    RichText::new(t("All processes ›"))
                        .font(regular(12.0))
                        .color(colors(ui.ctx()).ink_soft),
                )
                .sense(Sense::click()),
            );
            if all.clicked() {
                app.open(Page::Processes);
            }
        });
    });
    crate::processes::top_table(
        app,
        ui,
        &crate::processes::Ranking {
            value: &|node| node.usage.cpu_percent,
            marked: &[SortKey::Cpu],
            extra: &[],
            only_active: false,
            in_scrolling_page: true,
        },
    );
}
