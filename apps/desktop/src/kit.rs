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

/// Raised area for content that belongs together.
pub fn card(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(colors(ui.ctx()).raised)
        .corner_radius(10)
        .inner_margin(16.0)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            add(ui);
        });
}

/// Wrapped secondary text.
pub fn soft(ui: &mut egui::Ui, text: &str, size: f32) {
    ui.add(
        egui::Label::new(
            egui::RichText::new(text)
                .font(regular(size))
                .color(colors(ui.ctx()).ink_soft),
        )
        .wrap(),
    );
}

/// Wrapped small print.
pub fn faint(ui: &mut egui::Ui, text: &str) {
    ui.add(
        egui::Label::new(
            egui::RichText::new(text)
                .font(regular(11.5))
                .color(colors(ui.ctx()).ink_faint),
        )
        .wrap(),
    );
}

/// Text on one line, shortened to `width`. Returns the area it covers.
pub fn line(
    painter: &egui::Painter,
    left_center: egui::Pos2,
    width: f32,
    text: &str,
    font: egui::FontId,
    color: Color32,
) -> Rect {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_string(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width.max(0.0));
    let galley = painter.layout_job(job);
    let rect = Align2::LEFT_CENTER.anchor_size(left_center, galley.size());
    painter.galley(rect.min, galley, color);
    rect
}

/// Loads below one percent keep a digit, so that they do not read as zero.
pub fn percent(value: f32) -> String {
    let digits = if value > 0.0 && value < 1.0 { 1 } else { 0 };
    format!("{} %", i18n::decimal(value, digits))
}

/// Line of a tooltip: an icon with a figure, or a sentence without an icon.
pub type Detail = (Option<&'static str>, String);

/// One part of a [`share_track`] and its [`legend`].
#[derive(Clone)]
pub struct Share {
    pub name: String,
    /// Percentage points.
    pub value: f32,
    pub color: Color32,
    /// What the part is doing or what it is, so that it can be told apart without its color.
    pub glyph: Option<&'static str>,
    /// Exact figures for the tooltip and the enlarged view.
    pub detail: Vec<Detail>,
    /// Measured, but by nobody known. Drawn with stripes.
    pub open: bool,
    /// Leads somewhere on click.
    pub link: bool,
}

impl Share {
    pub fn new(name: impl Into<String>, value: f32, color: Color32) -> Self {
        Self {
            name: name.into(),
            value: value.max(0.0),
            color,
            glyph: None,
            detail: Vec::new(),
            open: false,
            link: false,
        }
    }

    pub fn glyph(mut self, glyph: &'static str) -> Self {
        self.glyph = Some(glyph);
        self
    }

    pub fn detail(mut self, detail: Vec<Detail>) -> Self {
        self.detail = detail;
        self
    }

    /// Fills the area and returns the color for text on it.
    fn fill(&self, painter: &egui::Painter, area: Rect, rounding: u8) -> Color32 {
        let palette = colors(painter.ctx());
        if !self.open {
            painter.rect_filled(area, CornerRadius::same(rounding), self.color);
            return if painter.ctx().theme() == egui::Theme::Dark {
                palette.sunken
            } else {
                palette.raised
            };
        }
        painter.rect_filled(area, CornerRadius::same(rounding), palette.raised_more);
        let stripes = painter.with_clip_rect(area.intersect(painter.clip_rect()));
        let stroke = Stroke::new(1.5, with_alpha(palette.ink_faint, 90));
        let mut x = area.left() - area.height();
        while x < area.right() {
            stripes.line_segment(
                [pos2(x, area.bottom()), pos2(x + area.height(), area.top())],
                stroke,
            );
            x += 6.0;
        }
        palette.ink
    }

    fn tooltip(&self, ui: &mut egui::Ui, value: bool) {
        ui.set_max_width(420.0);
        let title = if value {
            format!("{}  {}", self.name, percent(self.value))
        } else {
            self.name.clone()
        };
        ui.label(egui::RichText::new(title).font(semibold(13.0)));
        details(ui, &self.detail);
    }
}

/// Lines of a tooltip.
pub fn details(ui: &mut egui::Ui, lines: &[Detail]) {
    for (glyph, text) in lines {
        let text = match glyph {
            Some(glyph) => format!("{glyph}  {text}"),
            None => text.clone(),
        };
        let text = egui::RichText::new(text).font(icons(12.0));
        ui.add(egui::Label::new(text.color(colors(ui.ctx()).ink_soft)).wrap());
    }
}

/// Stacked bar with a legend, for parts of a whole such as processor time.
pub fn share_bar(ui: &mut egui::Ui, title: &str, source: String, parts: &[Share]) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 12.0), Sense::hover());
    share_track(ui, rect, title, source, parts);
    ui.add_space(4.0);
    legend(ui, parts.iter().map(|part| (part, true)));
}

/// Stacked bar. A bar of the height of a line names its parts by their icon, value and name, as
/// far as they fit. Returns the part that was clicked.
pub fn share_track(
    ui: &mut egui::Ui,
    rect: Rect,
    title: &str,
    source: String,
    parts: &[Share],
) -> Option<usize> {
    const GAP: f32 = 2.0;
    let palette = colors(ui.ctx());
    let links = parts.iter().any(|part| part.link);
    let response = ui.interact(
        rect,
        ui.auto_id_with(("shares", title)),
        if links {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    let painter = ui.painter_at(rect);
    let total = parts.iter().map(|part| part.value).sum::<f32>().max(1.0);
    let pointer = response.hover_pos();
    let mut hovered = None;
    let mut left = rect.left();
    for (index, part) in parts.iter().enumerate() {
        let width = rect.width() * part.value / total;
        let area = Rect::from_min_max(pos2(left, rect.top()), pos2(left + width, rect.bottom()));
        // Leave a gap between neighbors, but keep narrow parts visible.
        let shown = area.with_max_x((area.right() - GAP).max(area.left() + 1.0));
        if width > 0.5 {
            let ink = part.fill(&painter, shown, if rect.height() > 16.0 { 4 } else { 2 });
            if rect.height() > 16.0 {
                segment_text(&painter, shown, part, ink);
            }
        }
        if pointer.is_some_and(|pointer| area.contains(pointer)) {
            hovered = Some(index);
        }
        left += width;
    }
    let read: Vec<String> = parts
        .iter()
        .filter(|part| part.value > 0.0)
        .map(|part| format!("{} {}", part.name, percent(part.value)))
        .collect();
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::Role::Image,
            true,
            format!("{title}: {}", read.join(", ")),
        )
    });
    let clicked = hovered.filter(|index| parts[*index].link && response.clicked());
    if let Some(index) = hovered {
        let part = &parts[index];
        let response = if part.link {
            response.on_hover_cursor(egui::CursorIcon::PointingHand)
        } else {
            response
        };
        response.on_hover_ui_at_pointer(|ui| part.tooltip(ui, true));
    }
    if expand_button(ui, rect.expand2(vec2(0.0, 4.0)), title) {
        crate::chart_view::bars_from(
            ui,
            title,
            Some(source),
            parts
                .iter()
                .filter(|part| part.value > 0.0)
                .map(|part| {
                    let figures: Vec<&str> = part
                        .detail
                        .iter()
                        .filter(|(glyph, _)| glyph.is_some())
                        .map(|(_, text)| text.as_str())
                        .collect();
                    let mut name = part.name.clone();
                    if !figures.is_empty() {
                        name = format!("{name} · {}", figures.join(", "));
                    }
                    (
                        name,
                        crate::chart_view::Unit::Percent.format(part.value),
                        part.value / total,
                        if part.color == palette.line {
                            palette.ink_faint
                        } else {
                            part.color
                        },
                    )
                })
                .collect(),
        );
        return None;
    }
    clicked
}

/// Icon, value and name of a part, from the most to the least important.
fn segment_text(painter: &egui::Painter, area: Rect, part: &Share, ink: Color32) {
    const EDGE: f32 = 7.0;
    /// Shorter remains of a name say less than the legend.
    const NAME: f32 = 110.0;
    /// From the middle of the icon to the value.
    const ICON: f32 = 12.0;
    let Some(glyph) = part.glyph.filter(|_| area.width() >= 18.0) else {
        return;
    };
    let y = area.center().y;
    let value = painter.layout_no_wrap(percent(part.value), semibold(12.0), ink);
    // Icon and value stand at the edge if there is room for more, else in the middle.
    let both = 6.0 + ICON + value.size().x;
    let with_value = area.width() >= both + 6.0;
    let left = if with_value {
        area.left() + EDGE.min((area.width() - both) / 2.0) + 6.0
    } else {
        area.center().x
    };
    painter.text(
        pos2(left, y),
        Align2::CENTER_CENTER,
        glyph,
        icons(12.0),
        ink,
    );
    if !with_value {
        return;
    }
    let left = left + ICON;
    let right = left + value.size().x + 8.0;
    painter.galley(pos2(left, y - value.size().y / 2.0), value, ink);
    let room = area.right() - EDGE - right;
    let name = painter.layout_no_wrap(part.name.clone(), regular(12.0), ink);
    if room >= NAME.min(name.size().x) {
        line(
            painter,
            pos2(right, y),
            room,
            &part.name,
            regular(12.0),
            ink,
        );
    }
}

/// Names the parts of one or several bars, each with its value if it stands for one bar. Returns
/// the part that was clicked.
pub fn legend<'a>(
    ui: &mut egui::Ui,
    parts: impl Iterator<Item = (&'a Share, bool)>,
) -> Option<usize> {
    let palette = colors(ui.ctx());
    let mut clicked = None;
    ui.horizontal_wrapped(|ui| {
        for (index, (part, value)) in parts.enumerate() {
            let text = if value {
                format!("{} {}", part.name, percent(part.value))
            } else {
                part.name.clone()
            };
            // Keep the mark and its text on one line.
            let galley = ui
                .painter()
                .layout_no_wrap(text, regular(12.0), palette.ink_soft);
            let mark = if part.glyph.is_some() { 24.0 } else { 14.0 };
            let (rect, response) = ui.allocate_exact_size(
                vec2(
                    galley.size().x + mark + 8.0,
                    if part.glyph.is_some() { 20.0 } else { 16.0 },
                ),
                if part.link {
                    Sense::click()
                } else {
                    Sense::hover()
                },
            );
            let y = rect.center().y;
            if let Some(glyph) = part.glyph {
                let area = Rect::from_center_size(pos2(rect.left() + 9.0, y), vec2(18.0, 18.0));
                let ink = part.fill(ui.painter(), area, 4);
                ui.painter().text(
                    area.center(),
                    Align2::CENTER_CENTER,
                    glyph,
                    icons(11.0),
                    ink,
                );
            } else {
                ui.painter()
                    .circle_filled(pos2(rect.left() + 5.0, y), 4.0, part.color);
            }
            let ink = if part.link && response.hovered() {
                palette.ink
            } else {
                palette.ink_soft
            };
            ui.painter().galley_with_override_text_color(
                pos2(rect.left() + mark, y - galley.size().y / 2.0),
                galley,
                ink,
            );
            if part.link {
                describe(ui, &response, &part.name);
                if response
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_ui(|ui| part.tooltip(ui, value))
                    .clicked()
                {
                    clicked = Some(index);
                }
            } else if !part.detail.is_empty() {
                response.on_hover_ui(|ui| part.tooltip(ui, value));
            }
        }
    });
    clicked
}

pub fn rule(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter()
        .rect_filled(rect, CornerRadius::ZERO, colors(ui.ctx()).line);
}

/// A separate hit target preserves chart dragging, row selection and navigation.
/// Dense tables reveal the button on hover or keyboard focus.
pub fn expand_button(ui: &egui::Ui, bounds: Rect, title: &str) -> bool {
    if !ui.is_rect_visible(bounds) || bounds.width() < 18.0 {
        return false;
    }
    if bounds.height() < 40.0 {
        return compact_expand_button(
            ui,
            bounds,
            pos2(bounds.right() - 9.0, bounds.center().y),
            title,
        );
    }
    let rect = Rect::from_min_size(bounds.right_top() - vec2(23.0, 0.0), vec2(23.0, 23.0));
    expand_control(ui, rect, title, true)
}

pub fn expand_inline(ui: &mut egui::Ui, title: &str) -> bool {
    let (rect, _) = ui.allocate_exact_size(vec2(23.0, 23.0), Sense::hover());
    expand_control(ui, rect, title, true)
}

pub fn compact_expand_button(ui: &egui::Ui, bounds: Rect, center: egui::Pos2, title: &str) -> bool {
    if !ui.is_rect_visible(bounds) {
        return false;
    }
    expand_control(
        ui,
        Rect::from_center_size(center, vec2(18.0, 18.0)),
        title,
        ui.rect_contains_pointer(bounds),
    )
}

fn expand_control(ui: &egui::Ui, rect: Rect, title: &str, visible: bool) -> bool {
    let response = ui.interact(rect, ui.auto_id_with(("enlarge", title)), Sense::click());
    let tip = format!("{} · {title}", i18n::t("Enlarge chart"));
    let palette = colors(ui.ctx());
    if visible || response.has_focus() || response.hovered() {
        let painter = ui.painter_at(rect);
        let active = response.hovered() || response.has_focus();
        painter.rect_filled(
            rect,
            4.0,
            if active {
                palette.raised_more
            } else {
                palette.raised
            },
        );
        // Opposite diagonal arrows, independent of platform icon fonts.
        let stroke = Stroke::new(
            1.5,
            if active {
                palette.accent
            } else {
                palette.ink_soft
            },
        );
        for sign in [-1.0, 1.0] {
            let corner = rect.center() + vec2(5.0, -5.0) * sign;
            for delta in [vec2(-4.0, 0.0), vec2(0.0, 4.0), vec2(-4.0, 4.0)] {
                painter.line_segment([corner, corner + delta * sign], stroke);
            }
        }
    }
    describe(ui, &response, &tip);
    response
        .on_hover_text(tip)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}
