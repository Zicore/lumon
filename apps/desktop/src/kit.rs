//! Shared UI components.

use eframe::egui::{self, Align2, Color32, CornerRadius, Rect, Sense, Stroke, pos2, vec2};

use crate::i18n;
use crate::theme::{colors, icons, regular, semibold, with_alpha};

const MIN_STAT_WIDTH: f32 = 112.0;

/// Shared device header for performance pages. Keep reported names intact and wrap long names
/// within the card to preserve page width.
pub fn device_header(ui: &mut egui::Ui, glyph: &str, color: Color32, name: &str, detail: &str) {
    egui::Frame::new()
        .fill(colors(ui.ctx()).raised)
        .corner_radius(10)
        .inner_margin(14.0)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(glyph).font(icons(38.0)).color(color));
                ui.add_space(8.0);
                ui.vertical(|ui| {
                    ui.set_max_width(ui.available_width());
                    ui.add(egui::Label::new(egui::RichText::new(name).font(semibold(21.0))).wrap());
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(detail)
                                .font(regular(12.5))
                                .color(colors(ui.ctx()).ink_soft),
                        )
                        .wrap(),
                    );
                });
            });
        });
    ui.add_space(10.0);
}

/// Label a custom control for screen readers and show keyboard focus.
pub fn describe(ui: &egui::Ui, response: &egui::Response, label: &str) {
    response
        .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, response.enabled(), label));
    if response.has_focus() {
        ui.painter().rect_stroke(
            response.rect,
            3.0,
            Stroke::new(1.5, colors(ui.ctx()).accent),
            egui::StrokeKind::Inside,
        );
    }
}

/// Icon button with text when the icon alone is ambiguous.
pub fn icon_button(ui: &mut egui::Ui, glyph: &str, text: &str, tooltip: &str) -> egui::Response {
    let response = ui.add(egui::Button::new(
        egui::RichText::new(format!("{glyph}  {}", i18n::t(text))).font(icons(12.5)),
    ));
    if tooltip.is_empty() {
        response
    } else {
        response.on_hover_text(i18n::t(tooltip))
    }
}

/// Round icon-only button.
pub fn glyph_button(ui: &mut egui::Ui, glyph: &str, tooltip: &str) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::click());
    if response.hovered() {
        ui.painter()
            .rect_filled(rect, 4.0, with_alpha(colors(ui.ctx()).ink, 18));
    }
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        glyph,
        icons(12.0),
        colors(ui.ctx()).ink_soft,
    );
    let tooltip = i18n::t(tooltip);
    describe(ui, &response, tooltip);
    response.on_hover_text(tooltip)
}

pub struct Stat {
    /// Translate fixed labels and preserve reported names such as `CPU Fan`.
    pub label: std::borrow::Cow<'static, str>,
    pub value: String,
    pub color: Option<Color32>,
    pub warning: bool,
}

impl Stat {
    pub fn new(label: &'static str, value: String) -> Self {
        Self {
            label: label.into(),
            value,
            color: None,
            warning: false,
        }
    }

    pub fn warn(label: &'static str, value: String, warn: bool) -> Self {
        Self {
            label: label.into(),
            value,
            color: None,
            warning: warn,
        }
    }
}

/// Show large values with small labels in a row. Wrap items in narrow layouts and shrink long
/// values to keep them visible.
pub fn stat_row(ui: &mut egui::Ui, stats: &[Stat]) {
    let width = ui.available_width();
    let gap = 8.0;
    let cell_height = 56.0;
    let per_row =
        (((width + gap) / (MIN_STAT_WIDTH + gap)).floor() as usize).clamp(1, stats.len().max(1));
    let rows = stats.len().div_ceil(per_row).max(1);
    let height = rows as f32 * (cell_height + gap) - gap;
    let (area, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let painter = ui.painter_at(area);
    let cell = (width - gap * (per_row as f32 - 1.0)) / per_row as f32;
    for (index, stat) in stats.iter().enumerate() {
        let rect = Rect::from_min_size(
            pos2(
                area.left() + (cell + gap) * (index % per_row) as f32,
                area.top() + (cell_height + gap) * (index / per_row) as f32,
            ),
            vec2(cell, cell_height),
        );
        painter.rect_filled(rect, CornerRadius::same(4), colors(ui.ctx()).raised);
        let clip = painter.with_clip_rect(rect.shrink(2.0));
        clip.text(
            pos2(rect.left() + 10.0, rect.top() + 6.0),
            Align2::LEFT_TOP,
            i18n::t(&stat.label),
            regular(11.5),
            colors(ui.ctx()).ink_soft,
        );
        let color = if stat.warning {
            colors(ui.ctx()).warning
        } else {
            stat.color.unwrap_or(colors(ui.ctx()).ink)
        };
        let fits = painter
            .layout_no_wrap(stat.value.clone(), semibold(19.0), color)
            .size()
            .x
            <= cell - 18.0;
        let (font, top) = if fits {
            (semibold(19.0), 23.0)
        } else {
            (semibold(14.0), 27.0)
        };
        clip.text(
            pos2(rect.left() + 10.0, rect.top() + top),
            Align2::LEFT_TOP,
            &stat.value,
            font,
            color,
        );
    }
}

pub fn section_title(ui: &mut egui::Ui, text: &str) {
    ui.label(egui::RichText::new(i18n::t(text)).font(semibold(13.5)));
}

pub fn rule(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter()
        .rect_filled(rect, CornerRadius::ZERO, colors(ui.ctx()).line);
}
