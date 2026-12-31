//! Enlarged charts keep a snapshot of just the displayed measurements. The collector
//! and the original page continue normally, with their own time selection.
use crate::charts::{self, TimeRange};
use crate::i18n::{decimal, t};
use crate::kit;
use crate::theme::{self, colors, regular, semibold, with_alpha};
use eframe::egui::{self, Align2, Color32, Rect, RichText, Sense, Shape, Stroke, pos2, vec2};
use mon_model::Frame;
use std::sync::Arc;

type Draw = dyn Fn(&mut egui::Ui, &mut Option<u64>) + Send + Sync;

#[derive(Clone)]
struct View {
    title: String,
    source: Option<String>,
    cursor: Option<u64>,
    draw: Arc<Draw>,
}

fn id() -> egui::Id {
    egui::Id::unique("enlarged-chart")
}

pub fn is_open(ctx: &egui::Context) -> bool {
    ctx.data(|data| data.get_temp::<View>(id()).is_some())
}

pub fn open(
    ui: &egui::Ui,
    title: &str,
    cursor: Option<u64>,
    source: Option<String>,
    draw: impl Fn(&mut egui::Ui, &mut Option<u64>) + Send + Sync + 'static,
) {
    let view = View {
        title: title.to_owned(),
        source,
        cursor,
        draw: Arc::new(draw),
    };
    ui.ctx().data_mut(|data| data.insert_temp(id(), view));
}

fn source_label(app: &crate::app::App, sample_ms: Option<u64>) -> String {
    let mut name = app.source().name.clone();
    if app.extensions.offline(app.source().id).is_some() {
        name.push_str(&format!("  ·  {}", t("Offline")));
    }
    let review = app.data.review.as_ref();
    if review.is_some() {
        name.push_str(&format!("  ·  {}", t("Recording")));
    }
    if let Some(time) = sample_ms.or_else(|| review.map(|r| r.start_ms)) {
        name.push_str(&format!(
            "  ·  {}",
            theme::day_label(time, mon_runtime::now_ms())
        ));
    }
    if let Some(time) = sample_ms {
        name.push_str(&format!(" {}", theme::clock(time)));
    }
    if let Some(note) = review.and_then(|r| r.note.as_ref()) {
        name.push_str(&format!("  ·  {note}"));
    }
    name
}

pub fn show(ctx: &egui::Context, app: &crate::app::App) {
    let Some(mut view) = ctx.data(|data| data.get_temp::<View>(id())) else {
        return;
    };
    let name = view.source.get_or_insert_with(|| source_label(app, None));
    let palette = colors(ctx);
    let size = (ctx.content_rect().size() - vec2(76.0, 76.0)).max(vec2(180.0, 130.0));
    let modal = egui::Modal::new(id())
        .frame(
            egui::Frame::new()
                .inner_margin(16.0)
                .corner_radius(10)
                .fill(palette.surface)
                .stroke(Stroke::new(1.0, palette.line)),
        )
        .show(ctx, |ui| {
            ui.set_width(size.x);
            ui.set_height(size.y);
            ui.horizontal(|ui| {
                ui.set_height(30.0);
                ui.allocate_ui(vec2((size.x - 50.0).max(0.0), 30.0), |ui| {
                    ui.add(
                        egui::Label::new(RichText::new(&view.title).font(semibold(19.0)))
                            .truncate(),
                    )
                    .on_hover_text(&view.title);
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if kit::glyph_button(ui, theme::icon::CLOSE, "Close (Esc)").clicked() {
                        ui.close();
                    }
                });
            });
            ui.add(
                egui::Label::new(
                    RichText::new(format!("{}  ·  {name}", t("Snapshot")))
                        .font(regular(12.5))
                        .color(palette.ink_soft),
                )
                .truncate(),
            )
            .on_hover_text(name.as_str());
            ui.add_space(6.0);
            kit::rule(ui);
            ui.add_space(6.0);
            (view.draw)(ui, &mut view.cursor);
        });
    if modal.should_close() {
        ctx.data_mut(|data| data.remove::<View>(id()));
    } else {
        ctx.data_mut(|data| data.insert_temp(id(), view));
    }
}

#[derive(Clone, Copy)]
pub enum Unit {
    Percent,
    Milliseconds,
    Rate,
    PerSecond,
    Celsius,
    Watts,
    Rpm,
}

impl Unit {
    pub fn format(self, value: f32) -> String {
        if !value.is_finite() {
            return "–".to_owned();
        }
        let number = decimal(value, 2);
        match self {
            Self::Percent => format!("{number} %"),
            Self::Milliseconds => format!("{number} ms"),
            Self::Rate => format!("{}/s", theme::bytes(value.into())),
            Self::PerSecond => format!("{number}/s"),
            Self::Celsius => format!("{number} °C"),
            Self::Watts => format!("{number} W"),
            Self::Rpm => format!("{value:.0} rpm"),
        }
    }
}

pub struct Series {
    pub label: String,
    pub color: Color32,
    pub samples: Vec<(u64, f32)>,
}

pub struct Mark {
    pub start: u64,
    pub end: u64,
    pub color: Color32,
    pub label: String,
}

pub struct Plot {
    pub range: TimeRange,
    pub unit: Unit,
    pub max: f32,
    pub threshold: Option<f32>,
    pub series: Vec<Series>,
    pub marks: Vec<Mark>,
    pub gap_ms: u64,
    pub note: Option<String>,
    pub source: Option<String>,
    pub response_ms: Vec<(u64, f32)>,
}

impl Plot {
    pub fn new(range: TimeRange, unit: Unit, max: f32, series: Series) -> Self {
        Self {
            range,
            unit,
            max,
            threshold: None,
            series: vec![series],
            marks: Vec::new(),
            gap_ms: charts::GAP_MS,
            note: None,
            source: None,
            response_ms: Vec::new(),
        }
    }

    pub fn frames(
        frames: &[Frame],
        range: TimeRange,
        value: &dyn Fn(&Frame) -> f32,
        color: Color32,
        unit: Unit,
        max: f32,
    ) -> Self {
        let start = frames.partition_point(|f| f.time_ms < range.from_ms);
        let samples = frames[start..]
            .iter()
            .take_while(|f| f.time_ms <= range.to_ms)
            .map(|f| (f.time_ms, value(f)))
            .collect();
        Self::new(
            range,
            unit,
            max,
            Series {
                samples,
                color,
                label: String::new(),
            },
        )
    }

    pub fn open(mut self, ui: &egui::Ui, title: &str, cursor: Option<u64>) {
        let peak = self
            .series
            .iter()
            .flat_map(|s| &s.samples)
            .filter(|p| p.1.is_finite())
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .copied();
        self.max = self.max.max(peak.map_or(0.0, |p| p.1)).max(0.001);
        // The small chart reads the frame at or before the page cursor.
        let cursor = cursor
            .filter(|time| (self.range.from_ms..=self.range.to_ms).contains(time))
            .map(|time| {
                self.series[0]
                    .samples
                    .iter()
                    .rev()
                    .find(|(at, _)| *at <= time)
                    .filter(|(at, _)| time - at <= self.gap_ms)
                    .map_or(time, |sample| sample.0)
            });
        open(ui, title, cursor, self.source.take(), move |ui, cursor| {
            self.draw(ui, cursor, peak)
        });
    }

    fn draw(&self, ui: &mut egui::Ui, cursor: &mut Option<u64>, peak: Option<(u64, f32)>) {
        if let Some(note) = &self.note {
            crate::history::incomplete(ui, note);
        }
        let palette = colors(ui.ctx());
        let (rect, response) = ui.allocate_exact_size(
            ui.available_size().max(vec2(1.0, 1.0)),
            Sense::click_and_drag(),
        );
        let painter = ui.painter_at(rect);
        let plot = Rect::from_min_max(rect.min + vec2(98.0, 50.0), rect.max - vec2(10.0, 62.0));
        if !plot.is_positive() {
            return;
        }
        let range = self.range;
        painter.rect_filled(plot, 4.0, palette.sunken);
        let steps = ((plot.height() / 60.0) as usize).clamp(2, 8);
        for i in 0..=steps {
            let share = i as f32 / steps as f32;
            let y = plot.bottom() - share * plot.height();
            painter.hline(plot.x_range(), y, Stroke::new(1.0, palette.line));
            painter.text(
                pos2(plot.left() - 10.0, y),
                Align2::RIGHT_CENTER,
                self.unit.format(self.max * share),
                regular(12.0),
                palette.ink_soft,
            );
        }
        let ticks = ((plot.width() / 115.0) as u64)
            .clamp(1, 10)
            .min(range.seconds().max(1));
        for i in 0..=ticks {
            let time = range.from_ms + (range.to_ms.saturating_sub(range.from_ms)) * i / ticks;
            let x = range.x(plot, time);
            painter.vline(x, plot.y_range(), Stroke::new(1.0, palette.line));
            let align = if i == 0 {
                Align2::LEFT_TOP
            } else if i == ticks {
                Align2::RIGHT_TOP
            } else {
                Align2::CENTER_TOP
            };
            painter.text(
                pos2(x, plot.bottom() + 10.0),
                align,
                theme::clock(time),
                regular(12.0),
                palette.ink_soft,
            );
            if range.from_ms == range.to_ms {
                break;
            }
        }
        for mark in &self.marks {
            if mark.end < range.from_ms || mark.start > range.to_ms {
                continue;
            }
            let x = range.x(plot, mark.start).min(plot.right() - 2.0);
            let end = range.x(plot, mark.end.min(range.to_ms)).max(x + 2.0);
            let span = Rect::from_min_max(pos2(x, plot.top()), pos2(end, plot.bottom()));
            painter.rect_filled(span, 0.0, with_alpha(mark.color, 32));
            painter.hline(
                span.x_range(),
                plot.bottom() + 2.0,
                Stroke::new(4.0, mark.color),
            );
            if response
                .hover_pos()
                .is_some_and(|p| span.expand(3.0).contains(p))
            {
                response.clone().on_hover_text_at_pointer(&mark.label);
            }
        }
        if let Some(threshold) = self.threshold {
            let y = plot.bottom() - plot.height() * threshold / self.max;
            painter.add(Shape::dashed_line(
                &[pos2(plot.left(), y), pos2(plot.right(), y)],
                Stroke::new(1.0, palette.warning),
                5.0,
                4.0,
            ));
        }
        for series in &self.series {
            let mut points = Vec::new();
            let mut last = 0;
            for &(time, value) in &series.samples {
                if !value.is_finite() || time.saturating_sub(last) > self.gap_ms {
                    charts::draw_segment(&painter, plot, std::mem::take(&mut points), series.color);
                }
                if value.is_finite() {
                    points.push(pos2(
                        range.x(plot, time),
                        plot.bottom() - plot.height() * (value / self.max).clamp(0.0, 1.0),
                    ));
                }
                last = time;
            }
            charts::draw_segment(&painter, plot, points, series.color);
        }
        let Some(peak) = peak else {
            painter.text(
                plot.center(),
                Align2::CENTER_CENTER,
                t("No data in this period"),
                regular(15.0),
                palette.ink_soft,
            );
            return;
        };
        if self.series.len() == 1 && rect.width() > 520.0 {
            let text = format!(
                "{}  {}  ·  {}",
                t("Peak"),
                self.unit.format(peak.1),
                theme::clock(peak.0)
            );
            let bounds =
                Rect::from_min_size(rect.right_top() - vec2(235.0, 0.0), vec2(235.0, 28.0));
            let button = ui.interact(bounds, response.id.with("peak"), Sense::click());
            painter.rect_filled(
                bounds,
                4.0,
                if button.hovered() {
                    palette.raised_more
                } else {
                    palette.raised
                },
            );
            painter.text(
                bounds.center(),
                Align2::CENTER_CENTER,
                &text,
                semibold(13.0),
                palette.ink,
            );
            kit::describe(ui, &button, &text);
            if button
                .on_hover_text(t("Select peak"))
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked()
            {
                *cursor = Some(peak.0);
            }
        }
        let time = self.inspect(ui, &response, plot, cursor);
        let x = range.x(plot, time);
        painter.vline(
            x,
            plot.y_range(),
            Stroke::new(
                1.0,
                if cursor.is_some() {
                    palette.accent
                } else {
                    palette.ink_soft
                },
            ),
        );
        let mut left = painter
            .text(
                rect.min + vec2(0.0, 14.0),
                Align2::LEFT_CENTER,
                theme::clock(time),
                semibold(16.0),
                palette.ink,
            )
            .right()
            + 22.0;
        for series in &self.series {
            let value = series
                .samples
                .iter()
                .find(|p| p.0 == time)
                .map_or(f32::NAN, |p| p.1);
            if value.is_finite() {
                let point = pos2(x, plot.bottom() - plot.height() * value / self.max);
                painter.circle(point, 4.5, series.color, Stroke::new(1.5, palette.ink));
            }
            painter.circle_filled(pos2(left, rect.top() + 14.0), 4.0, series.color);
            left = painter
                .text(
                    pos2(left + 10.0, rect.top() + 14.0),
                    Align2::LEFT_CENTER,
                    format!("{} {}", series.label, self.unit.format(value)),
                    semibold(16.0),
                    palette.ink,
                )
                .right()
                + 22.0;
        }
        if !self.response_ms.is_empty() && rect.right() - left > 290.0 {
            let ms = self
                .response_ms
                .iter()
                .find(|p| p.0 == time)
                .map_or(f32::NAN, |p| p.1);
            painter.text(
                pos2(rect.right(), rect.top() + 14.0),
                Align2::RIGHT_CENTER,
                format!(
                    "{}  {}",
                    t("Response time (1 min maximum)"),
                    Unit::Milliseconds.format(ms)
                ),
                regular(13.0),
                palette.ink_soft,
            );
        }
        painter.text(
            rect.left_bottom(),
            Align2::LEFT_BOTTOM,
            t(if cursor.is_some() {
                "Double-click to unpin · Left / Right to step through samples"
            } else {
                "Click to pin a sample · Left / Right to step through samples"
            }),
            regular(12.5),
            palette.ink_soft,
        );
    }
    /// The cursor belongs to this snapshot. Always step from the displayed sample,
    /// even if the click fell between two frames. Don't snap across large gaps.
    fn inspect(
        &self,
        ui: &egui::Ui,
        response: &egui::Response,
        plot: Rect,
        cursor: &mut Option<u64>,
    ) -> u64 {
        let samples = &self.series[0].samples;
        let pointer = response
            .hover_pos()
            .filter(|p| plot.contains(*p))
            .map(|p| self.range.time(plot, p.x));
        if response.double_clicked() {
            *cursor = None;
        } else if (response.clicked() || response.dragged()) && pointer.is_some() {
            *cursor = pointer;
        }
        let time = cursor
            .or(pointer)
            .unwrap_or_else(|| samples.last().map_or(self.range.to_ms, |p| p.0));
        let time = samples
            .iter()
            .min_by_key(|p| p.0.abs_diff(time))
            .filter(|p| p.0.abs_diff(time) <= self.gap_ms / 2)
            .map_or(time, |p| p.0);
        let step = ui.input(|i| {
            if i.key_pressed(egui::Key::ArrowLeft) {
                samples.partition_point(|p| p.0 < time).checked_sub(1)
            } else if i.key_pressed(egui::Key::ArrowRight) {
                Some(samples.partition_point(|p| p.0 <= time))
            } else {
                None
            }
        });
        if let Some(p) = step.and_then(|i| samples.get(i)) {
            *cursor = Some(p.0);
        } else if cursor.is_some() {
            *cursor = Some(time);
        }
        cursor.unwrap_or(time)
    }
}

/// Sparkline values are indexed by sample. Recover their original time stamps
/// from the same cursor-relative slice used by the process and system bars.
pub fn spark(
    ui: &egui::Ui,
    app: &crate::app::App,
    title: &str,
    values: &[f32],
    color: Color32,
    unit: Unit,
    floor: f32,
) {
    let end = app.data.index_at(app.cursor_ms).map_or(0, |i| i + 1);
    let frames = &app.data.source_frames()[end.saturating_sub(values.len())..end];
    let range = TimeRange {
        from_ms: frames.first().map_or(0, |f| f.time_ms),
        to_ms: frames.last().map_or(0, |f| f.time_ms),
    };
    let samples = frames
        .iter()
        .zip(values)
        .map(|(f, v)| (f.time_ms, *v))
        .collect();
    Plot::new(
        range,
        unit,
        floor,
        Series {
            samples,
            color,
            label: String::new(),
        },
    )
    .open(ui, title, app.cursor_ms);
}

/// Static proportions retain the same denominator as the small bars.
pub fn bars(
    ui: &egui::Ui,
    app: &crate::app::App,
    title: &str,
    items: Vec<(String, String, f32, Color32)>,
) {
    // A cursor between samples displays the preceding frame. Keep that
    // frame's timestamp with the values even while live capture advances.
    let time = app
        .data
        .index_at(app.cursor_ms)
        .map(|i| app.data.source_frames()[i].time_ms);
    bars_from(ui, title, Some(source_label(app, time)), items);
}

pub fn bars_from(
    ui: &egui::Ui,
    title: &str,
    source: Option<String>,
    items: Vec<(String, String, f32, Color32)>,
) {
    open(ui, title, None, source, move |ui, _| {
        let line_height = (ui.available_height() / items.len().max(1) as f32).clamp(55.0, 126.0);
        ui.add_space(((ui.available_height() - line_height * items.len() as f32) / 2.0).max(0.0));
        egui::ScrollArea::vertical().show(ui, |ui| {
            for (name, value, share, color) in &items {
                let (rect, _) = ui.allocate_exact_size(
                    vec2(ui.available_width(), line_height - 6.0),
                    Sense::hover(),
                );
                let painter = ui.painter_at(rect);
                let label = painter.text(
                    rect.right_top(),
                    Align2::RIGHT_TOP,
                    value,
                    semibold(16.0),
                    colors(ui.ctx()).ink,
                );
                painter
                    .with_clip_rect(
                        Rect::from_min_max(rect.min, pos2(label.left() - 8.0, rect.bottom()))
                            .intersect(ui.clip_rect()),
                    )
                    .text(
                        rect.min,
                        Align2::LEFT_TOP,
                        name,
                        semibold(16.0),
                        colors(ui.ctx()).ink_soft,
                    );
                charts::draw_bar(
                    &painter,
                    Rect::from_min_max(
                        rect.min + vec2(0.0, 28.0),
                        rect.max - vec2(0.0, line_height * 0.18),
                    ),
                    *share,
                    *color,
                );
            }
        });
    });
}
