//! Time series and sparklines. Keep the worst value per pixel over long intervals so short spikes
//! stay visible.

use crate::chart_view::{Mark, Plot, Unit};
use eframe::egui::{self, Align2, Color32, CornerRadius, Pos2, Rect, Shape, Stroke, pos2};
use mon_model::Frame;

use crate::theme::{colors, regular, semibold, with_alpha};

/// A gap this long breaks the line, for example during a system freeze.
pub const GAP_MS: u64 = 4_000;

#[derive(Clone, Copy)]
pub struct TimeRange {
    pub from_ms: u64,
    pub to_ms: u64,
}

impl TimeRange {
    pub fn x(&self, area: Rect, time_ms: u64) -> f32 {
        let span = self.to_ms.saturating_sub(self.from_ms).max(1) as f32;
        area.left() + (time_ms.saturating_sub(self.from_ms)) as f32 / span * area.width()
    }

    pub fn time(&self, area: Rect, x: f32) -> u64 {
        let share = ((x - area.left()) / area.width()).clamp(0.0, 1.0);
        self.from_ms + (share * self.to_ms.saturating_sub(self.from_ms) as f32) as u64
    }

    pub fn seconds(&self) -> u64 {
        self.to_ms.saturating_sub(self.from_ms) / 1000
    }
}

/// Keep the worst value per pixel column and preserve gaps.
fn columns(
    frames: &[Frame],
    range: TimeRange,
    area: Rect,
    value: &dyn Fn(&Frame) -> f32,
) -> Vec<Vec<Pos2>> {
    let start = frames.partition_point(|frame| frame.time_ms < range.from_ms);
    let mut segments: Vec<Vec<Pos2>> = Vec::new();
    let mut current: Vec<(f32, f32)> = Vec::new();
    let mut last_time = 0u64;
    // The view usually starts between samples. Clip valid segments to the boundary to avoid an
    // empty first interval.
    if start > 0
        && let Some(next) = frames.get(start)
        && next.time_ms > range.from_ms
        && next.time_ms <= range.to_ms
    {
        let previous = &frames[start - 1];
        let elapsed = next.time_ms.saturating_sub(previous.time_ms);
        let from = value(previous);
        let to = value(next);
        if elapsed <= GAP_MS && from.is_finite() && to.is_finite() {
            let share = (range.from_ms - previous.time_ms) as f32 / elapsed as f32;
            current.push((area.left(), from + share * (to - from)));
            last_time = range.from_ms;
        }
    }
    for frame in &frames[start..] {
        if frame.time_ms > range.to_ms {
            break;
        }
        if !current.is_empty() && frame.time_ms.saturating_sub(last_time) > GAP_MS {
            segments.push(current.drain(..).map(|(x, y)| pos2(x, y)).collect());
        }
        last_time = frame.time_ms;
        let x = range.x(area, frame.time_ms);
        let amount = value(frame);
        if !amount.is_finite() {
            if !current.is_empty() {
                segments.push(current.drain(..).map(|(x, y)| pos2(x, y)).collect());
            }
            continue;
        }
        match current.last_mut() {
            // Keep the higher value within a pixel column.
            Some((last_x, last_value)) if (x - *last_x).abs() < 1.0 => {
                *last_value = last_value.max(amount);
            }
            _ => current.push((x, amount)),
        }
    }
    if !current.is_empty() {
        segments.push(current.into_iter().map(|(x, y)| pos2(x, y)).collect());
    }
    segments
}

/// Rounded scale maximum for unbounded values.
pub fn auto_max(
    frames: &[Frame],
    range: TimeRange,
    value: &dyn Fn(&Frame) -> f32,
    floor: f32,
) -> f32 {
    let start = frames.partition_point(|frame| frame.time_ms < range.from_ms);
    let peak = frames[start..]
        .iter()
        .take_while(|frame| frame.time_ms <= range.to_ms)
        .map(value)
        .fold(floor, f32::max);
    // Round to 1, 2 or 5 times a power of ten.
    let magnitude = 10f32.powf(peak.log10().floor());
    for factor in [1.0, 2.0, 5.0, 10.0] {
        if peak <= factor * magnitude {
            return factor * magnitude;
        }
    }
    peak
}

pub struct Track<'a> {
    pub unit: Unit,
    pub title: &'a str,
    pub value_text: String,
    pub color: Color32,
    pub max: f32,
    /// Scale endpoint label. `None` for self-explanatory percentage scales.
    pub scale_text: Option<String>,
    pub value: &'a dyn Fn(&Frame) -> f32,
    /// Threshold line marking unusually high values.
    pub threshold: Option<f32>,
}

impl Track<'_> {
    fn snapshot(&self, frames: &[Frame], range: TimeRange) -> Plot {
        let mut detail = Plot::frames(frames, range, self.value, self.color, self.unit, self.max);
        detail.threshold = self.threshold;
        detail
    }
}

/// Shared performance chart with header, scale, grid, time axis and time selection. Leave gaps for
/// missing samples.
#[allow(clippy::too_many_arguments)]
pub fn panel(
    ui: &mut egui::Ui,
    track: &Track,
    frames: &[Frame],
    range: TimeRange,
    cursor: Option<u64>,
    live: bool,
    height: f32,
    context: &str,
    empty_text: &str,
) -> TrackInput {
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), height),
        egui::Sense::click_and_drag(),
    );
    let painter = ui.painter_at(rect);
    let palette = colors(ui.ctx());
    painter.rect_filled(rect, 9.0, palette.raised);
    painter.rect_stroke(
        rect,
        9.0,
        Stroke::new(1.0, palette.line),
        egui::StrokeKind::Inside,
    );
    painter.text(
        pos2(rect.left() + 14.0, rect.top() + 12.0),
        Align2::LEFT_TOP,
        crate::i18n::t(track.title),
        semibold(14.0),
        palette.ink,
    );
    painter.text(
        pos2(rect.right() - 42.0, rect.top() + 10.0),
        Align2::RIGHT_TOP,
        &track.value_text,
        semibold(19.0),
        track.color,
    );
    let plot = Rect::from_min_max(
        pos2(rect.left() + 14.0, rect.top() + 43.0),
        pos2(rect.right() - 14.0, rect.bottom() - 25.0),
    );
    painter.rect_filled(plot, 3.0, palette.sunken);
    for step in 0..=4 {
        let y = plot.top() + plot.height() * step as f32 / 4.0;
        painter.line_segment(
            [pos2(plot.left(), y), pos2(plot.right(), y)],
            Stroke::new(1.0, with_alpha(track.color, 23)),
        );
    }
    for step in 0..=8 {
        let x = plot.left() + plot.width() * step as f32 / 8.0;
        painter.line_segment(
            [pos2(x, plot.top()), pos2(x, plot.bottom())],
            Stroke::new(1.0, with_alpha(track.color, 23)),
        );
    }
    if let Some(threshold) = track.threshold {
        let y = plot.bottom() - (threshold / track.max.max(0.001)).clamp(0.0, 1.0) * plot.height();
        painter.add(Shape::dashed_line(
            &[pos2(plot.left(), y), pos2(plot.right(), y)],
            Stroke::new(1.0, palette.ink_faint),
            4.0,
            4.0,
        ));
    }
    draw_series(
        &painter,
        plot,
        frames,
        range,
        track.value,
        track.max,
        track.color,
    );
    let scale = track
        .scale_text
        .clone()
        .unwrap_or_else(|| format!("{:.0} %", track.max));
    painter.text(
        pos2(plot.left() + 4.0, plot.top() + 3.0),
        Align2::LEFT_TOP,
        scale,
        regular(10.5),
        palette.ink_faint,
    );
    draw_axis(&painter, plot, plot.bottom() + 4.0, range, live);
    if track.value_text.is_empty() || track.value_text == "–" {
        painter.text(
            plot.center(),
            Align2::CENTER_CENTER,
            crate::i18n::t(empty_text),
            regular(12.0),
            palette.ink_soft,
        );
    }
    if let Some(time) = cursor.filter(|time| *time >= range.from_ms && *time <= range.to_ms) {
        let x = range.x(plot, time);
        painter.line_segment(
            [pos2(x, plot.top()), pos2(x, plot.bottom())],
            Stroke::new(1.0, palette.ink),
        );
    }
    if let Some(pointer) = response
        .hover_pos()
        .filter(|pointer| plot.contains(*pointer))
    {
        let time = range.time(plot, pointer.x);
        let value = frames
            .partition_point(|frame| frame.time_ms <= time)
            .checked_sub(1)
            .and_then(|index| frames.get(index))
            .filter(|frame| time.saturating_sub(frame.time_ms) <= GAP_MS)
            .map(track.value)
            .filter(|value| value.is_finite());
        response.clone().on_hover_text_at_pointer(format!(
            "{}: {}",
            crate::i18n::t(track.title),
            value.map_or_else(|| "–".to_string(), |v| track.unit.format(v))
        ));
    }
    if crate::kit::expand_button(ui, rect.shrink(10.0), crate::i18n::t(track.title)) {
        let title = if context.is_empty() {
            crate::i18n::t(track.title).to_owned()
        } else {
            format!("{} · {context}", crate::i18n::t(track.title))
        };
        track.snapshot(frames, range).open(ui, &title, cursor);
    }
    crate::kit::describe(
        ui,
        &response,
        &format!("{}: {}", crate::i18n::t(track.title), track.value_text),
    );
    TrackInput {
        set_cursor: response
            .interact_pointer_pos()
            .filter(|p| plot.contains(*p))
            .filter(|_| response.clicked() || response.dragged())
            .map(|p| range.time(plot, p.x)),
        clear_cursor: response.double_clicked(),
        plot: Some(plot),
    }
}

/// Draw one series.
pub fn draw_track(
    painter: &egui::Painter,
    label_area: Rect,
    plot: Rect,
    track: &Track,
    frames: &[Frame],
    range: TimeRange,
) {
    painter.text(
        pos2(label_area.left(), label_area.top() + 5.0),
        Align2::LEFT_TOP,
        crate::i18n::t(track.title),
        semibold(12.5),
        colors(painter.ctx()).ink,
    );
    painter.text(
        pos2(label_area.left(), label_area.top() + 23.0),
        Align2::LEFT_TOP,
        &track.value_text,
        regular(12.5),
        colors(painter.ctx()).ink_soft,
    );
    painter.line_segment(
        [
            pos2(plot.left(), plot.bottom()),
            pos2(plot.right(), plot.bottom()),
        ],
        Stroke::new(1.0, colors(painter.ctx()).line),
    );

    let scale = |value: f32| plot.bottom() - (value / track.max).clamp(0.0, 1.0) * plot.height();
    if let Some(threshold) = track.threshold {
        let y = scale(threshold);
        painter.add(Shape::dashed_line(
            &[pos2(plot.left(), y), pos2(plot.right(), y)],
            Stroke::new(1.0, colors(painter.ctx()).ink_faint),
            4.0,
            4.0,
        ));
    }

    draw_series(
        painter,
        plot,
        frames,
        range,
        track.value,
        track.max,
        track.color,
    );
    if let Some(text) = &track.scale_text {
        // Give the label a background to keep the curve and threshold line clear of its text.
        let galley =
            painter.layout_no_wrap(text.clone(), regular(10.5), colors(painter.ctx()).ink_faint);
        let position = pos2(plot.left() + 3.0, plot.top() - 1.0);
        painter.rect_filled(
            Rect::from_min_size(position, galley.size()).expand(1.0),
            CornerRadius::same(2),
            colors(painter.ctx()).surface,
        );
        painter.galley(position, galley, colors(painter.ctx()).ink_faint);
    }
}

/// Draw an unlabeled curve with accurate timing and gaps for unavailable values.
pub fn draw_series(
    painter: &egui::Painter,
    plot: Rect,
    frames: &[Frame],
    range: TimeRange,
    value: &dyn Fn(&Frame) -> f32,
    max: f32,
    color: Color32,
) {
    let painter = painter.with_clip_rect(plot.intersect(painter.clip_rect()));
    let scale =
        |value: f32| plot.bottom() - (value / max.max(0.001)).clamp(0.0, 1.0) * plot.height();
    for segment in columns(frames, range, plot, value) {
        let points: Vec<Pos2> = segment
            .iter()
            .map(|point| pos2(point.x, scale(point.y)))
            .collect();
        draw_segment(&painter, plot, points, color);
    }
}

pub fn draw_segment(painter: &egui::Painter, plot: Rect, points: Vec<Pos2>, color: Color32) {
    if points.is_empty() {
        return;
    }
    // Fade the fill from strong at the curve to almost transparent at the bottom.
    let (top, bottom) = if painter.ctx().theme() == egui::Theme::Light {
        (with_alpha(color, 78), with_alpha(color, 12))
    } else {
        (with_alpha(color, 64), with_alpha(color, 10))
    };
    let mut mesh = egui::Mesh::default();
    for (index, point) in points.iter().enumerate() {
        mesh.colored_vertex(*point, top);
        mesh.colored_vertex(pos2(point.x, plot.bottom()), bottom);
        if index > 0 {
            let base = index as u32 * 2;
            mesh.add_triangle(base - 2, base - 1, base);
            mesh.add_triangle(base - 1, base, base + 1);
        }
    }
    painter.add(Shape::mesh(mesh));
    if points.len() >= 2 {
        painter.add(Shape::line(points, Stroke::new(1.75, color)));
    } else if let Some(point) = points.first() {
        painter.circle_filled(*point, 1.5, color);
    }
}

/// Axis label relative to the end of the range.
pub fn draw_axis(painter: &egui::Painter, plot: Rect, y: f32, range: TimeRange, live: bool) {
    let span = range.seconds().max(1);
    let step = [10u64, 30, 60, 120, 300, 600, 1800, 3600]
        .into_iter()
        .find(|step| span / step <= 6)
        .unwrap_or(3600);
    let mut back = 0;
    let mut next_label = plot.right() + 5.0;
    while back <= span {
        let time = range.to_ms.saturating_sub(back * 1000);
        let x = range.x(plot, time);
        let text = if back == 0 && live {
            crate::i18n::t("now").to_string()
        } else if back == 0 {
            crate::i18n::t("end").to_string()
        } else if back >= 3600 {
            format!("−{} h", back / 3600)
        } else if back >= 60 {
            format!("−{} min", back / 60)
        } else {
            format!("−{back} s")
        };
        let color = colors(painter.ctx()).ink_soft;
        let galley = painter.layout_no_wrap(text, regular(11.0), color);
        let left = (x - galley.size().x / 2.0).clamp(
            plot.left(),
            (plot.right() - galley.size().x).max(plot.left()),
        );
        if left + galley.size().x + 4.0 <= next_label {
            painter.galley(pos2(left, y), galley, color);
            next_label = left;
        }
        back += step;
    }
}

pub fn draw_sparkline(
    painter: &egui::Painter,
    area: Rect,
    values: &[f32],
    max: f32,
    color: Color32,
) {
    if values.len() < 2 {
        return;
    }
    let scale = values.iter().copied().fold(max, f32::max).max(0.001);
    let step = area.width() / (values.len() - 1) as f32;
    let points: Vec<Pos2> = values
        .iter()
        .enumerate()
        .map(|(index, value)| {
            pos2(
                area.left() + step * index as f32,
                area.bottom() - (value / scale).clamp(0.0, 1.0) * area.height(),
            )
        })
        .collect();
    if points.iter().all(|p| p.y.is_finite()) {
        painter.add(Shape::line(points, Stroke::new(1.25, color)));
        return;
    }
    for run in points.split(|point| !point.y.is_finite()) {
        if run.len() >= 2 {
            painter.add(Shape::line(run.to_vec(), Stroke::new(1.25, color)));
        } else if let Some(point) = run.first() {
            painter.circle_filled(*point, 1.0, color);
        }
    }
}

/// Horizontal bar showing a proportion.
pub fn draw_bar(painter: &egui::Painter, area: Rect, share: f32, color: Color32) {
    painter.rect_filled(
        area,
        CornerRadius::same(2),
        with_alpha(colors(painter.ctx()).line, 200),
    );
    let filled = Rect::from_min_max(
        area.min,
        pos2(
            area.left() + area.width() * share.clamp(0.0, 1.0),
            area.bottom(),
        ),
    );
    painter.rect_filled(filled, CornerRadius::same(2), color);
}

/// Draw stacked series with an axis and cursor. Return the times selected by clicks and drags.
#[allow(clippy::too_many_arguments)]
pub fn track_stack(
    ui: &mut egui::Ui,
    tracks: &[Track],
    frames: &[Frame],
    range: TimeRange,
    cursor: Option<u64>,
    live: bool,
    label_width: f32,
    track_height: f32,
    incident: Option<(u64, u64, Color32)>,
) -> TrackInput {
    let width = ui.available_width();
    let height = track_height * tracks.len() as f32 + 18.0;
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::click_and_drag());
    let painter = ui.painter_at(rect);
    let plot = Rect::from_min_max(
        pos2(rect.left() + label_width, rect.top()),
        pos2(rect.right(), rect.bottom() - 18.0),
    );
    for (position, track) in tracks.iter().enumerate() {
        let top = rect.top() + track_height * position as f32;
        let label = Rect::from_min_size(
            pos2(rect.left(), top),
            egui::vec2(label_width, track_height),
        );
        let area = Rect::from_min_max(
            pos2(plot.left(), top + 4.0),
            pos2(plot.right(), top + track_height - 5.0),
        );
        draw_track(&painter, label, area, track, frames, range);
        if crate::kit::expand_button(ui, label.shrink(3.0), crate::i18n::t(track.title)) {
            let mut detail = track.snapshot(frames, range);
            if let Some((start, end, color)) = incident {
                detail.marks.push(Mark {
                    start,
                    end,
                    color,
                    label: crate::i18n::t("Incident").into(),
                });
            }
            detail.open(ui, crate::i18n::t(track.title), cursor);
        }
    }
    draw_axis(&painter, plot, plot.bottom() + 3.0, range, live);
    if let Some(pointer) = response.hover_pos()
        && plot.contains(pointer)
    {
        painter.line_segment(
            [pos2(pointer.x, plot.top()), pos2(pointer.x, plot.bottom())],
            Stroke::new(1.0, with_alpha(colors(ui.ctx()).ink, 70)),
        );
    }
    if let Some(cursor) = cursor {
        let x = range.x(plot, cursor);
        painter.line_segment(
            [pos2(x, plot.top()), pos2(x, plot.bottom())],
            Stroke::new(1.5, colors(ui.ctx()).ink),
        );
    }
    let mut input = TrackInput {
        plot: Some(plot),
        ..TrackInput::default()
    };
    if let Some(pointer) = response.interact_pointer_pos()
        && plot.contains(pointer)
        && (response.dragged() || response.clicked())
    {
        input.set_cursor = Some(range.time(plot, pointer.x));
    }
    input.clear_cursor = response.double_clicked();
    input
}

#[derive(Default)]
pub struct TrackInput {
    pub set_cursor: Option<u64>,
    pub clear_cursor: bool,
    /// Plot area for overlays.
    pub plot: Option<Rect>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clips_a_valid_segment_to_the_left_edge_without_filling_real_gaps() {
        let mut frames: Vec<_> = [(9_500, 10.0), (10_500, 30.0), (11_500, 50.0)]
            .into_iter()
            .map(|(time_ms, cpu_percent)| Frame {
                time_ms,
                system: mon_model::SystemMetric {
                    cpu_percent,
                    ..Default::default()
                },
                ..Default::default()
            })
            .collect();
        let range = TimeRange {
            from_ms: 10_000,
            to_ms: 12_000,
        };
        let area = Rect::from_min_size(pos2(20.0, 0.0), egui::vec2(200.0, 100.0));
        let values = |f: &Frame| f.system.cpu_percent;
        assert_eq!(
            columns(&frames, range, area, &values)[0][0],
            pos2(20.0, 20.0)
        );

        frames[0].system.cpu_percent = f32::NAN;
        assert_eq!(
            columns(&frames, range, area, &values)[0][0],
            pos2(70.0, 30.0)
        );
        frames[0].system.cpu_percent = 10.0;
        frames[0].time_ms = 5_000;
        assert_eq!(
            columns(&frames, range, area, &values)[0][0],
            pos2(70.0, 30.0)
        );

        // Without an earlier sample, never extrapolate before recording began.
        assert_eq!(
            columns(&frames[1..], range, area, &values)[0][0],
            pos2(70.0, 30.0)
        );
    }

    #[test]
    fn missing_sensor_values_and_time_gaps_do_not_become_zero_lines() {
        let frames: Vec<_> = [
            (1000, Some(20.0)),
            (2000, None),
            (3000, Some(40.0)),
            (9000, Some(50.0)),
        ]
        .into_iter()
        .map(|(time_ms, temperature)| Frame {
            time_ms,
            system: mon_model::SystemMetric {
                thermal_zone_c: temperature,
                ..Default::default()
            },
            ..Default::default()
        })
        .collect();
        let segments = columns(
            &frames,
            TimeRange {
                from_ms: 1000,
                to_ms: 9000,
            },
            Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(800.0, 100.0)),
            &|frame| frame.system.thermal_zone_c.unwrap_or(f32::NAN),
        );
        assert_eq!(segments.len(), 3);
        assert_eq!(
            segments
                .iter()
                .flatten()
                .map(|point| point.y)
                .collect::<Vec<_>>(),
            vec![20.0, 40.0, 50.0]
        );
    }
}
