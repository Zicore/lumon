//! Machine overview with separate measurements for each source.

use std::time::{Duration, Instant};

use eframe::egui::{self, RichText, Sense, Stroke};
use mon_model::SourceId;

use crate::app::{App, Page};
use crate::i18n::{t, tf};
use crate::theme::{self, colors, icon, regular, semibold, with_alpha};

const STALE_AFTER: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Live,
    Waiting,
    Stale,
    Offline,
    Sample,
}

struct Computer {
    id: Option<SourceId>,
    name: String,
    os: String,
    local: bool,
    state: State,
    age: Option<Duration>,
    timestamp: Option<u64>,
    cpu: Option<f32>,
    memory: Option<(u64, u64)>,
    findings: Vec<String>,
    note: Option<String>,
}

pub fn available(app: &App) -> bool {
    app.sources.infos().len() > 1
        || app
            .extensions
            .entries
            .iter()
            .any(|entry| entry.remote.is_some())
}

fn state(has_frame: bool, age: Option<Duration>, offline: bool, sample: bool) -> State {
    if offline {
        State::Offline
    } else if !has_frame {
        State::Waiting
    } else if sample {
        State::Sample
    } else if age.is_none_or(|age| age > STALE_AFTER) {
        State::Stale
    } else {
        State::Live
    }
}

fn snapshot(app: &App, now: Instant) -> Vec<Computer> {
    let mut computers = Vec::new();
    for info in app.sources.infos() {
        let data = app.data_of(info.id);
        // Show the latest received data even when the detail view is examining history. Bypass
        // `source_frames()` and `index_at()` here.
        let frame = data.and_then(|data| data.frames.last());
        let age = data
            .and_then(|data| data.received_at)
            .map(|at| now.saturating_duration_since(at));
        let offline = app.extensions.offline(info.id);
        let note = offline
            .map(str::to_string)
            .or_else(|| data.and_then(|data| data.error.clone()));
        computers.push(Computer {
            id: Some(info.id),
            name: info.name.clone(),
            os: info.os.clone(),
            local: info.is_local(),
            state: state(frame.is_some(), age, offline.is_some(), app.demo),
            age,
            timestamp: frame.map(|frame| frame.time_ms),
            cpu: frame
                .filter(|frame| frame.system.logical_cpus > 0)
                .map(|frame| frame.system.cpu_percent),
            memory: frame
                .filter(|frame| frame.system.memory_total_bytes > 0)
                .map(|frame| {
                    let total = frame.system.memory_total_bytes;
                    (
                        total.saturating_sub(frame.system.memory_available_bytes),
                        total,
                    )
                }),
            findings: data.map_or_else(Vec::new, |data| {
                data.report
                    .findings
                    .iter()
                    .map(|finding| crate::i18n::finding_title(&finding.title))
                    .collect()
            }),
            note,
        });
    }
    // Show paired machines awaiting their first data since launch without inventing a boot ID or
    // creating an empty data source.
    for entry in &app.extensions.entries {
        let (Ok(manifest), Some(remote)) = (&entry.manifest, &entry.remote) else {
            continue;
        };
        for device in remote.devices.iter().filter(|device| !device.pending) {
            let id = crate::extensions::source_id(&manifest.id, device.id);
            if computers.iter().any(|computer| computer.id == Some(id)) {
                continue;
            }
            computers.push(Computer {
                id: None,
                name: device.name.clone(),
                os: device.os.clone(),
                local: false,
                state: if device.connected {
                    State::Waiting
                } else {
                    State::Offline
                },
                age: None,
                timestamp: None,
                cpu: None,
                memory: None,
                findings: Vec::new(),
                note: Some(t("No data received in this session").to_string()),
            });
        }
    }
    computers
}

pub fn show(app: &mut App, ui: &mut egui::Ui) {
    ui.horizontal(|ui| {
        ui.heading(t("Computers"));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button(t("Manage computers")).clicked() {
                app.open(Page::Settings);
            }
        });
    });
    ui.label(
        RichText::new(t(
            "Latest received values. Choose a computer to open its dashboard.",
        ))
        .color(colors(ui.ctx()).ink_soft),
    );
    ui.add_space(16.0);
    let computers = snapshot(app, Instant::now());
    let columns = ((ui.available_width() / 310.0) as usize).clamp(1, 3);
    let mut open = None;
    egui::ScrollArea::vertical()
        .id_salt("computer_cards")
        .show(ui, |ui| {
            for row in computers.chunks(columns) {
                ui.columns(columns, |uis| {
                    for (computer, ui) in row.iter().zip(uis.iter_mut()) {
                        if card(ui, computer).clicked() {
                            open = Some(computer.id);
                        }
                    }
                });
                ui.add_space(12.0);
            }
        });
    if let Some(id) = open {
        if let Some(id) = id {
            app.switch_source(id);
            app.open(Page::Overview);
        } else {
            app.open(Page::Settings);
        }
    }
    ui.ctx().request_repaint_after(Duration::from_secs(1));
}

fn card(ui: &mut egui::Ui, computer: &Computer) -> egui::Response {
    let palette = colors(ui.ctx());
    let status_color = match computer.state {
        State::Live => palette.good,
        State::Stale => palette.warning,
        _ => palette.ink_soft,
    };
    let status = match computer.state {
        State::Live => "Receiving data",
        State::Waiting => "Waiting for data",
        State::Stale => "Stale data",
        State::Offline => "Offline",
        State::Sample => "Sample data",
    };
    let response = egui::Frame::new()
        .fill(palette.raised).corner_radius(10.0)
        .stroke(Stroke::new(1.0, palette.line)).inner_margin(16.0)
        .show(ui, |ui| {
            ui.set_min_height(260.0);
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.set_max_width((ui.available_width() - 26.0).max(1.0));
                ui.label(RichText::new(icon::COMPUTER).font(theme::icons(22.0)).color(palette.accent));
                ui.add(egui::Label::new(RichText::new(&computer.name).font(semibold(19.0))).truncate());
            });
            let subtitle = if computer.local { format!("{} · {}", t("This computer"), computer.os) } else { computer.os.clone() };
            ui.add(egui::Label::new(RichText::new(&subtitle).color(palette.ink_soft)).truncate()).on_hover_text(subtitle);
            ui.add_space(10.0);
            ui.label(RichText::new(format!("● {}", t(status))).color(status_color));
            ui.add_space(10.0);
            ui.columns(2, |uis| {
                let cpu = computer.cpu.map_or_else(|| "—".to_string(), |cpu| format!("{cpu:.0} %"));
                metric(&mut uis[0], "CPU", &cpu, computer.cpu.map(|cpu| cpu / 100.0), palette.cpu);
                let memory = computer.memory.map_or_else(|| "—".to_string(), |(used, total)| format!("{:.0} %", used as f64 / total as f64 * 100.0));
                metric(&mut uis[1], "RAM", &memory, computer.memory.map(|(used, total)| used as f32 / total as f32), palette.memory);
            });
            let memory = computer.memory.map_or_else(|| t("Memory unavailable").to_string(), |(used, total)| format!("{} / {} RAM", theme::bytes(used as f64), theme::bytes(total as f64)));
            ui.label(RichText::new(memory).font(regular(12.0)).color(palette.ink_soft));
            ui.add_space(10.0);
            let age = computer.age.map_or_else(|| t("No data received in this session").to_string(), |age| tf("Received {} ago", &[&theme::duration(age.as_secs())]));
            let age = if computer.state == State::Sample { t("Sample data").to_string() } else { age };
            let tip = computer.timestamp.map_or_else(|| t("No data received in this session").to_string(), |timestamp| {
                tf("Source timestamp: {}. Displayed in this PC's time zone; the source clock may differ. Freshness uses reception time.", &[&theme::clock(timestamp)])
            });
            ui.label(RichText::new(age).font(regular(12.0)).color(palette.ink_soft)).on_hover_text(tip);
            if let Some(note) = &computer.note {
                ui.add(egui::Label::new(RichText::new(note).color(palette.warning)).truncate()).on_hover_text(note);
            } else if let Some(first) = computer.findings.first() {
                let text = if computer.findings.len() > 1 { format!("{first} (+{})", computer.findings.len() - 1) } else { first.clone() };
                ui.add(egui::Label::new(RichText::new(text).color(palette.warning)).truncate()).on_hover_text(computer.findings.join("\n"));
            } else {
                ui.label(RichText::new(t(if matches!(computer.state, State::Live | State::Sample) { "No findings" } else { "No current assessment" })).color(palette.ink_soft));
            }
            ui.add_space(8.0);
            ui.label(RichText::new(t(if computer.id.is_some() { "Open dashboard →" } else { "Connection settings →" })).color(palette.accent));
        }).response.interact(Sense::click());
    // These measurements belong to this card, independent of the active
    // machine, its cursor and any recording currently being reviewed.
    if (computer.cpu.is_some() || computer.memory.is_some())
        && crate::kit::expand_button(ui, response.rect.shrink(12.0), &computer.name)
    {
        let mut bars = Vec::new();
        if let Some(cpu) = computer.cpu {
            bars.push((
                "CPU".to_string(),
                crate::chart_view::Unit::Percent.format(cpu),
                cpu / 100.0,
                palette.cpu,
            ));
        }
        if let Some((used, total)) = computer.memory {
            let share = used as f32 / total as f32;
            bars.push((
                "RAM".to_string(),
                format!(
                    "{} / {} · {}",
                    theme::bytes(used as f64),
                    theme::bytes(total as f64),
                    crate::chart_view::Unit::Percent.format(share * 100.0)
                ),
                share,
                palette.memory,
            ));
        }
        let mut source = format!("{} · {}", computer.name, t(status));
        if let Some(time) = computer.timestamp {
            source.push_str(&format!(
                " · {} {}",
                theme::day_label(time, mon_runtime::now_ms()),
                theme::clock(time)
            ));
        }
        crate::chart_view::bars_from(ui, "CPU · RAM", Some(source), bars);
    }
    crate::kit::describe(ui, &response, &tf("Open computer {}", &[&computer.name]));
    if response.hovered() || response.has_focus() {
        ui.painter().rect_stroke(
            response.rect,
            10.0,
            Stroke::new(2.0, with_alpha(palette.accent, 180)),
            egui::StrokeKind::Inside,
        );
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn metric(ui: &mut egui::Ui, label: &str, value: &str, share: Option<f32>, color: egui::Color32) {
    ui.label(
        RichText::new(label)
            .font(regular(12.0))
            .color(colors(ui.ctx()).ink_soft),
    );
    ui.label(RichText::new(value).font(semibold(27.0)));
    ui.add(
        egui::ProgressBar::new(share.unwrap_or(0.0).clamp(0.0, 1.0))
            .fill(color)
            .desired_height(4.0),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use mon_model::{Frame, SystemMetric};

    #[test]
    fn freshness_uses_reception_not_the_source_clock_and_retains_old_values() {
        let mut app = App::for_test();
        app.demo = false;
        let (info, mut data) = crate::source::demo_remote();
        data.frames = vec![Frame {
            time_ms: u64::MAX / 2,
            system: SystemMetric {
                cpu_percent: 42.0,
                logical_cpus: 8,
                memory_total_bytes: 100,
                memory_available_bytes: 25,
                ..SystemMetric::default()
            },
            ..Frame::default()
        }];
        let now = Instant::now();
        data.received_at = Some(now);
        app.add_source(info, data);
        let cards = snapshot(&app, now);
        assert_eq!(cards[1].state, State::Live);
        assert_eq!(cards[1].cpu, Some(42.0));
        assert_eq!(cards[1].memory, Some((75, 100)));
        let old = snapshot(&app, now + Duration::from_secs(10));
        assert_eq!(old[1].state, State::Stale);
        assert_eq!(old[1].cpu, Some(42.0));
        assert_eq!(
            state(true, Some(Duration::ZERO), true, false),
            State::Offline
        );
        assert_eq!(state(false, None, false, false), State::Waiting);
    }

    #[test]
    fn cards_use_latest_frames_even_when_a_different_recording_is_open() {
        let mut app = App::for_test();
        app.data.frames = vec![Frame {
            system: SystemMetric {
                cpu_percent: 72.0,
                logical_cpus: 4,
                ..SystemMetric::default()
            },
            ..Frame::default()
        }];
        app.data.review = Some(crate::data::Review {
            frames: vec![Frame::default()],
            catalog: Default::default(),
            start_ms: 0,
            note: None,
        });
        app.cursor_ms = Some(0);
        let cards = snapshot(&app, Instant::now());
        assert_eq!(cards[0].cpu, Some(72.0));
        assert_eq!(cards[0].memory, None);
    }

    #[test]
    fn clicking_a_computer_card_opens_its_dashboard_and_preserves_the_other_cursor() {
        let mut app = App::for_test();
        let (info, data) = crate::source::demo_remote();
        let remote = info.id;
        app.add_source(info, data);
        app.cursor_ms = Some(1234);
        app.page = Page::Computers;
        let context = egui::Context::default();
        let at = egui::pos2(470.0, 140.0);
        for pressed in [None, None, Some(true), Some(false)] {
            let mut events = vec![egui::Event::PointerMoved(at)];
            if let Some(pressed) = pressed {
                events.push(egui::Event::PointerButton {
                    pos: at,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Default::default(),
                });
            }
            let mut output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(800.0, 600.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| show(&mut app, ui),
            );
            output.textures_delta.clear();
        }
        assert_eq!(app.source().id, remote);
        assert_eq!(app.page, Page::Overview);
        assert_eq!(app.cursor_ms, None);
        app.switch_source(SourceId::LOCAL);
        assert_eq!(app.cursor_ms, Some(1234));
    }
}
