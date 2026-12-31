//! Investigate an incident in History, including what happened, what stood out at the selected time
//! and which processes contributed. The selected time applies across pages.

use eframe::egui::{self, Align2, Rect, RichText, Stroke, pos2};
use mon_collect::tree::Node;
use mon_diagnose::{Certainty, Incident, Kind, Symptom};
use mon_model::Frame;
use mon_runtime::now_ms;

use crate::app::App;
use crate::chart_view::Unit;
use crate::charts::{Track, auto_max, track_stack};
use crate::i18n::{self, t, tf};
use crate::kit;
use crate::processes::{Ranking, SortKey, TopColumn, sort_value, top_table};
use crate::theme::{self, colors, icon, icons, regular, semibold, with_alpha};

const LABEL_WIDTH: f32 = 128.0;
const TRACK_HEIGHT: f32 = 56.0;
/// Draw the same thresholds used for analysis as dashed lines.
const DISK_SLOW_MS: f32 = 30.0;
const RESPONSE_LATE_MS: f32 = 25.0;
const STORM_STARTS_PER_S: f32 = 20.0;

/// Choose a ranking for the incident type.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Focus {
    Cpu,
    Memory,
    Disk,
    Gpu,
}

pub fn focus_of(kind: Option<Kind>) -> Focus {
    match kind {
        Some(Kind::MemoryLow | Kind::CommitHigh) => Focus::Memory,
        Some(Kind::DiskBusy) => Focus::Disk,
        Some(Kind::GpuFull | Kind::HeatGpu) => Focus::Gpu,
        _ => Focus::Cpu,
    }
}

pub fn show(app: &mut App, ui: &mut egui::Ui, incident: &Incident) {
    header(app, ui, incident);
    ui.add_space(8.0);
    egui::ScrollArea::vertical()
        .id_salt("investigation")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            summary(ui, incident);
            ui.add_space(12.0);
            kit::section_title(ui, "Course");
            timeline(app, ui, incident);
            ui.add_space(12.0);
            moment(app, ui);
            ui.add_space(12.0);
            consumers(app, ui, incident);
            ui.add_space(12.0);
            crate::history::lanes_with_selector(app, ui);
            ui.add_space(8.0);
        });
}

fn header(app: &mut App, ui: &mut egui::Ui, incident: &Incident) {
    let list = app.incidents.list.clone();
    let position = list
        .iter()
        .position(|item| item.start_ms == incident.start_ms && item.symptom == incident.symptom);
    let previous = position
        .and_then(|index| index.checked_sub(1))
        .and_then(|index| list.get(index))
        .cloned();
    let next = position.and_then(|index| list.get(index + 1)).cloned();
    let total = list.len();
    let mut open = None;
    ui.horizontal(|ui| {
        if kit::icon_button(
            ui,
            icon::BACK,
            "All incidents",
            "Back to the list and to live data (Esc)",
        )
        .clicked()
        {
            app.back_to_live();
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .add_enabled(next.is_some(), egui::Button::new(t("Newer ›")))
                .on_hover_text(t("Next incident"))
                .clicked()
            {
                open = next.clone();
            }
            if ui
                .add_enabled(previous.is_some(), egui::Button::new(t("‹ Older")))
                .on_hover_text(t("Previous incident"))
                .clicked()
            {
                open = previous.clone();
            }
            if let Some(index) = position {
                ui.label(
                    RichText::new(tf(
                        "{} of {}",
                        &[&(index + 1).to_string(), &total.to_string()],
                    ))
                    .font(regular(12.5))
                    .color(colors(ui.ctx()).ink_faint),
                );
            }
        });
    });
    if let Some(incident) = open {
        crate::history::open_incident(app, &incident);
    }
}

pub fn incident_title(incident: &Incident) -> String {
    if incident.title.is_empty() {
        t(match incident.symptom {
            Symptom::Hang => "Hang",
            Symptom::Heat => "Heat load",
        })
        .to_string()
    } else {
        i18n::finding_title(&incident.title)
    }
}

pub fn incident_mark(
    incident: &Incident,
    context: &egui::Context,
) -> (&'static str, egui::Color32) {
    match incident.symptom {
        Symptom::Hang => (icon::WARNING, colors(context).critical),
        Symptom::Heat => (icon::DROP, colors(context).heat),
    }
}

/// Show the event, timing, duration, first contributor and meaning of the finding.
fn summary(ui: &mut egui::Ui, incident: &Incident) {
    let (glyph, color) = incident_mark(incident, ui.ctx());
    egui::Frame::new()
        .fill(colors(ui.ctx()).raised)
        .corner_radius(10)
        .inner_margin(egui::Margin::symmetric(16, 12))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new(glyph).font(icons(17.0)).color(color));
                ui.label(RichText::new(incident_title(incident)).font(semibold(17.0)));
            });
            ui.add_space(4.0);
            let ago = now_ms().saturating_sub(incident.start_ms) / 1000;
            let lasted = incident.end_ms.saturating_sub(incident.start_ms) / 1000;
            let mut facts = vec![
                tf("{} ago", &[&theme::duration(ago)]),
                tf("lasted {}", &[&theme::duration(lasted.max(1))]),
            ];
            if let Some(consumer) = &incident.consumer {
                facts.push(tf("largest consumer {}", &[consumer]));
            }
            ui.label(
                RichText::new(facts.join("  ·  "))
                    .font(regular(13.0))
                    .color(colors(ui.ctx()).ink_soft),
            );
            if let Some(kind) = incident.kind {
                ui.add_space(6.0);
                ui.label(
                    RichText::new(t(crate::overview::explain(kind)))
                        .font(regular(12.5))
                        .color(colors(ui.ctx()).ink_soft),
                );
            }
            ui.add_space(6.0);
            ui.label(
                RichText::new(t(
                    "Click or drag in the course to choose a moment. It also applies on the other pages.",
                ))
                .font(regular(12.0))
                .color(colors(ui.ctx()).ink_faint),
            );
        });
}

fn disk_latency(frame: &Frame) -> f32 {
    frame
        .system
        .worst_disk()
        .map_or(0.0, |disk| disk.latency_ms)
        .max(frame.system.probes.io_ms)
}

/// Plot the metrics that trigger incidents and highlight the incident interval.
fn timeline(app: &mut App, ui: &mut egui::Ui, incident: &Incident) {
    let range = app.range();
    let frames = app.data.source_frames();
    let current = app
        .data
        .index_at(app.cursor_ms)
        .map(|index| frames[index].system.clone());
    let cpu = |frame: &Frame| frame.system.cpu_percent;
    let memory = |frame: &Frame| frame.system.memory_used_percent();
    let response = |frame: &Frame| frame.system.probes.sched_normal_ms;
    let starts = |frame: &Frame| frame.system.process_starts_per_s;
    // Leave a gap for missing data.
    let gpu = |frame: &Frame| {
        frame
            .system
            .main_gpu()
            .and_then(|gpu| gpu.utilization_percent)
            .unwrap_or(f32::NAN)
    };
    let disk_max = auto_max(frames, range, &disk_latency, DISK_SLOW_MS * 2.0);
    let response_max = auto_max(frames, range, &response, RESPONSE_LATE_MS * 2.0);
    let starts_max = auto_max(frames, range, &starts, STORM_STARTS_PER_S * 2.0);
    let value = |text: Option<String>| text.unwrap_or_else(|| "–".to_string());
    let mut tracks = vec![
        Track {
            unit: Unit::Percent,
            title: t("CPU"),
            value_text: value(
                current
                    .as_ref()
                    .map(|system| format!("{:.0} %", system.cpu_percent)),
            ),
            color: colors(ui.ctx()).cpu,
            max: 100.0,
            scale_text: None,
            value: &cpu,
            threshold: None,
        },
        Track {
            unit: Unit::Percent,
            title: t("Memory"),
            value_text: value(
                current
                    .as_ref()
                    .map(|system| format!("{:.0} %", system.memory_used_percent())),
            ),
            color: colors(ui.ctx()).memory,
            max: 100.0,
            scale_text: None,
            value: &memory,
            threshold: None,
        },
        Track {
            unit: Unit::Milliseconds,
            title: t("Disk latency"),
            value_text: value(current.as_ref().map(|system| {
                format!(
                    "{:.0} ms",
                    system
                        .worst_disk()
                        .map_or(0.0, |disk| disk.latency_ms)
                        .max(system.probes.io_ms)
                )
            })),
            color: colors(ui.ctx()).disk,
            max: disk_max,
            scale_text: Some(format!("{disk_max:.0} ms")),
            value: &disk_latency,
            threshold: Some(DISK_SLOW_MS),
        },
        Track {
            unit: Unit::Milliseconds,
            title: t("Response time"),
            value_text: value(
                current
                    .as_ref()
                    .map(|system| format!("{:.0} ms", system.probes.sched_normal_ms)),
            ),
            color: colors(ui.ctx()).ink_soft,
            max: response_max,
            scale_text: Some(format!("{response_max:.0} ms")),
            value: &response,
            threshold: Some(RESPONSE_LATE_MS),
        },
        Track {
            unit: Unit::PerSecond,
            title: t("Process starts"),
            value_text: value(
                current
                    .as_ref()
                    .map(|system| format!("{:.0}/s", system.process_starts_per_s)),
            ),
            color: colors(ui.ctx()).network,
            max: starts_max,
            scale_text: Some(format!("{starts_max:.0}/s")),
            value: &starts,
            threshold: Some(STORM_STARTS_PER_S),
        },
    ];
    if frames.iter().any(|frame| !frame.system.gpus.is_empty()) {
        tracks.push(Track {
            unit: Unit::Percent,
            title: t("GPU"),
            value_text: value(
                current
                    .as_ref()
                    .and_then(|system| system.main_gpu())
                    .and_then(|gpu| gpu.utilization_percent)
                    .map(|load| format!("{load:.0} %")),
            ),
            color: colors(ui.ctx()).heat,
            max: 100.0,
            scale_text: None,
            value: &gpu,
            threshold: None,
        });
    }
    let live = !app.is_frozen() && !app.is_reviewing();
    let input = track_stack(
        ui,
        &tracks,
        frames,
        range,
        app.cursor_ms,
        live,
        LABEL_WIDTH,
        TRACK_HEIGHT,
        Some((
            incident.start_ms,
            incident.end_ms,
            incident_mark(incident, ui.ctx()).1,
        )),
    );
    if let Some(plot) = input.plot {
        let (_, color) = incident_mark(incident, ui.ctx());
        let left = range.x(plot, incident.start_ms.max(range.from_ms));
        let right = range
            .x(plot, incident.end_ms.min(range.to_ms))
            .max(left + 2.0);
        let span = Rect::from_min_max(pos2(left, plot.top()), pos2(right, plot.bottom()));
        let painter = ui.painter_at(plot);
        painter.rect_filled(span, 0.0, with_alpha(color, 22));
        for x in [span.left(), span.right()] {
            painter.line_segment(
                [pos2(x, plot.top()), pos2(x, plot.bottom())],
                Stroke::new(1.0, with_alpha(color, 120)),
            );
        }
        painter.text(
            pos2(span.left() + 4.0, plot.top() + 2.0),
            Align2::LEFT_TOP,
            t("Incident"),
            regular(11.0),
            color,
        );
    }
    if let Some(time) = input.set_cursor {
        app.cursor_ms = Some(time);
    }
}

/// Findings at the selected time with the supporting measurements.
fn moment(app: &mut App, ui: &mut egui::Ui) {
    let ago = app.cursor_ms.map(|cursor| {
        let end = app
            .data
            .source_frames()
            .last()
            .map_or(cursor, |frame| frame.time_ms);
        theme::duration(end.saturating_sub(cursor) / 1000)
    });
    ui.horizontal(|ui| {
        kit::section_title(ui, "At the chosen moment");
        if let Some(ago) = ago {
            ui.label(
                RichText::new(tf("{} before the end of the course", &[&ago]))
                    .font(regular(12.0))
                    .color(colors(ui.ctx()).ink_faint),
            );
        }
    });
    let report = app.data.active_report(app.cursor_ms).clone();
    let findings: Vec<_> = report
        .findings
        .iter()
        .filter(|finding| finding.kind != Kind::EventsLost)
        .collect();
    if findings.is_empty() {
        ui.label(
            RichText::new(t("Nothing notable at this moment"))
                .font(regular(12.5))
                .color(colors(ui.ctx()).ink_faint),
        );
        return;
    }
    for finding in findings {
        let color = match finding.symptom {
            Symptom::Hang => colors(ui.ctx()).critical,
            Symptom::Heat => colors(ui.ctx()).heat,
        };
        egui::Frame::new()
            .fill(colors(ui.ctx()).raised)
            .corner_radius(6)
            .inner_margin(egui::Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(RichText::new(icon::WARNING).font(icons(12.0)).color(color));
                    ui.label(
                        RichText::new(i18n::finding_title(&finding.title)).font(semibold(13.5)),
                    )
                    .on_hover_text(t(crate::overview::explain(finding.kind)));
                    let certainty = match finding.certainty {
                        Certainty::Measured => "measured directly",
                        Certainty::Correlated => "at the same time, likely but not proven",
                    };
                    ui.label(
                        RichText::new(t(certainty))
                            .font(regular(11.5))
                            .color(colors(ui.ctx()).ink_faint),
                    );
                });
                let steps: Vec<String> = finding
                    .chain
                    .iter()
                    .map(|step| format!("{}: {}", t(step.role), i18n::finding_value(step)))
                    .collect();
                ui.label(
                    RichText::new(steps.join("   ·   "))
                        .font(regular(12.5))
                        .color(colors(ui.ctx()).ink),
                );
            });
        ui.add_space(4.0);
    }
}

/// Show which processes used the affected resource at the selected time.
fn consumers(app: &mut App, ui: &mut egui::Ui, incident: &Incident) {
    let focus = focus_of(incident.kind);
    let committed_text = |node: &Node| theme::bytes(node.usage.private_bytes as f64);
    let threads_text = |node: &Node| node.usage.threads.to_string();
    let waiting_text = |node: &Node| node.usage.ready_threads.to_string();
    let cpu_extra = [
        TopColumn {
            title: "Waiting",
            text: &waiting_text,
            marked: false,
        },
        TopColumn {
            title: "Threads",
            text: &threads_text,
            marked: false,
        },
    ];
    let memory_extra = [TopColumn {
        title: "Committed",
        text: &committed_text,
        marked: false,
    }];
    let (title, ranking) = match focus {
        Focus::Cpu => (
            "Top by CPU",
            Ranking {
                value: &|node| node.usage.cpu_percent,
                marked: &[SortKey::Cpu],
                extra: &cpu_extra,
                only_active: true,
                in_scrolling_page: true,
            },
        ),
        Focus::Memory => (
            "Top by memory",
            Ranking {
                value: &|node| sort_value(node, SortKey::Memory),
                marked: &[SortKey::Memory],
                extra: &memory_extra,
                only_active: true,
                in_scrolling_page: true,
            },
        ),
        Focus::Disk => (
            "Top by I/O",
            Ranking {
                value: &|node| node.usage.read_bytes_per_s + node.usage.write_bytes_per_s,
                marked: &[SortKey::Read, SortKey::Write],
                extra: &[],
                only_active: true,
                in_scrolling_page: true,
            },
        ),
        Focus::Gpu => (
            "Top by GPU",
            Ranking {
                value: &|node| node.usage.gpu_percent,
                marked: &[SortKey::Gpu],
                extra: &[],
                only_active: true,
                in_scrolling_page: true,
            },
        ),
    };
    kit::section_title(ui, title);
    top_table(app, ui, &ranking);
}

/// History tracks relevant to the incident.
pub fn lane_metric_for(kind: Option<Kind>) -> crate::history::LaneMetric {
    match focus_of(kind) {
        Focus::Cpu => crate::history::LaneMetric::Cpu,
        Focus::Memory => crate::history::LaneMetric::Memory,
        Focus::Disk => crate::history::LaneMetric::Disk,
        Focus::Gpu => crate::history::LaneMetric::Gpu,
    }
}
