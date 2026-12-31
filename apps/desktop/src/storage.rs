//! Drive usage, changes in disk space and active writers.

use std::path::PathBuf;

use eframe::egui::{self, Align2, Rect, RichText, Sense, Stroke, pos2, vec2};
use mon_collect::data_dir;
use mon_runtime::now_ms;
use mon_scan::{Scan, ScanState, apply_previous, load_snapshot, save_snapshot, sort_by_size};

use crate::app::App;
use crate::charts::draw_bar;
use crate::i18n::{t, tf};
use crate::kit;
use crate::theme::{self, bytes, colors, icon, icons, rate, regular, semibold, with_alpha};
use crate::treemap;

const MAX_TILES: usize = 60;
const LIST_WIDTH: f32 = 300.0;
const MAX_INNER_TILES: usize = 40;
const MAX_DESCENT: usize = 6;
const DESCEND_SHARE: f64 = 0.7;

/// Drive root on Windows (`C:`) or mount point on Linux (`/home`).
fn volume_root(name: &str) -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(format!("{name}\\"))
    } else {
        PathBuf::from(name)
    }
}

#[cfg(windows)]
fn list_volumes() -> Vec<String> {
    crate::platform::system::fixed_drives()
        .into_iter()
        .map(|drive| format!("{drive}:"))
        .collect()
}

#[cfg(target_os = "linux")]
fn list_volumes() -> Vec<String> {
    crate::platform::system::volumes()
}

#[cfg(windows)]
fn volume_space(name: &str) -> Option<(u64, u64)> {
    crate::platform::system::drive_space(name.chars().next()?)
}

#[cfg(target_os = "linux")]
fn volume_space(name: &str) -> Option<(u64, u64)> {
    crate::platform::system::volume_space(&volume_root(name))
}

#[cfg(windows)]
fn start_volume_scan(
    name: &str,
    total: u64,
    on_done: impl FnOnce(&ScanState) + Send + 'static,
) -> Option<Scan> {
    Some(crate::platform::scan::start(
        name.chars().next()?,
        total,
        on_done,
    ))
}

/// On Linux, use `std::fs` and stay within the same file system.
#[cfg(target_os = "linux")]
fn start_volume_scan(
    name: &str,
    total: u64,
    on_done: impl FnOnce(&ScanState) + Send + 'static,
) -> Option<Scan> {
    Some(Scan::start(volume_root(name), total, on_done))
}

#[derive(Default)]
pub struct StorageState {
    drive: Option<String>,
    scan: Option<Scan>,
    /// Latest complete or ongoing scan.
    state: Option<ScanState>,
    /// Directory currently displayed.
    current: u32,
    selected: Option<u32>,
    drives: Vec<String>,
    /// Demo mode never accesses the disk or opens Explorer.
    demo: bool,
}

/// Directory for saved snapshots.
fn snapshot_dir() -> PathBuf {
    data_dir().join("storage")
}

/// Keep Windows filenames such as `C.txt`. On Linux, hash the mount point to keep filenames short.
/// [`snapshot_for`] rejects hash collisions by checking the stored root.
fn snapshot_path(dir: &std::path::Path, volume: &str) -> PathBuf {
    let name = if cfg!(windows) {
        volume.trim_end_matches(':').to_string()
    } else {
        // 64-bit FNV-1a is stable across runs and needs no dependency.
        let hash = volume.bytes().fold(0xcbf2_9ce4_8422_2325u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
        });
        format!("mount-{hash:016x}")
    };
    dir.join(format!("{name}.txt"))
}

/// Use a snapshot only for its original root.
fn snapshot_for(dir: &std::path::Path, volume: &str) -> Option<ScanState> {
    let root = volume_root(volume);
    load_snapshot(&snapshot_path(dir, volume), root.clone()).filter(|state| {
        state
            .nodes
            .first()
            .is_some_and(|node| node.name == root.to_string_lossy())
    })
}

impl StorageState {
    pub fn use_demo(&mut self) {
        self.demo = true;
        self.drives = vec!["C:".to_string(), "D:".to_string()];
    }

    fn space(&self, drive: &str) -> Option<(u64, u64)> {
        if self.demo {
            Some(crate::demo::drive_space(drive))
        } else {
            volume_space(drive)
        }
    }

    fn ensure_drive(&mut self) {
        if self.drives.is_empty() {
            self.drives = list_volumes();
        }
        if self.drive.is_none()
            && let Some(first) = self.drives.first().cloned()
        {
            self.open_drive(first);
        }
    }

    /// Show the last saved snapshot immediately. Scan only on request or if none exists.
    fn open_drive(&mut self, drive: String) {
        self.scan = None;
        self.current = 0;
        self.selected = None;
        self.state = if self.demo {
            Some(crate::demo::scan(&drive))
        } else {
            snapshot_for(&snapshot_dir(), &drive)
        };
        self.drive = Some(drive);
    }

    fn start_scan(&mut self) {
        let Some(drive) = self.drive.clone().filter(|_| !self.demo) else {
            return;
        };
        let total = volume_space(&drive).map_or(1, |(total, _)| total);
        let path = snapshot_path(&snapshot_dir(), &drive);
        self.scan = start_volume_scan(&drive, total, move |finished| {
            let _ = save_snapshot(&path, finished, now_ms());
        });
        self.current = 0;
        self.selected = None;
    }

    /// Collect progress and compare with the previous scan on completion.
    fn poll(&mut self) {
        let Some(scan) = &self.scan else {
            return;
        };
        let Ok(state) = scan.state.lock() else {
            return;
        };
        let snapshot = state.clone();
        drop(state);
        if snapshot.nodes.is_empty() {
            return;
        }
        let was_done = snapshot.done;
        let mut next = snapshot;
        sort_by_size(&mut next);
        if was_done {
            next.finished_at_ms = Some(now_ms());
            if let Some(previous) = self.state.take().filter(|state| state.done) {
                apply_previous(&mut next, &previous);
            }
            self.scan = None;
        }
        self.state = Some(next);
    }

    pub fn scan_first_drive(&mut self) {
        self.ensure_drive();
        self.start_scan();
    }

    pub fn is_scanning(&self) -> bool {
        self.scan.is_some()
    }
}

pub fn show(app: &mut App, ui: &mut egui::Ui) {
    if !app.shows_local() {
        app.page_header(ui, icon::STORAGE, "Storage");
        ui.add_space(8.0);
        ui.label(
            RichText::new(t("The storage map is available for this computer only."))
                .font(regular(13.0))
                .color(colors(ui.ctx()).ink_soft),
        );
        return;
    }
    let store = &mut app.storage;
    store.ensure_drive();
    store.poll();

    ui.horizontal(|ui| {
        ui.label(
            RichText::new(icon::STORAGE)
                .font(icons(16.0))
                .color(colors(ui.ctx()).ink_soft),
        );
        ui.label(RichText::new(t("Storage")).font(semibold(18.0)));
        ui.add_space(10.0);
        for drive in store.drives.clone() {
            let selected = store.drive.as_ref() == Some(&drive);
            let text = RichText::new(drive.as_str()).font(regular(13.0));
            if ui.selectable_label(selected, text).clicked() && !selected {
                store.open_drive(drive);
            }
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if store.is_scanning() {
                if kit::icon_button(ui, icon::STOP, "Stop", "").clicked() {
                    store.scan = None;
                }
                ui.spinner();
            } else if !store.demo {
                let label = if store.state.is_some() {
                    "Rescan"
                } else {
                    "Scan"
                };
                if kit::icon_button(ui, icon::REFRESH, label, "Runs at low priority").clicked() {
                    store.start_scan();
                }
            }
            if let Some(state) = &store.state
                && let Some(time) = state.finished_at_ms
                && !store.is_scanning()
            {
                let ago = now_ms().saturating_sub(time) / 1000;
                ui.label(
                    RichText::new(tf("Scanned {} ago", &[&theme::duration(ago)]))
                        .font(regular(12.0))
                        .color(colors(ui.ctx()).ink_faint),
                );
            }
        });
    });
    ui.add_space(6.0);

    if let Some(drive) = store.drive.clone()
        && let Some((total, free)) = store.space(&drive)
    {
        let used = total - free;
        let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::hover());
        let painter = ui.painter_at(bar);
        painter.text(
            pos2(bar.left(), bar.top() + 7.0),
            Align2::LEFT_CENTER,
            tf(
                "{} of {} used, {} free",
                &[
                    &bytes(used as f64),
                    &bytes(total as f64),
                    &bytes(free as f64),
                ],
            ),
            regular(12.5),
            colors(ui.ctx()).ink_soft,
        );
        draw_bar(
            &painter,
            Rect::from_min_max(
                pos2(bar.left(), bar.bottom() - 6.0),
                pos2(bar.right(), bar.bottom() - 1.0),
            ),
            used as f32 / total.max(1) as f32,
            colors(ui.ctx()).disk,
        );
        if kit::expand_button(ui, bar, &drive) {
            let share = used as f32 / total.max(1) as f32;
            crate::chart_view::bars_from(
                ui,
                &drive,
                Some(t("This computer").to_owned()),
                vec![
                    (
                        t("In use").into(),
                        format!(
                            "{} · {}",
                            bytes(used as f64),
                            crate::chart_view::Unit::Percent.format(share * 100.0)
                        ),
                        share,
                        colors(ui.ctx()).disk,
                    ),
                    (
                        t("Free").into(),
                        bytes(free as f64),
                        1.0 - share,
                        colors(ui.ctx()).memory,
                    ),
                ],
            );
        }
    }
    ui.add_space(6.0);

    let Some(state) = app.storage.state.clone() else {
        empty_state(app, ui);
        return;
    };
    if state.nodes.is_empty() {
        ui.spinner();
        return;
    }

    breadcrumb(app, ui, &state);
    ui.add_space(4.0);

    egui::Panel::left("storage-list")
        .exact_size(LIST_WIDTH)
        .frame(egui::Frame::new())
        .show(ui, |ui| list(app, ui, &state));
    egui::CentralPanel::default()
        .frame(egui::Frame::new().inner_margin(egui::Margin {
            left: 8,
            ..egui::Margin::ZERO
        }))
        .show(ui, |ui| {
            let map_height = (ui.available_height() - 62.0).max(120.0);
            map(app, ui, &state, map_height);
            ui.add_space(6.0);
            footer(app, ui, &state);
        });
}

fn empty_state(app: &mut App, ui: &mut egui::Ui) {
    ui.add_space(40.0);
    ui.vertical_centered(|ui| {
        ui.label(
            RichText::new(icon::STORAGE)
                .font(icons(36.0))
                .color(colors(ui.ctx()).ink_faint),
        );
        ui.add_space(8.0);
        if app.storage.is_scanning() {
            ui.spinner();
        } else {
            ui.label(RichText::new(t("See what fills this drive")).font(semibold(16.0)));
            ui.add_space(6.0);
            if kit::icon_button(ui, icon::REFRESH, "Scan", "Runs at low priority").clicked() {
                app.storage.start_scan();
            }
        }
    });
}

fn breadcrumb(app: &mut App, ui: &mut egui::Ui, state: &ScanState) {
    ui.scope(|ui| {
        let accent = colors(ui.ctx()).accent;
        let widgets = &mut ui.visuals_mut().widgets;
        widgets.hovered.weak_bg_fill = with_alpha(accent, 40);
        widgets.hovered.bg_stroke = Stroke::new(1.0, with_alpha(accent, 150));
        widgets.active.weak_bg_fill = with_alpha(accent, 80);
        widgets.active.bg_stroke = Stroke::new(1.0, accent);
        breadcrumb_controls(app, ui, state);
    });
}

fn breadcrumb_controls(app: &mut App, ui: &mut egui::Ui, state: &ScanState) {
    let mut chain = vec![app.storage.current];
    let mut position = app.storage.current;
    while position != 0 && (position as usize) < state.nodes.len() {
        position = state.nodes[position as usize].parent;
        chain.push(position);
    }
    chain.reverse();
    let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::hover());
    ui.painter().rect_filled(bar, 6.0, colors(ui.ctx()).raised);
    let up_rect = Rect::from_min_size(bar.min + vec2(6.0, 7.0), vec2(30.0, 30.0));
    let up = ui
        .add_enabled_ui(chain.len() > 1, |ui| {
            ui.put(
                up_rect,
                egui::Button::new(RichText::new(icon::CHEVRON_UP).font(icons(13.0))),
            )
        })
        .inner;
    kit::describe(ui, &up, t("Parent folder"));
    let mut target = None;
    if up
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(t("Parent folder"))
        .clicked()
        && chain.len() > 1
    {
        target = Some(chain[chain.len() - 2]);
    }
    let widths: Vec<f32> = chain
        .iter()
        .map(|node| {
            let name = &state.nodes[*node as usize].name;
            (ui.painter()
                .layout_no_wrap(name.clone(), semibold(13.0), colors(ui.ctx()).ink)
                .size()
                .x
                + 24.0)
                .clamp(44.0, 220.0)
        })
        .collect();
    let left = up_rect.right() + 8.0;
    let parts = breadcrumb_parts(&widths, (bar.right() - left - 8.0).max(1.0));
    let mut x = left;
    for (position, (index, width)) in parts.iter().enumerate() {
        if position > 0 {
            ui.painter().text(
                pos2(x + 7.0, bar.center().y),
                Align2::CENTER_CENTER,
                "›",
                regular(15.0),
                colors(ui.ctx()).ink_faint,
            );
            x += 14.0;
        }
        let rect = Rect::from_min_size(pos2(x, up_rect.top()), vec2(*width, 30.0));
        x += width;
        if let Some(index) = index {
            let node = chain[*index];
            let current = *index == chain.len() - 1;
            let name = &state.nodes[node as usize].name;
            let mut button = egui::Button::new(
                RichText::new(name)
                    .font(if current {
                        semibold(13.0)
                    } else {
                        regular(13.0)
                    })
                    .color(if current {
                        colors(ui.ctx()).accent
                    } else {
                        colors(ui.ctx()).ink_soft
                    }),
            )
            .truncate();
            if current {
                button = button
                    .fill(with_alpha(colors(ui.ctx()).accent, 24))
                    .stroke(Stroke::NONE)
                    .sense(Sense::hover());
            }
            let mut response = ui.put(rect, button);
            if !current {
                response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
            }
            let path = state.path_of(node).to_string_lossy().into_owned();
            if response.on_hover_text(path).clicked() {
                target = Some(node);
            }
        } else {
            let response = ui
                .put(rect, egui::Button::new("…"))
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            kit::describe(ui, &response, t("Parent folders"));
            egui::Popup::menu(&response).show(|ui| {
                ui.set_max_width(360.0);
                egui::ScrollArea::vertical()
                    .max_height(320.0)
                    .show(ui, |ui| {
                        let end = parts[position + 1].0.expect("tail after overflow");
                        for node in &chain[1..end] {
                            let path = state.path_of(*node).to_string_lossy().into_owned();
                            if ui
                                .add(
                                    egui::Button::new(&state.nodes[*node as usize].name).truncate(),
                                )
                                .on_hover_text(path)
                                .clicked()
                            {
                                target = Some(*node);
                                ui.close();
                            }
                        }
                    });
            });
            response.on_hover_text(t("Parent folders"));
        }
    }
    if let Some(node) = target {
        app.storage.current = node;
        app.storage.selected = None;
    }
    if app.storage.is_scanning() {
        ui.label(
            RichText::new(tf("{} files so far", &[&state.files.to_string()]))
                .font(regular(12.0))
                .color(colors(ui.ctx()).warning),
        );
    }
}

/// Keep the root and current folder visible. Put hidden ancestors in a menu. Widths include button
/// padding and exclude the 14 px separators.
fn breadcrumb_parts(widths: &[f32], available: f32) -> Vec<(Option<usize>, f32)> {
    if widths.is_empty() {
        return Vec::new();
    }
    let last = widths.len() - 1;
    if widths.iter().sum::<f32>() + last as f32 * 14.0 <= available {
        return widths
            .iter()
            .enumerate()
            .map(|(i, w)| (Some(i), *w))
            .collect();
    }
    if last == 0 {
        return vec![(Some(0), available)];
    }
    let root = widths[0].min(64.0).min(available * 0.25);
    if last == 1 {
        return vec![
            (Some(0), root),
            (Some(last), (available - root - 14.0).max(1.0)),
        ];
    }
    let mut tail = last;
    let mut remaining = (available - root - 32.0 - 28.0).max(1.0);
    let current = widths[last].min(remaining);
    remaining -= current;
    while tail > 2 && widths[tail - 1] + 14.0 <= remaining {
        tail -= 1;
        remaining -= widths[tail] + 14.0;
    }
    let mut parts = vec![(Some(0), root), (None, 32.0)];
    parts.extend((tail..last).map(|i| (Some(i), widths[i])));
    parts.push((Some(last), current));
    parts
}

fn growth_text(size: u64, previous: Option<u64>) -> Option<(String, bool)> {
    let previous = previous?;
    let delta = size as i64 - previous as i64;
    if delta.unsigned_abs() < 16 * 1024 * 1024 {
        return None;
    }
    let sign = if delta > 0 { "+" } else { "−" };
    Some((
        format!("{sign}{}", bytes(delta.unsigned_abs() as f64)),
        delta > 0,
    ))
}

fn list(app: &mut App, ui: &mut egui::Ui, state: &ScanState) {
    let Some(current) = state.nodes.get(app.storage.current as usize) else {
        app.storage.current = 0;
        return;
    };
    let total = current.size.max(1) as f32;
    let width = ui.available_width();
    egui::ScrollArea::vertical()
        .id_salt("storage-list")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let rows: Vec<u32> = current.children.clone();
            let own = rest_size(state, app.storage.current);
            for child in rows {
                let node = &state.nodes[child as usize];
                let (rect, response) =
                    ui.allocate_exact_size(vec2(width - 10.0, 30.0), Sense::click());
                kit::describe(ui, &response, &node.name);
                let painter = ui.painter_at(rect);
                if app.storage.selected == Some(child) {
                    painter.rect_filled(rect, 3.0, with_alpha(colors(ui.ctx()).accent, 46));
                } else if response.hovered() {
                    painter.rect_filled(rect, 3.0, with_alpha(colors(ui.ctx()).ink, 10));
                }
                let glyph = if node.is_dir {
                    icon::FOLDER
                } else {
                    icon::FILE
                };
                painter.text(
                    pos2(rect.left() + 6.0, rect.top() + 12.0),
                    Align2::LEFT_CENTER,
                    glyph,
                    icons(11.0),
                    colors(ui.ctx()).ink_soft,
                );
                painter
                    .with_clip_rect(Rect::from_min_max(
                        rect.min,
                        pos2(rect.right() - 74.0, rect.max.y),
                    ))
                    .text(
                        pos2(rect.left() + 26.0, rect.top() + 12.0),
                        Align2::LEFT_CENTER,
                        &node.name,
                        regular(13.0),
                        colors(ui.ctx()).ink,
                    );
                painter.text(
                    pos2(rect.right() - 6.0, rect.top() + 12.0),
                    Align2::RIGHT_CENTER,
                    bytes(node.size as f64),
                    regular(12.5),
                    colors(ui.ctx()).ink,
                );
                draw_bar(
                    &painter,
                    Rect::from_min_max(
                        pos2(rect.left() + 26.0, rect.bottom() - 6.0),
                        pos2(rect.right() - 6.0, rect.bottom() - 3.0),
                    ),
                    node.size as f32 / total,
                    colors(ui.ctx()).disk,
                );
                if kit::compact_expand_button(
                    ui,
                    rect,
                    pos2(rect.left() + 12.0, rect.center().y),
                    &node.name,
                ) {
                    let share = node.size as f32 / total;
                    crate::chart_view::bars_from(
                        ui,
                        &current.name,
                        Some(t("This computer").to_owned()),
                        vec![(
                            node.name.clone(),
                            format!(
                                "{} · {}",
                                bytes(node.size as f64),
                                crate::chart_view::Unit::Percent.format(share * 100.0)
                            ),
                            share,
                            colors(ui.ctx()).disk,
                        )],
                    );
                }
                if response.clicked() {
                    app.storage.selected = Some(child);
                }
                if response.double_clicked() && node.is_dir && !node.children.is_empty() {
                    app.storage.current = child;
                    app.storage.selected = None;
                }
            }
            if own > 0 {
                let (rect, _) = ui.allocate_exact_size(vec2(width - 10.0, 24.0), Sense::hover());
                let painter = ui.painter_at(rect);
                painter.text(
                    pos2(rect.left() + 26.0, rect.center().y),
                    Align2::LEFT_CENTER,
                    t("Smaller items"),
                    regular(12.5),
                    colors(ui.ctx()).ink_faint,
                );
                painter.text(
                    pos2(rect.right() - 6.0, rect.center().y),
                    Align2::RIGHT_CENTER,
                    bytes(own as f64),
                    regular(12.5),
                    colors(ui.ctx()).ink_faint,
                );
            }
        });
}

/// Directory contents without a separate entry.
fn rest_size(state: &ScanState, index: u32) -> u64 {
    let node = &state.nodes[index as usize];
    let children: u64 = node
        .children
        .iter()
        .map(|child| state.nodes[*child as usize].size)
        .sum();
    node.size.saturating_sub(children)
}

/// Descend through directories dominated by one child to show useful subdivisions, such as
/// individual games under `Steam` instead of `steamapps`.
fn meaningful_node(state: &ScanState, index: u32) -> u32 {
    let mut current = index;
    for _ in 0..MAX_DESCENT {
        let node = &state.nodes[current as usize];
        let Some(first) = node.children.first() else {
            break;
        };
        let child = &state.nodes[*first as usize];
        if child.is_dir && child.size as f64 >= node.size as f64 * DESCEND_SHARE {
            current = *first;
        } else {
            break;
        }
    }
    current
}

fn map(app: &mut App, ui: &mut egui::Ui, state: &ScanState, height: f32) {
    let Some(current) = state.nodes.get(app.storage.current as usize) else {
        ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
        return;
    };
    let leaf = |index: u32| treemap::Item {
        key: Some(index),
        label: state.nodes[index as usize].name.clone(),
        value: state.nodes[index as usize].size as f64,
        children: Vec::new(),
        fill: treemap::Fill::Auto,
    };
    let mut items: Vec<treemap::Item<u32>> = current
        .children
        .iter()
        .take(MAX_TILES)
        .filter(|child| state.nodes[**child as usize].size > 0)
        .map(|child| {
            // Show named, clickable contents on the second level.
            let parent = &state.nodes[meaningful_node(state, *child) as usize];
            treemap::Item {
                children: parent
                    .children
                    .iter()
                    .take(MAX_INNER_TILES)
                    .map(|inner| leaf(*inner))
                    .collect(),
                ..leaf(*child)
            }
        })
        .collect();
    let shown: u64 = items.iter().map(|item| item.value as u64).sum();
    let rest = current.size.saturating_sub(shown);
    if rest > 0 {
        items.push(treemap::Item {
            key: None,
            label: t("Smaller items").to_string(),
            value: rest as f64,
            children: Vec::new(),
            fill: treemap::Fill::Auto,
        });
    }
    items.sort_by(|left, right| right.value.total_cmp(&left.value));

    let interaction = treemap::show(
        ui,
        height,
        &items,
        current.size as f64,
        app.storage.selected,
        &format!("{} · {}", t("Storage"), current.name),
        Some(t("This computer").to_owned()),
    );
    if let Some(item) = interaction.clicked {
        app.storage.selected = Some(item);
    }
    if let Some(item) = interaction.double_clicked {
        let node = &state.nodes[item as usize];
        if node.is_dir && !node.children.is_empty() {
            app.storage.current = item;
            app.storage.selected = None;
        }
    }
    if interaction.back {
        app.storage.current = current.parent;
        app.storage.selected = None;
    }
}

fn footer(app: &mut App, ui: &mut egui::Ui, state: &ScanState) {
    let selected = app.storage.selected.or(Some(app.storage.current));
    ui.horizontal(|ui| {
        if let Some(index) = selected
            && let Some(node) = state.nodes.get(index as usize)
        {
            let path = state.path_of(index);
            ui.label(
                RichText::new(if node.is_dir {
                    icon::FOLDER
                } else {
                    icon::FILE
                })
                .font(icons(13.0))
                .color(colors(ui.ctx()).ink_soft),
            );
            ui.label(RichText::new(bytes(node.size as f64)).font(semibold(15.0)));
            if let Some((text, grew)) = growth_text(node.size, node.previous) {
                let (glyph, color) = if grew {
                    (icon::UP, colors(ui.ctx()).warning)
                } else {
                    (icon::DOWN, crate::theme::colors(ui.ctx()).good)
                };
                ui.label(RichText::new(glyph).font(icons(11.0)).color(color));
                ui.label(RichText::new(text).font(regular(12.5)).color(color));
            }
            ui.label(
                RichText::new(tf("{} files", &[&node.files.to_string()]))
                    .font(regular(12.5))
                    .color(colors(ui.ctx()).ink_soft),
            );
            if !app.demo && kit::icon_button(ui, icon::FOLDER, "Open", "Show in Explorer").clicked()
            {
                let target = if node.is_dir {
                    path.clone()
                } else {
                    path.parent()
                        .map(std::path::Path::to_path_buf)
                        .unwrap_or_else(|| path.clone())
                };
                let _ = std::process::Command::new("explorer").arg(target).spawn();
            }
            ui.add(
                egui::Label::new(
                    RichText::new(path.to_string_lossy())
                        .font(regular(12.0))
                        .color(colors(ui.ctx()).ink_faint),
                )
                .truncate(),
            );
        }
    });
    // Show active writers. Windows does not attribute write volume to individual folders.
    let tree = app.data.active_tree(app.cursor_ms);
    let mut writers: Vec<(&str, f32)> = tree
        .iter()
        .map(|node| (node.label.as_str(), node.usage.write_bytes_per_s))
        .filter(|(_, write)| *write >= 256.0 * 1024.0)
        .collect();
    writers.sort_by(|left, right| right.1.total_cmp(&left.1));
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(icon::UP)
                .font(icons(11.0))
                .color(colors(ui.ctx()).ink_faint),
        );
        ui.label(
            RichText::new(t("Writing now"))
                .font(regular(12.0))
                .color(colors(ui.ctx()).ink_faint),
        );
        if writers.is_empty() {
            ui.label(
                RichText::new("–")
                    .font(regular(12.5))
                    .color(colors(ui.ctx()).ink_soft),
            );
        }
        for (name, write) in writers.iter().take(4) {
            ui.label(
                RichText::new(format!("{name} {}", rate(*write)))
                    .font(regular(12.5))
                    .color(colors(ui.ctx()).ink_soft),
            );
        }
    });
    let _ = colors(ui.ctx()).line;
}

#[cfg(test)]
mod volume_tests {
    use super::*;

    #[test]
    fn every_volume_has_its_own_snapshot_and_a_foreign_one_is_refused() {
        let names = [
            "/",
            "/root",
            "/mnt/data-a",
            "/mnt/data_a",
            "/mnt/a/b",
            "/mnt/a_b",
        ];
        // Isolate test files from the app's saved snapshots.
        let dir = std::env::temp_dir().join(format!("mon-storage-{}", std::process::id()));
        let paths: std::collections::HashSet<PathBuf> =
            names.iter().map(|name| snapshot_path(&dir, name)).collect();
        assert_eq!(paths.len(), names.len());
        if cfg!(windows) {
            assert!(snapshot_path(&dir, "C:").ends_with("C.txt"));
        }
        // Even a long mount point produces a short filename.
        if cfg!(not(windows)) {
            let long = format!("/mnt/{}", "x".repeat(400));
            let name = snapshot_path(&dir, &long);
            assert!(name.file_name().unwrap().len() < 40, "{name:?}");
        }
        // Reject a snapshot saved under the expected name with a different root.
        let volume = if cfg!(windows) {
            "Q:"
        } else {
            "/mnt/review-test"
        };
        let path = snapshot_path(&dir, volume);
        let mut builder = mon_scan::Builder::new(PathBuf::from("/elsewhere"), 1);
        builder.file("x", 1);
        save_snapshot(&path, &builder.state, 1).unwrap();
        assert!(snapshot_for(&dir, volume).is_none());
        let mut builder = mon_scan::Builder::new(volume_root(volume), 1);
        builder.file("x", 1);
        save_snapshot(&path, &builder.state, 1).unwrap();
        assert!(snapshot_for(&dir, volume).is_some());
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod breadcrumb_tests {
    use super::*;
    use mon_scan::ScanNode;

    #[test]
    fn long_paths_keep_root_and_current_within_the_available_width() {
        for width in [150.0, 240.0, 420.0, 900.0] {
            for count in [1, 2, 3, 12, 100] {
                let parts = breadcrumb_parts(&vec![220.0; count], width);
                assert_eq!(parts.first().unwrap().0, Some(0));
                assert_eq!(parts.last().unwrap().0, Some(count - 1));
                let used =
                    parts.iter().map(|(_, w)| w).sum::<f32>() + (parts.len() - 1) as f32 * 14.0;
                assert!(used <= width + 0.01, "{count} folders in {width}: {used}");
            }
        }
    }

    struct Navigation {
        app: App,
        context: egui::Context,
        state: ScanState,
    }

    impl Navigation {
        fn new() -> Self {
            let context = egui::Context::default();
            theme::install(&context);
            let mut app = App::for_test();
            app.storage.current = 4;
            app.storage.selected = Some(4);
            let state = ScanState {
                root: PathBuf::from("Z:\\"),
                nodes: [
                    "Z:",
                    "alpha",
                    "bravo",
                    "charlie",
                    "a very long current folder name",
                ]
                .iter()
                .enumerate()
                .map(|(i, name)| ScanNode {
                    name: name.to_string(),
                    size: 0,
                    files: 0,
                    is_dir: true,
                    parent: i.saturating_sub(1) as u32,
                    children: Vec::new(),
                    previous: None,
                })
                .collect(),
                ..Default::default()
            };
            Self {
                app,
                context,
                state,
            }
        }

        fn frame(&mut self, events: Vec<egui::Event>) -> egui::FullOutput {
            let mut output = self.context.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(300.0, 400.0))),
                    events,
                    ..Default::default()
                },
                |ui| {
                    breadcrumb(&mut self.app, ui, &self.state);
                    assert!(
                        ui.min_rect().right() <= 300.0,
                        "Breadcrumb expanded the page"
                    );
                },
            );
            output.textures_delta.clear();
            output
        }

        fn click_text(&mut self, text: &str) {
            self.frame(Vec::new());
            let output = self.frame(Vec::new());
            let pos = output
                .shapes
                .iter()
                .find_map(|shape| {
                    if let egui::Shape::Text(shape) = &shape.shape
                        && shape.galley.text() == text
                    {
                        Some(shape.pos + shape.galley.rect.center().to_vec2())
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| panic!("Missing control: {text}"));
            self.frame(vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                self.frame(vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                }]);
            }
        }
    }

    #[test]
    fn overflow_menu_opens_the_chosen_ancestor_and_clears_selection() {
        let mut navigation = Navigation::new();
        navigation.click_text("…");
        navigation.click_text("alpha");
        assert_eq!(navigation.app.storage.current, 1);
        assert_eq!(navigation.app.storage.selected, None);
    }

    #[test]
    fn navigable_breadcrumbs_show_distinct_hover_and_pressed_states() {
        fn fill_at(output: &egui::FullOutput, pos: egui::Pos2) -> egui::Color32 {
            output
                .shapes
                .iter()
                .filter_map(|shape| {
                    if let egui::Shape::Rect(shape) = &shape.shape
                        && shape.rect.contains(pos)
                    {
                        Some((shape.rect.area(), shape.fill))
                    } else {
                        None
                    }
                })
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .expect("button background")
                .1
        }
        for text in ["Z:", "…", icon::CHEVRON_UP] {
            let mut navigation = Navigation::new();
            navigation.frame(Vec::new());
            let normal = navigation.frame(Vec::new());
            let pos = normal
                .shapes
                .iter()
                .find_map(|shape| {
                    if let egui::Shape::Text(shape) = &shape.shape
                        && shape.galley.text() == text
                    {
                        Some(shape.pos + shape.galley.rect.center().to_vec2())
                    } else {
                        None
                    }
                })
                .expect("navigation control");
            let hovered = navigation.frame(vec![egui::Event::PointerMoved(pos)]);
            let pressed = navigation.frame(vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }]);
            assert_ne!(
                fill_at(&normal, pos),
                fill_at(&hovered, pos),
                "hover: {text}"
            );
            assert_ne!(
                fill_at(&hovered, pos),
                fill_at(&pressed, pos),
                "pressed: {text}"
            );
            assert_eq!(
                hovered.platform_output.cursor_icon,
                egui::CursorIcon::PointingHand
            );
        }
    }

    #[test]
    fn up_and_root_buttons_navigate_to_the_expected_folder() {
        let mut navigation = Navigation::new();
        navigation.click_text(icon::CHEVRON_UP);
        assert_eq!(navigation.app.storage.current, 3);
        assert_eq!(navigation.app.storage.selected, None);
        navigation.click_text("Z:");
        assert_eq!(navigation.app.storage.current, 0);
        navigation.click_text(icon::CHEVRON_UP);
        assert_eq!(navigation.app.storage.current, 0);
    }
}
