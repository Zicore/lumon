//! Two-level squarified treemap for disk space, memory and similar metrics. Keep rectangles close
//! to square for readability.

use eframe::egui::{self, Align2, Color32, CornerRadius, Rect, Sense, Stroke, pos2, vec2};

use crate::theme::{colors, regular, semibold, with_alpha};

pub struct Tile<T> {
    pub item: T,
    pub rect: Rect,
}

/// Worst aspect ratio in a row for a given short edge.
fn worst_ratio(sizes: &[f64], short_side: f64) -> f64 {
    let sum: f64 = sizes.iter().sum();
    if sum <= 0.0 || short_side <= 0.0 {
        return f64::INFINITY;
    }
    let max = sizes.iter().copied().fold(f64::MIN, f64::max);
    let min = sizes.iter().copied().fold(f64::MAX, f64::min);
    let side_squared = short_side * short_side;
    let sum_squared = sum * sum;
    (side_squared * max / sum_squared).max(sum_squared / (side_squared * min))
}

/// Lay out positive values sorted in descending order.
pub fn layout<T: Copy>(items: &[(T, f64)], area: Rect) -> Vec<Tile<T>> {
    let total: f64 = items.iter().map(|(_, value)| *value).sum();
    let width = f64::from(area.width());
    let height = f64::from(area.height());
    if total <= 0.0 || width <= 0.0 || height <= 0.0 {
        return Vec::new();
    }
    let scale = width * height / total;
    let mut tiles = Vec::with_capacity(items.len());
    let (mut left, mut top, mut right, mut bottom) = (
        f64::from(area.left()),
        f64::from(area.top()),
        f64::from(area.right()),
        f64::from(area.bottom()),
    );
    let mut index = 0;
    while index < items.len() {
        let free_width = right - left;
        let free_height = bottom - top;
        let short = free_width.min(free_height);
        if short <= 0.0 {
            break;
        }
        let mut row: Vec<f64> = vec![items[index].1 * scale];
        let mut end = index + 1;
        while end < items.len() {
            let next = items[end].1 * scale;
            let mut candidate = row.clone();
            candidate.push(next);
            if worst_ratio(&candidate, short) > worst_ratio(&row, short) {
                break;
            }
            row = candidate;
            end += 1;
        }
        let row_area: f64 = row.iter().sum();
        if free_width >= free_height {
            // Place the row as a column on the left.
            let column = row_area / free_height;
            let mut y = top;
            for (offset, size) in row.iter().enumerate() {
                let step = size / column;
                tiles.push(Tile {
                    item: items[index + offset].0,
                    rect: Rect::from_min_max(
                        pos2(left as f32, y as f32),
                        pos2((left + column) as f32, (y + step) as f32),
                    ),
                });
                y += step;
            }
            left += column;
        } else {
            let line = row_area / free_width;
            let mut x = left;
            for (offset, size) in row.iter().enumerate() {
                let step = size / line;
                tiles.push(Tile {
                    item: items[index + offset].0,
                    rect: Rect::from_min_max(
                        pos2(x as f32, top as f32),
                        pos2((x + step) as f32, (top + line) as f32),
                    ),
                });
                x += step;
            }
            top += line;
        }
        index = end;
    }
    let _ = &mut right;
    let _ = &mut bottom;
    tiles
}

/// Fixed palette for top-level items. Use color for grouping and the normal text color for labels.
const HUES: [Color32; 8] = [
    Color32::from_rgb(0x3B, 0x7E, 0xA8),
    Color32::from_rgb(0x8A, 0x5F, 0xB0),
    Color32::from_rgb(0x2F, 0x8F, 0x83),
    Color32::from_rgb(0xA8, 0x6F, 0x34),
    Color32::from_rgb(0xA3, 0x4F, 0x77),
    Color32::from_rgb(0x5E, 0x8A, 0x45),
    Color32::from_rgb(0x4F, 0x62, 0xA8),
    Color32::from_rgb(0x8E, 0x7A, 0x3B),
];
/// Stronger base colors for the light theme. Lighten the tiles and keep text dark.
const LIGHT_HUES: [Color32; 8] = [
    Color32::from_rgb(0x0E, 0xA5, 0xE9),
    Color32::from_rgb(0x8B, 0x5C, 0xF6),
    Color32::from_rgb(0x14, 0xB8, 0xA6),
    Color32::from_rgb(0xF5, 0x9E, 0x0B),
    Color32::from_rgb(0xEC, 0x48, 0x99),
    Color32::from_rgb(0x84, 0xCC, 0x16),
    Color32::from_rgb(0x63, 0x66, 0xF1),
    Color32::from_rgb(0xEA, 0xB3, 0x08),
];
/// Alternate the proportion of white in light-theme child tiles to distinguish neighbors.
const LIGHT_CHILD_WHITE: [f32; 6] = [0.36, 0.56, 0.28, 0.48, 0.32, 0.62];
/// Mix more white into light-theme parents than any child so gaps stay visible.
const LIGHT_PARENT_WHITE: f32 = 0.74;
/// Combined area for items without individual tiles.
const REST: Color32 = Color32::from_rgb(0x4A, 0x53, 0x62);
const MIN_LABEL_WIDTH: f32 = 70.0;
const MIN_LABEL_HEIGHT: f32 = 34.0;
const LABEL_ROOM: f32 = 40.0;
const MIN_INNER_SIZE: f32 = 26.0;
const MIN_INNER_LABEL: f32 = 32.0;

/// A tile without a key represents a group such as “Smaller items”.
#[derive(Clone)]
pub struct Item<K> {
    pub key: Option<K>,
    pub label: String,
    pub value: f64,
    /// Second level within the tile. If the sum falls short of `value`, leave the remainder in the
    /// base color.
    pub children: Vec<Item<K>>,
    pub fill: Fill,
}

/// Tile appearance.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Fill {
    /// Use the palette for individual items and gray for groups.
    #[default]
    Auto,
    /// Subtle background with a dashed outline for areas such as free memory.
    Subtle,
}

/// Interaction with the treemap.
pub struct Interaction<K> {
    pub clicked: Option<K>,
    pub double_clicked: Option<K>,
    /// Right-click to go up one level.
    pub back: bool,
}

/// Draw a labeled two-level treemap with hover highlighting and selection. Pass entries in
/// descending order and use `total` as the denominator for tooltip percentages.
pub fn show<K: Copy + PartialEq + Send + Sync + 'static>(
    ui: &mut egui::Ui,
    height: f32,
    items: &[Item<K>],
    total: f64,
    selected: Option<K>,
    title: &str,
    source: Option<String>,
) -> Interaction<K> {
    let (interaction, rect) = draw(ui, height, items, total, selected, true);
    if crate::kit::expand_button(ui, rect.shrink(5.0), title) {
        let snapshot = items.to_vec();
        crate::chart_view::open(ui, title, None, source, move |ui, _| {
            draw(ui, ui.available_height(), &snapshot, total, selected, false);
        });
    }
    interaction
}

fn draw<K: Copy + PartialEq>(
    ui: &mut egui::Ui,
    height: f32,
    items: &[Item<K>],
    total: f64,
    selected: Option<K>,
    interactive: bool,
) -> (Interaction<K>, Rect) {
    let value_text = crate::theme::bytes;
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(
        vec2(width, height),
        if interactive {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    let painter = ui.painter_at(rect);
    let light = ui.ctx().theme() == egui::Theme::Light;
    let tile_text = if light {
        colors(ui.ctx()).ink
    } else {
        Color32::WHITE
    };
    painter.rect_filled(rect, CornerRadius::same(4), colors(ui.ctx()).raised);
    let entries: Vec<(usize, f64)> = items
        .iter()
        .enumerate()
        .filter(|(_, item)| item.value > 0.0)
        .map(|(index, item)| (index, item.value))
        .collect();

    let hover = response.hover_pos();
    // Track the hovered item and its rectangle and the selected item's rectangle.
    let mut hovered: Option<(&Item<K>, Rect)> = None;
    let mut marked: Option<Rect> = None;
    let mut hue_index = 0;
    for tile in layout(&entries, rect.shrink(1.0)) {
        let item = &items[tile.item];
        let area = tile.rect.shrink(1.0);
        let subtle = item.fill == Fill::Subtle;
        let base = if subtle {
            colors(ui.ctx()).raised
        } else if item.key.is_none() {
            REST
        } else {
            let hues = if light { &LIGHT_HUES } else { &HUES };
            let hue = hues[hue_index % hues.len()];
            hue_index += 1;
            hue
        };
        if subtle {
            dashed_outline(
                &painter,
                area.shrink(1.0),
                with_alpha(colors(ui.ctx()).ink, 60),
            );
        } else {
            painter.rect_filled(area, CornerRadius::same(2), tile_fill(base, light));
        }
        if hover.is_some_and(|pointer| tile.rect.contains(pointer)) {
            hovered = Some((item, area));
        }
        if item.key.is_some() && item.key == selected {
            marked = Some(area);
        }
        let has_label = area.width() >= MIN_LABEL_WIDTH && area.height() >= MIN_LABEL_HEIGHT;
        if has_label {
            let clip = painter.with_clip_rect(area.shrink(4.0));
            clip.text(
                pos2(area.left() + 8.0, area.top() + 5.0),
                Align2::LEFT_TOP,
                &item.label,
                semibold(13.0),
                if subtle {
                    colors(ui.ctx()).ink_soft
                } else {
                    tile_text
                },
            );
            clip.text(
                pos2(area.left() + 8.0, area.top() + 22.0),
                Align2::LEFT_TOP,
                value_text(item.value),
                regular(12.0),
                if subtle {
                    colors(ui.ctx()).ink_faint
                } else {
                    with_alpha(tile_text, 210)
                },
            );
        }

        let body = Rect::from_min_max(
            pos2(
                area.left() + 3.0,
                area.top() + if has_label { LABEL_ROOM } else { 3.0 },
            ),
            pos2(area.right() - 3.0, area.bottom() - 3.0),
        );
        if item.children.is_empty()
            || body.height() <= MIN_INNER_SIZE
            || body.width() <= MIN_INNER_SIZE
        {
            continue;
        }
        let inner: Vec<(usize, f64)> = item
            .children
            .iter()
            .enumerate()
            .filter(|(_, child)| child.value > 0.0)
            .map(|(index, child)| (index, child.value))
            .collect();
        let inner_total: f64 = inner.iter().map(|(_, value)| *value).sum();
        // Reserve only the children's share for the second level so the unallocated remainder stays
        // visible.
        let share = (inner_total / item.value.max(f64::MIN_POSITIVE)).clamp(0.02, 1.0) as f32;
        let inner_area =
            Rect::from_min_size(body.min, vec2(body.width(), body.height() * share.sqrt()));
        for (position, sub) in layout(&inner, inner_area).into_iter().enumerate() {
            let child = &item.children[sub.item];
            // Separate children with gaps in the parent's color in the light theme.
            let sub_area = sub.rect.shrink(if light { 1.0 } else { 0.5 });
            painter.rect_filled(
                sub_area,
                CornerRadius::same(1),
                child_fill(base, position, light),
            );
            if hover.is_some_and(|pointer| sub.rect.contains(pointer)) {
                hovered = Some((child, sub_area));
            }
            if child.key.is_some() && child.key == selected {
                marked = Some(sub_area);
            }
            if sub_area.width() >= MIN_LABEL_WIDTH && sub_area.height() >= MIN_INNER_LABEL {
                let clip = painter.with_clip_rect(sub_area.shrink(2.0));
                clip.text(
                    pos2(sub_area.left() + 5.0, sub_area.top() + 3.0),
                    Align2::LEFT_TOP,
                    &child.label,
                    regular(11.5),
                    tile_text,
                );
                clip.text(
                    pos2(sub_area.left() + 5.0, sub_area.top() + 17.0),
                    Align2::LEFT_TOP,
                    value_text(child.value),
                    regular(11.0),
                    with_alpha(tile_text, 200),
                );
            }
        }
    }

    if let Some(area) = marked
        && hovered.is_none_or(|(_, hovered_area)| hovered_area != area)
    {
        painter.rect_stroke(
            area,
            CornerRadius::same(2),
            Stroke::new(2.0, tile_text),
            egui::StrokeKind::Inside,
        );
    }
    if let Some((item, area)) = hovered {
        painter.rect_stroke(
            area,
            CornerRadius::same(2),
            Stroke::new(1.0, tile_text),
            egui::StrokeKind::Inside,
        );
        let share = item.value / total.max(f64::MIN_POSITIVE) * 100.0;
        let text = format!(
            "{}\n{}  ·  {} %",
            item.label,
            value_text(item.value),
            crate::i18n::decimal(share, 1)
        );
        response.clone().on_hover_text_at_pointer(text);
    }
    let key = hovered.and_then(|(item, _)| item.key);
    let interaction = Interaction {
        clicked: key.filter(|_| response.clicked()),
        double_clicked: key.filter(|_| response.double_clicked()),
        back: response.secondary_clicked(),
    };
    if interactive {
        response.on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    (interaction, rect)
}

fn dashed_outline(painter: &egui::Painter, area: Rect, color: Color32) {
    let corners = [
        area.left_top(),
        area.right_top(),
        area.right_bottom(),
        area.left_bottom(),
        area.left_top(),
    ];
    painter.add(egui::Shape::dashed_line(
        &corners,
        Stroke::new(1.0, color),
        6.0,
        4.0,
    ));
}

/// Vary brightness slightly around the base color to distinguish adjacent tiles.
fn shade(base: Color32, index: usize) -> Color32 {
    let factor = [1.0, 0.86, 1.12, 0.78, 1.05, 0.92][index % 6];
    let scale = |value: u8| (f32::from(value) * factor).min(255.0) as u8;
    Color32::from_rgb(scale(base.r()), scale(base.g()), scale(base.b()))
}

/// Blend with white in the proportion given by `white`.
fn whiten(base: Color32, white: f32) -> Color32 {
    let mix = |value: u8| (f32::from(value) * (1.0 - white) + 255.0 * white).round() as u8;
    Color32::from_rgb(mix(base.r()), mix(base.g()), mix(base.b()))
}

/// Use the full parent color in dark mode and a pale tint with dark text in light mode.
fn tile_fill(base: Color32, light: bool) -> Color32 {
    if light {
        whiten(base, LIGHT_PARENT_WHITE)
    } else {
        base
    }
}

/// Alternate child brightness within the same hue. In light mode, use stronger colors than the
/// parent.
fn child_fill(base: Color32, position: usize, light: bool) -> Color32 {
    if light {
        whiten(base, LIGHT_CHILD_WHITE[position % LIGHT_CHILD_WHITE.len()])
    } else {
        shade(base, position)
    }
}

#[cfg(test)]
mod tests {
    use super::layout;
    use eframe::egui::{Rect, pos2};

    fn area() -> Rect {
        Rect::from_min_max(pos2(10.0, 20.0), pos2(610.0, 420.0))
    }

    #[test]
    fn covers_the_area_without_overlap_and_keeps_proportions() {
        let items: Vec<(u32, f64)> = [6.0, 6.0, 4.0, 3.0, 2.0, 2.0, 1.0]
            .into_iter()
            .enumerate()
            .map(|(index, value)| (index as u32, value))
            .collect();
        let tiles = layout(&items, area());
        assert_eq!(tiles.len(), items.len());

        let total: f32 = tiles.iter().map(|tile| tile.rect.area()).sum();
        assert!((total - area().area()).abs() < 1.0, "{total}");

        let per_unit = area().area() / 24.0;
        for tile in &tiles {
            let expected = items[tile.item as usize].1 as f32 * per_unit;
            assert!(
                (tile.rect.area() - expected).abs() < 1.0,
                "Fläche von {}",
                tile.item
            );
            assert!(area().expand(0.01).contains_rect(tile.rect));
        }
        for (position, left) in tiles.iter().enumerate() {
            for right in &tiles[position + 1..] {
                assert!(left.rect.intersect(right.rect).area() < 0.5, "Überlappung");
            }
        }
    }

    #[test]
    fn tiles_stay_readable() {
        let items: Vec<(u32, f64)> = (1..=12)
            .rev()
            .map(|value| (value, f64::from(value)))
            .collect();
        for tile in layout(&items, area()) {
            let ratio = tile.rect.width().max(tile.rect.height())
                / tile.rect.width().min(tile.rect.height());
            assert!(ratio < 4.0, "Seitenverhältnis {ratio}");
        }
    }

    #[test]
    fn handles_empty_and_zero() {
        assert!(layout::<u32>(&[], area()).is_empty());
        assert!(layout(&[(1u32, 0.0)], area()).is_empty());
    }
}
