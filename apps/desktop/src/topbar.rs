//! Shared top bar showing the app, recording status and key metrics.

use eframe::egui::{self, Align2, Color32, Rect, Sense, Stroke, pos2, vec2};
use mon_model::{Frame, SourceId, SourceInfo, SystemMetric};

use crate::app::{App, Page};
use crate::charts::draw_sparkline;
use crate::i18n::t;
use crate::kit;
use crate::theme::{colors, icon, icons, rate, regular, semibold, with_alpha};

pub const HEIGHT: f32 = 46.0;
const GROUP_WIDTH: f32 = 150.0;
const VISUAL_WIDTH: f32 = 112.0;
/// Show the last minute in sparklines.
const SPARK_FRAMES: usize = 60;

/// Show a proportion bar or history curve below the value.
enum Visual {
    Share(f32),
    Spark(Vec<f32>),
}

struct Group {
    page: Page,
    glyph: &'static str,
    label: &'static str,
    color: Color32,
    value: String,
    visual: Visual,
}

fn spark(frames: &[Frame], value: impl Fn(&SystemMetric) -> f32) -> Visual {
    let start = frames.len().saturating_sub(SPARK_FRAMES);
    Visual::Spark(
        frames[start..]
            .iter()
            .map(|frame| value(&frame.system))
            .collect(),
    )
}

fn disk_rate(system: &SystemMetric) -> f32 {
    system
        .disks
        .iter()
        .map(|disk| disk.read_per_s + disk.write_per_s)
        .sum()
}

fn groups(app: &App, context: &egui::Context) -> Vec<Group> {
    let Some(index) = app.data.index_at(app.cursor_ms) else {
        return Vec::new();
    };
    let frames = &app.data.source_frames()[..=index];
    let system = &frames[index].system;
    let mut list = vec![
        Group {
            page: Page::Cpu,
            glyph: icon::CPU,
            label: "CPU",
            color: colors(context).cpu,
            value: format!("{:.0} %", system.cpu_percent),
            visual: Visual::Share(system.cpu_percent / 100.0),
        },
        Group {
            page: Page::Memory,
            glyph: icon::MEMORY,
            label: "RAM",
            color: colors(context).memory,
            value: format!("{:.0} %", system.memory_used_percent()),
            visual: Visual::Share(system.memory_used_percent() / 100.0),
        },
        Group {
            page: Page::Disks,
            glyph: icon::DISK,
            label: "Disk",
            color: colors(context).disk,
            value: zero_rate(disk_rate(system)),
            visual: spark(frames, disk_rate),
        },
        Group {
            page: Page::Network,
            glyph: icon::NETWORK,
            label: "Net",
            color: colors(context).network,
            value: zero_rate(system.net_down_per_s + system.net_up_per_s),
            visual: spark(frames, |system| system.net_down_per_s + system.net_up_per_s),
        },
    ];
    if let Some(gpu) = system.main_gpu() {
        list.push(Group {
            page: Page::Gpu,
            glyph: icon::GPU,
            label: "GPU",
            color: colors(context).heat,
            value: gpu
                .utilization_percent
                .map_or_else(|| "–".to_string(), |load| format!("{load:.0} %")),
            visual: Visual::Share(gpu.utilization_percent.unwrap_or(0.0) / 100.0),
        });
    }
    if let Some(cpu_c) = system.sensors.as_ref().and_then(|sensors| sensors.cpu_c) {
        list.push(Group {
            page: Page::Sensors,
            glyph: icon::BOLT,
            label: "CPU °C",
            color: if cpu_c >= 90.0 {
                colors(context).warning
            } else {
                colors(context).ink_soft
            },
            value: format!("{cpu_c:.0} °C"),
            visual: spark(frames, |system| {
                system
                    .sensors
                    .as_ref()
                    .and_then(|sensors| sensors.cpu_c)
                    .unwrap_or(f32::NAN)
            }),
        });
    }
    list
}

fn zero_rate(value: f32) -> String {
    if value < 1.0 {
        "0 B/s".to_string()
    } else {
        rate(value)
    }
}

pub fn show(app: &mut App, ui: &mut egui::Ui) {
    if app.page == Page::Computers {
        ui.horizontal_centered(|ui| {
            brand(app, ui);
            divider(ui);
            ui.label(t("All computers"));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if kit::glyph_button(ui, icon::SETTINGS, "Settings").clicked() {
                    app.open(Page::Settings);
                }
            });
        });
        return;
    }
    let mut open = None;
    let mut toggle = false;
    let mut switch = None;
    ui.horizontal_centered(|ui| {
        brand(app, ui);
        divider(ui);
        if app.sources.infos().len() > 1 {
            switch = source_switcher(app, ui);
            divider(ui);
        }
        toggle = live_pill(app, ui);
        divider(ui);
        // Reserve space on the right for Settings and omit values that no longer fit.
        let room = ui.available_width() - 44.0;
        let list = groups(app, ui.ctx());
        let fits = ((room / (GROUP_WIDTH + 9.0)).floor() as usize).min(list.len());
        for (position, group) in list.iter().take(fits).enumerate() {
            if position > 0 {
                divider(ui);
            }
            if draw_group(app, ui, group, app.page == group.page).clicked() {
                open = Some(group.page);
            }
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if kit::glyph_button(ui, icon::SETTINGS, "Settings").clicked() {
                open = Some(Page::Settings);
            }
        });
    });
    if toggle {
        if app.is_frozen() || app.cursor_ms.is_some() {
            app.back_to_live();
        } else {
            app.toggle_freeze();
        }
    }
    if let Some(page) = open {
        app.open(page);
    }
    if let Some(id) = switch {
        app.switch_source(id);
    }
}

/// Machine label in the selector and bar, combining its name with the local machine label or OS.
pub fn source_label(app: &App, info: &SourceInfo) -> (String, String) {
    let note = if info.is_local() {
        t("This computer").to_string()
    } else if app.extensions.offline(info.id).is_some() {
        // Keep offline status visible. Missing readings do not imply zero load.
        crate::i18n::tf("{} · offline", &[&info.os])
    } else {
        info.os.clone()
    };
    (info.name.clone(), note)
}

/// The selected machine supplies all values, lists and charts below.
fn source_switcher(app: &App, ui: &mut egui::Ui) -> Option<SourceId> {
    let (name, note) = source_label(app, app.source());
    let mut chosen = None;
    let text = egui::RichText::new(format!("{}  {name}  ·  {note}", icon::COMPUTER))
        .font(icons(12.5))
        .color(colors(ui.ctx()).ink);
    let response = ui.menu_button(text, |ui| {
        for info in app.sources.infos() {
            let (name, note) = source_label(app, info);
            let selected = info.id == app.source().id;
            let label = egui::RichText::new(format!("{name}  ·  {note}")).font(regular(13.0));
            if ui.selectable_label(selected, label).clicked() {
                chosen = Some(info.id);
                ui.close();
            }
        }
    });
    response.response.on_hover_text(t(
        "Computer shown. Values, lists and history below belong to it.",
    ));
    chosen
}

fn divider(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(1.0, 26.0), Sense::hover());
    ui.painter().line_segment(
        [rect.center_top(), rect.center_bottom()],
        Stroke::new(1.0, colors(ui.ctx()).line),
    );
}

/// Load the app icon texture once per context.
fn logo(ctx: &egui::Context) -> egui::TextureHandle {
    let id = egui::Id::unique("lumon-logo");
    if let Some(texture) = ctx.data(|data| data.get_temp::<egui::TextureHandle>(id)) {
        return texture;
    }
    let icon =
        eframe::icon_data::from_png_bytes(crate::ICON_PNG).expect("eingebettetes Programmsymbol");
    let image = egui::ColorImage::from_rgba_unmultiplied(
        [icon.width as usize, icon.height as usize],
        &icon.rgba,
    );
    let texture = ctx.load_texture(
        "lumon-logo",
        image,
        // Use mipmaps when downscaling to prevent shimmering edges.
        egui::TextureOptions {
            mipmap_mode: Some(egui::TextureFilter::Linear),
            ..egui::TextureOptions::LINEAR
        },
    );
    ctx.data_mut(|data| data.insert_temp(id, texture.clone()));
    texture
}

/// Show the app icon and name alongside any demo indicator.
fn brand(app: &App, ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::hover());
    ui.painter().image(
        logo(ui.ctx()).id(),
        rect,
        egui::Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
        egui::Color32::WHITE,
    );
    ui.add_space(4.0);
    ui.label(
        egui::RichText::new("Lumon")
            .font(semibold(15.0))
            .color(colors(ui.ctx()).ink),
    );
    if app.demo {
        ui.label(
            egui::RichText::new(t("Sample data"))
                .font(regular(11.5))
                .color(colors(ui.ctx()).warning),
        );
    }
}

/// Show the current view state. Click to pause or return to live data.
fn live_pill(app: &App, ui: &mut egui::Ui) -> bool {
    let (color, text, glyph, tip) = if app.is_reviewing() {
        (
            colors(ui.ctx()).warning,
            t("Recording"),
            None,
            "Back to live view (Esc)",
        )
    } else if app.cursor_ms.is_some() {
        (
            colors(ui.ctx()).warning,
            t("Selected time"),
            Some(icon::PLAY),
            "Back to now (Esc)",
        )
    } else if app.is_frozen() {
        (
            colors(ui.ctx()).warning,
            t("Paused"),
            Some(icon::PLAY),
            "Resume (Space)",
        )
    } else {
        (
            colors(ui.ctx()).good,
            t("Live"),
            Some(icon::PAUSE),
            "Pause (Space)",
        )
    };
    let text_width = ui
        .painter()
        .layout_no_wrap(text.to_string(), semibold(12.5), colors(ui.ctx()).ink)
        .size()
        .x;
    let width = 24.0 + text_width + if glyph.is_some() { 30.0 } else { 10.0 };
    let (rect, response) = ui.allocate_exact_size(vec2(width, 28.0), Sense::click());
    let painter = ui.painter();
    let fill = if response.hovered() { 34 } else { 22 };
    painter.rect_filled(rect, 14.0, with_alpha(color, fill));
    painter.circle_filled(pos2(rect.left() + 13.0, rect.center().y), 3.5, color);
    painter.text(
        pos2(rect.left() + 22.0, rect.center().y),
        Align2::LEFT_CENTER,
        text,
        semibold(12.5),
        colors(ui.ctx()).ink,
    );
    if let Some(glyph) = glyph {
        painter.text(
            pos2(rect.right() - 13.0, rect.center().y),
            Align2::CENTER_CENTER,
            glyph,
            icons(10.0),
            colors(ui.ctx()).ink_soft,
        );
    }
    kit::describe(ui, &response, text);
    let clicked = response.clicked() && !app.is_reviewing();
    response.on_hover_text(t(tip));
    clicked
}

fn draw_group(app: &App, ui: &mut egui::Ui, group: &Group, current: bool) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(vec2(GROUP_WIDTH, 38.0), Sense::click());
    let painter = ui.painter_at(rect);
    if response.hovered() || current {
        painter.rect_filled(
            rect,
            6.0,
            with_alpha(
                colors(ui.ctx()).ink,
                if response.hovered() { 16 } else { 9 },
            ),
        );
    }
    let left = rect.left() + 8.0;
    painter.text(
        pos2(left, rect.top() + 13.0),
        Align2::LEFT_CENTER,
        group.glyph,
        icons(15.0),
        group.color,
    );
    painter.text(
        pos2(left + 24.0, rect.top() + 13.0),
        Align2::LEFT_CENTER,
        t(group.label),
        regular(11.5),
        colors(ui.ctx()).ink_soft,
    );
    painter.text(
        pos2(rect.right() - 8.0, rect.top() + 13.0),
        Align2::RIGHT_CENTER,
        &group.value,
        semibold(14.5),
        colors(ui.ctx()).ink,
    );
    let visual = Rect::from_min_size(
        pos2(rect.right() - 8.0 - VISUAL_WIDTH, rect.top() + 25.0),
        vec2(VISUAL_WIDTH, 9.0),
    );
    match &group.visual {
        Visual::Share(share) => {
            let track = Rect::from_min_max(
                pos2(visual.left(), visual.center().y - 2.0),
                pos2(visual.right(), visual.center().y + 2.0),
            );
            painter.rect_filled(track, 2.0, colors(ui.ctx()).sunken);
            painter.rect_filled(
                Rect::from_min_max(
                    track.min,
                    pos2(
                        track.left() + track.width() * share.clamp(0.0, 1.0),
                        track.bottom(),
                    ),
                ),
                2.0,
                group.color,
            );
        }
        Visual::Spark(values) if values.len() >= 2 => {
            draw_sparkline(&painter, visual, values, 1.0, group.color);
        }
        Visual::Spark(_) => {
            painter.line_segment(
                [visual.left_bottom(), visual.right_bottom()],
                Stroke::new(1.0, colors(ui.ctx()).ink_faint),
            );
        }
    }
    if kit::compact_expand_button(
        ui,
        rect,
        pos2(visual.left() - 14.0, visual.center().y),
        t(group.label),
    ) {
        use crate::chart_view::{self, Unit};
        match &group.visual {
            Visual::Spark(values) => chart_view::spark(
                ui,
                app,
                t(group.label),
                values,
                group.color,
                if group.page == Page::Sensors {
                    Unit::Celsius
                } else {
                    Unit::Rate
                },
                1.0,
            ),
            Visual::Share(share) => chart_view::bars(
                ui,
                app,
                t(group.label),
                vec![(
                    t(group.label).into(),
                    if group.value == "–" {
                        group.value.clone()
                    } else {
                        Unit::Percent.format(share * 100.0)
                    },
                    *share,
                    group.color,
                )],
            ),
        }
    }
    kit::describe(
        ui,
        &response,
        &format!("{}: {}", t(group.label), group.value),
    );
    response.on_hover_text(t("Open page"))
}
