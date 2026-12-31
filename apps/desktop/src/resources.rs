//! Each resource page shows key metrics, history and the processes using the resource.

use eframe::egui::{self, Align2, CornerRadius, Rect, Sense, pos2, vec2};
use mon_collect::tree::Node;
use mon_model::{DiskMetric, Frame, ProcKey, SystemMetric};

use crate::app::App;
use crate::chart_view::Unit;
use crate::charts::{TimeRange, Track, auto_max, draw_bar};
use crate::devices::GpuIndex;
use crate::i18n::{t, tf};
use crate::kit::{self, Stat};
use crate::processes::{Ranking, SortKey, TopColumn, sort_value, top_table};
use crate::theme::{bytes, colors, icon, rate, regular, semibold, with_alpha};

const TRACK_HEIGHT: f32 = 160.0;
const MIB: f32 = 1024.0 * 1024.0;
const DRIVE_COMPACT_WIDTH: f32 = 760.0;

fn current(app: &App) -> Option<SystemMetric> {
    let index = app.data.index_at(app.cursor_ms)?;
    Some(app.data.source_frames()[index].system.clone())
}

/// Draw the tracks and set the cursor.
fn charts(app: &mut App, ui: &mut egui::Ui, tracks: &[Track], context: &str) {
    let columns = if ui.available_width() >= 680.0 { 2 } else { 1 };
    for row in tracks.chunks(columns) {
        ui.columns(row.len(), |columns| {
            for (column, track) in columns.iter_mut().zip(row) {
                let input = crate::charts::panel(
                    column,
                    track,
                    app.data.source_frames(),
                    app.range(),
                    app.cursor_ms,
                    !app.is_frozen() && !app.is_reviewing(),
                    TRACK_HEIGHT,
                    context,
                    "No data",
                );
                if let Some(time) = input.set_cursor {
                    app.cursor_ms = Some(time);
                }
                if input.clear_cursor {
                    app.cursor_ms = None;
                }
            }
        });
        ui.add_space(8.0);
    }
}

fn performance_page(
    app: &mut App,
    ui: &mut egui::Ui,
    glyph: &str,
    title: &str,
    body: fn(&mut App, &mut egui::Ui),
) {
    app.page_header(ui, glyph, title);
    ui.add_space(10.0);
    egui::ScrollArea::vertical()
        .id_salt(("performance_page", title))
        .auto_shrink([false, false])
        .show(ui, |ui| body(app, ui));
}

fn consumers(app: &mut App, ui: &mut egui::Ui, title: &str, ranking: &Ranking) {
    kit::section_title(ui, title);
    top_table(app, ui, ranking);
}

/// Processor name of the displayed machine.
pub fn cpu_name(app: &App) -> String {
    if app.demo && app.source().is_local() {
        t("Sample processor").to_string()
    } else {
        app.source()
            .cpu_name
            .clone()
            .unwrap_or_else(|| "CPU".to_string())
    }
}

pub fn cpu(app: &mut App, ui: &mut egui::Ui) {
    crate::devices::cpu(app, ui);
}

pub fn cpu_consumers(app: &mut App, ui: &mut egui::Ui) {
    let threads_text = |node: &Node| node.usage.threads.to_string();
    let waiting_text = |node: &Node| node.usage.ready_threads.to_string();
    consumers(
        app,
        ui,
        "Top by CPU",
        &Ranking {
            value: &|node| node.usage.cpu_percent,
            marked: &[SortKey::Cpu],
            extra: &[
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
            ],
            only_active: true,
            in_scrolling_page: true,
        },
    );
}

pub fn memory(app: &mut App, ui: &mut egui::Ui) {
    performance_page(app, ui, icon::MEMORY, "Memory", memory_body);
}

fn memory_body(app: &mut App, ui: &mut egui::Ui) {
    let system = current(app);
    let capacity = system
        .as_ref()
        .filter(|s| s.memory_total_bytes > 0)
        .map(|s| bytes(s.memory_total_bytes as f64));
    kit::device_header(
        ui,
        icon::MEMORY,
        colors(ui.ctx()).memory,
        t("Physical memory"),
        &capacity.map_or_else(
            || t("Capacity unavailable").to_string(),
            |value| tf("{} total", &[&value]),
        ),
    );

    if let Some(system) = &system {
        let used = system
            .memory_total_bytes
            .saturating_sub(system.memory_available_bytes);
        kit::stat_row(
            ui,
            &[
                Stat::warn(
                    "In use",
                    if system.memory_total_bytes > 0 {
                        format!(
                            "{} / {}",
                            bytes(used as f64),
                            bytes(system.memory_total_bytes as f64)
                        )
                    } else {
                        "–".to_string()
                    },
                    system.memory_used_percent() >= 90.0,
                ),
                Stat::new(
                    "Available",
                    if system.memory_total_bytes > 0 {
                        bytes(system.memory_available_bytes as f64)
                    } else {
                        "–".to_string()
                    },
                ),
                Stat::warn(
                    "Committed",
                    if system.commit_limit_bytes > 0 {
                        format!(
                            "{} / {}",
                            bytes(system.commit_used_bytes as f64),
                            bytes(system.commit_limit_bytes as f64)
                        )
                    } else {
                        "–".to_string()
                    },
                    system.commit_used_percent() >= 90.0,
                ),
                Stat::warn(
                    "Paging in",
                    format!("{:.0}/s", system.pages_in_per_s),
                    system.pages_in_per_s >= 2000.0,
                ),
                Stat::new("Paging out", format!("{:.0}/s", system.pages_out_per_s)),
            ],
        );
        ui.add_space(8.0);
        let (bars, _) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::hover());
        let painter = ui.painter_at(bars);
        let rows = [
            (
                "RAM",
                system.memory_used_percent() / 100.0,
                system.memory_total_bytes > 0,
            ),
            (
                "Commit",
                system.commit_used_percent() / 100.0,
                system.commit_limit_bytes > 0,
            ),
        ];
        for (row, (title, share, available)) in rows.iter().enumerate() {
            let y = bars.top() + row as f32 * 15.0;
            painter.text(
                pos2(bars.left(), y + 6.0),
                Align2::LEFT_CENTER,
                *title,
                regular(11.5),
                colors(ui.ctx()).ink_soft,
            );
            if !available {
                continue;
            }
            draw_bar(
                &painter,
                Rect::from_min_max(
                    pos2(bars.left() + 56.0, y + 3.0),
                    pos2(bars.right(), y + 10.0),
                ),
                *share,
                colors(ui.ctx()).memory,
            );
        }
        if kit::expand_button(ui, bars, t("Physical memory")) {
            crate::chart_view::bars(
                ui,
                app,
                t("Physical memory"),
                rows.into_iter()
                    .map(|(title, share, available)| {
                        (
                            title.to_owned(),
                            if available {
                                Unit::Percent.format(share * 100.0)
                            } else {
                                "–".into()
                            },
                            if available { share } else { 0.0 },
                            colors(ui.ctx()).memory,
                        )
                    })
                    .collect(),
            );
        }
        ui.add_space(6.0);
    }

    let used = |frame: &Frame| {
        if frame.system.memory_total_bytes > 0 {
            frame.system.memory_used_percent()
        } else {
            f32::NAN
        }
    };
    let paging = |frame: &Frame| frame.system.pages_in_per_s;
    let range: TimeRange = app.range();
    let paging_max = auto_max(app.data.source_frames(), range, &paging, 100.0);
    let at = system.as_ref();
    let tracks = [
        Track {
            unit: Unit::Percent,
            title: "In use",
            value_text: at.map_or_else(String::new, |item| {
                if item.memory_total_bytes > 0 {
                    format!("{:.0} %", item.memory_used_percent())
                } else {
                    "–".to_string()
                }
            }),
            color: colors(ui.ctx()).memory,
            max: 100.0,
            scale_text: None,
            value: &used,
            threshold: None,
        },
        Track {
            unit: Unit::PerSecond,
            title: "Paging in",
            value_text: at.map_or_else(String::new, |item| format!("{:.0}/s", item.pages_in_per_s)),
            color: colors(ui.ctx()).disk,
            max: paging_max,
            scale_text: Some(format!("{paging_max:.0}/s")),
            value: &paging,
            threshold: None,
        },
    ];
    charts(app, ui, &tracks, t("Physical memory"));
    ui.add_space(8.0);

    let committed_text = |node: &Node| bytes(node.usage.private_bytes as f64);
    let faults_text = |node: &Node| {
        if node.usage.hard_faults_per_s >= 1.0 {
            format!("{:.0}/s", node.usage.hard_faults_per_s)
        } else {
            "–".to_string()
        }
    };
    ui.horizontal(|ui| {
        kit::section_title(
            ui,
            if app.memory_map && app.memory_map_free {
                "RAM by process group"
            } else if app.memory_map {
                "Memory by process group"
            } else {
                "Top by memory"
            },
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            // Place the map first, then the list, working right to left.
            for (map, name) in [(true, "Map"), (false, "List")] {
                let text = egui::RichText::new(t(name)).font(regular(12.5));
                if ui.selectable_label(app.memory_map == map, text).clicked() {
                    app.memory_map = map;
                }
            }
            if app.memory_map {
                ui.add_space(12.0);
                ui.checkbox(&mut app.memory_map_free, t("Include free RAM"))
                    .on_hover_text(t(
                        "Show all installed RAM: processes, memory not attributed to a process (system, cache) and free memory.",
                    ));
            }
        });
    });
    if app.memory_map {
        memory_map(app, ui);
        return;
    }
    top_table(
        app,
        ui,
        &Ranking {
            value: &|node| sort_value(node, SortKey::Memory),
            marked: &[SortKey::Memory],
            extra: &[
                TopColumn {
                    title: "Committed",
                    text: &committed_text,
                    marked: false,
                },
                TopColumn {
                    title: "Hard faults",
                    text: &faults_text,
                    marked: false,
                },
            ],
            only_active: true,
            in_scrolling_page: true,
        },
    );
}

/// Maximum groups shown separately. Combine the rest into one area.
const MAP_GROUPS: usize = 40;
const MAP_CHILDREN: usize = 30;
const MIN_MAP_HEIGHT: f32 = 220.0;

/// Treemap of private memory by process group, with child processes on the second level.
///
/// When showing free RAM, use private working sets so processes, other usage and free space fit
/// within physical memory. Recordings lack working set data, so use private bytes for them.
fn memory_map(app: &mut App, ui: &mut egui::Ui) {
    let tree = app.data.active_tree(app.cursor_ms).to_vec();
    let resident =
        app.memory_map_free && tree.iter().any(|node| node.usage.private_working_set > 0);
    let value_of = |node: &Node| {
        if resident {
            node.usage.private_working_set
        } else {
            node.usage.private_bytes
        }
    };
    let item = |node: &Node| crate::treemap::Item {
        key: Some(node.key),
        label: if node.count > 1 {
            format!("{}  ×{}", node.label, node.count)
        } else {
            node.label.clone()
        },
        value: value_of(node) as f64,
        children: Vec::new(),
        fill: crate::treemap::Fill::Auto,
    };
    let mut roots: Vec<&Node> = tree.iter().filter(|node| value_of(node) > 0).collect();
    roots.sort_by_key(|node| std::cmp::Reverse(value_of(node)));
    let mut total: u64 = roots.iter().map(|node| value_of(node)).sum();
    let mut items: Vec<crate::treemap::Item<ProcKey>> = roots
        .iter()
        .take(MAP_GROUPS)
        .map(|node| {
            let mut children: Vec<&Node> = node.children.iter().collect();
            children.sort_by_key(|node| std::cmp::Reverse(value_of(node)));
            crate::treemap::Item {
                children: children.into_iter().take(MAP_CHILDREN).map(item).collect(),
                ..item(node)
            }
        })
        .collect();
    let rest: u64 = roots
        .iter()
        .skip(MAP_GROUPS)
        .map(|node| value_of(node))
        .sum();
    if rest > 0 {
        items.push(crate::treemap::Item {
            key: None,
            label: t("Smaller items").to_string(),
            value: rest as f64,
            children: Vec::new(),
            fill: crate::treemap::Fill::Auto,
        });
    }
    if app.memory_map_free
        && let Some(system) = current(app)
        && system.memory_total_bytes > 0
    {
        // Use installed RAM as the total. Private memory can include paged-out data. If it exceeds
        // used RAM, leave no unattributed area.
        let used = system
            .memory_total_bytes
            .saturating_sub(system.memory_available_bytes);
        let unattributed = used.saturating_sub(total);
        for (label, value, fill) in [
            (
                t("Not attributed (system, cache)"),
                unattributed,
                crate::treemap::Fill::Auto,
            ),
            (
                t("Free"),
                system.memory_available_bytes,
                crate::treemap::Fill::Subtle,
            ),
        ] {
            if value > 0 {
                items.push(crate::treemap::Item {
                    key: None,
                    label: label.to_string(),
                    value: value as f64,
                    children: Vec::new(),
                    fill,
                });
            }
        }
        total = system.memory_total_bytes.max(total);
    }
    items.sort_by(|left, right| right.value.total_cmp(&left.value));
    if items.is_empty() {
        ui.label(
            egui::RichText::new(t("Nothing notable"))
                .color(colors(ui.ctx()).ink_faint)
                .font(regular(12.5)),
        );
        return;
    }
    let height = (ui.clip_rect().height() * 0.5).clamp(MIN_MAP_HEIGHT, 420.0);
    let selected = app.selection.as_ref().map(|node| node.key);
    let interaction = crate::treemap::show(
        ui,
        height,
        &items,
        total as f64,
        selected,
        t(if app.memory_map_free {
            "RAM by process group"
        } else {
            "Memory by process group"
        }),
        None,
    );
    if let Some(key) = interaction.clicked.or(interaction.double_clicked)
        && let Some(node) = find_node(&tree, key)
    {
        app.select(app.data.pick(node));
    }
}

fn find_node(nodes: &[Node], key: ProcKey) -> Option<&Node> {
    nodes.iter().find_map(|node| {
        if node.key == key {
            Some(node)
        } else {
            find_node(&node.children, key)
        }
    })
}

fn drive_rows(app: &mut App, ui: &mut egui::Ui, system: &SystemMetric) {
    let width = ui.available_width();
    let row_height = 32.0;
    let height = row_height * system.disks.len() as f32 + 18.0;
    let (area, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let painter = ui.painter_at(area);
    // Offset from the right edge. Tighten columns in narrow layouts, dropping bars and queue length
    // first.
    let compact = width < DRIVE_COMPACT_WIDTH;
    let (free, queue, latency, write, read, busy) = if compact {
        (8.0, None, 62.0, 136.0, 216.0, 296.0)
    } else {
        (8.0, Some(120.0), 190.0, 270.0, 370.0, 470.0)
    };
    let mut headers = vec![
        (free, "Free"),
        (latency, "Latency"),
        (write, "Write"),
        (read, "Read"),
        (busy, "Busy"),
    ];
    headers.extend(queue.map(|offset| (offset, "Queue")));
    for (offset, title) in headers {
        painter.text(
            pos2(area.right() - offset, area.top() + 8.0),
            Align2::RIGHT_CENTER,
            t(title),
            regular(11.5),
            colors(ui.ctx()).ink_faint,
        );
    }
    let mut pick = None;
    for (index, disk) in system.disks.iter().enumerate() {
        let top = area.top() + 18.0 + row_height * index as f32;
        let rect = Rect::from_min_size(pos2(area.left(), top + 1.0), vec2(width, row_height - 2.0));
        let response = ui
            .interact(rect, ui.scope_id().with(("drive", index)), Sense::click())
            .on_hover_text(t("Show only this drive in the charts"));
        kit::describe(ui, &response, &format!("Drive {}", disk.name()));
        let chosen = app.drive.as_deref() == Some(disk.label.as_str());
        let fill = if chosen {
            with_alpha(colors(ui.ctx()).accent, 46)
        } else if response.hovered() {
            colors(ui.ctx()).raised_more
        } else {
            colors(ui.ctx()).raised
        };
        painter.rect_filled(rect, CornerRadius::same(3), fill);
        if response.clicked() {
            pick = Some(disk.label.clone());
        }
        let y = rect.center().y;
        painter.text(
            pos2(rect.left() + 10.0, y),
            Align2::LEFT_CENTER,
            disk.name(),
            semibold(14.0),
            colors(ui.ctx()).ink,
        );
        if !compact {
            draw_bar(
                &painter,
                Rect::from_min_max(
                    pos2(rect.left() + 40.0, y - 3.0),
                    pos2(rect.right() - 512.0, y + 3.0),
                ),
                disk.busy_percent / 100.0,
                colors(ui.ctx()).disk,
            );
            let bounds = Rect::from_min_max(
                pos2(rect.left() + 40.0, y - 9.0),
                pos2(rect.right() - 512.0, y + 9.0),
            );
            let title = tf("Drive {}", &[&disk.name()]);
            if kit::expand_button(ui, bounds, &title) {
                crate::chart_view::bars(
                    ui,
                    app,
                    &title,
                    vec![(
                        t("Busy").into(),
                        Unit::Percent.format(disk.busy_percent),
                        disk.busy_percent / 100.0,
                        colors(ui.ctx()).disk,
                    )],
                );
            }
        }
        let mut cells = vec![
            (
                free,
                disk.free_percent
                    .map_or_else(|| "–".to_string(), |value| format!("{value:.0} %")),
            ),
            (
                latency,
                format!("{} ms", crate::i18n::decimal(disk.latency_ms, 1)),
            ),
            (write, rate(disk.write_per_s)),
            (read, rate(disk.read_per_s)),
        ];
        cells.extend(queue.map(|offset| (offset, format!("{:.0}", disk.queue))));
        for (offset, text) in cells {
            painter.text(
                pos2(rect.right() - offset, y),
                Align2::RIGHT_CENTER,
                text,
                regular(13.0),
                colors(ui.ctx()).ink,
            );
        }
        painter.text(
            pos2(rect.right() - busy, y),
            Align2::RIGHT_CENTER,
            format!("{:.0} %", disk.busy_percent),
            regular(13.0),
            colors(ui.ctx()).ink,
        );
    }
    if let Some(drive) = pick {
        app.drive = (app.drive.as_ref() != Some(&drive)).then_some(drive);
    }
}

pub fn disks(app: &mut App, ui: &mut egui::Ui) {
    performance_page(app, ui, icon::DISK, "Disks", disks_body);
}

fn disks_body(app: &mut App, ui: &mut egui::Ui) {
    let system = current(app);
    // Keep the selection for the entire draw, even when the cursor is on
    // a frame that has no reading for this drive.
    let drive = app.drive.clone();
    let title = drive.as_deref().map_or_else(
        || t("All drives").to_string(),
        |label| tf("Drive {}", &[&DiskMetric::name_for_label(label)]),
    );
    let measurements = |item: &SystemMetric| match &drive {
        Some(label) => item
            .disks
            .iter()
            .find(|disk| &disk.label == label)
            .map(|disk| (disk.read_per_s + disk.write_per_s, disk.latency_ms)),
        // Across drives, show total throughput and the slowest response.
        None => Some(item.disks.iter().fold(
            (0.0, item.probes.io_ms.max(0.0)),
            |(total, slowest), disk| {
                (
                    total + (disk.read_per_s + disk.write_per_s),
                    slowest.max(disk.latency_ms),
                )
            },
        )),
    };
    let at = system.as_ref().and_then(measurements);
    let detail = match (&drive, &system) {
        (None, Some(item)) => tf("Drives: {}", &[&item.disks.len().to_string()]),
        (Some(_), _) if at.is_some() => t("Activity of the selected drive").to_string(),
        _ => t("Drive details unavailable").to_string(),
    };
    kit::device_header(ui, icon::DISK, colors(ui.ctx()).disk, &title, &detail);

    if let Some(system) = &system {
        drive_rows(app, ui, system);
        ui.add_space(8.0);
    }
    let throughput = |frame: &Frame| measurements(&frame.system).map_or(f32::NAN, |(rate, _)| rate);
    let latency = |frame: &Frame| measurements(&frame.system).map_or(f32::NAN, |(_, ms)| ms);
    let range = app.range();
    let throughput_max = auto_max(app.data.source_frames(), range, &throughput, 10.0 * MIB);
    let tracks = [
        Track {
            unit: Unit::Rate,
            title: "Throughput",
            value_text: at.map_or_else(|| "–".to_string(), |(value, _)| rate(value)),
            color: colors(ui.ctx()).disk,
            max: throughput_max,
            scale_text: Some(format!("{}/s", bytes(f64::from(throughput_max)))),
            value: &throughput,
            threshold: None,
        },
        Track {
            unit: Unit::Milliseconds,
            title: "Latency",
            value_text: at.map_or_else(
                || "–".to_string(),
                |(_, ms)| format!("{} ms", crate::i18n::decimal(ms, 1)),
            ),
            color: colors(ui.ctx()).ink_soft,
            max: 50.0,
            scale_text: Some("50 ms".to_string()),
            value: &latency,
            threshold: Some(30.0),
        },
    ];
    charts(app, ui, &tracks, &title);
    ui.add_space(8.0);

    consumers(
        app,
        ui,
        "Top by I/O",
        &Ranking {
            value: &|node| node.usage.read_bytes_per_s + node.usage.write_bytes_per_s,
            marked: &[SortKey::Read, SortKey::Write],
            extra: &[],
            only_active: true,
            in_scrolling_page: true,
        },
    );
}

pub fn gpu(app: &mut App, ui: &mut egui::Ui) {
    performance_page(app, ui, icon::GPU, "GPU", gpu_body);
}

/// Name of a graphics card. With several, it starts with the number from Task Manager.
pub fn gpu_title(app: &App, index: GpuIndex, several: bool) -> String {
    let names = &app.source().gpu_names;
    let name = if app.demo && app.source().is_local() {
        if several && index == GpuIndex::At(0) {
            t("Integrated graphics")
        } else {
            t("Sample graphics card")
        }
    } else {
        match index {
            GpuIndex::At(index) => app.source().gpu_name(index),
            // Name the primary GPU in an older recording only if there is exactly one adapter.
            GpuIndex::Main => (names.len() == 1).then(|| names[0].as_str()),
        }
        .unwrap_or(t("Graphics card"))
    };
    match index {
        GpuIndex::At(index) if several => format!("GPU {index} · {name}"),
        _ => name.to_string(),
    }
}

fn gpu_body(app: &mut App, ui: &mut egui::Ui) {
    let system = current(app);
    // Use the adapter selected in the device list or the primary GPU by default.
    let index = crate::devices::shown_gpu(app);
    let count = system.as_ref().map_or(0, |item| item.gpus.len());
    let info = system
        .as_ref()
        .and_then(|item| crate::devices::gpu_at(item, index));
    let name = gpu_title(app, index, count > 1);
    let detail = info
        .and_then(|gpu| gpu.memory_total_bytes)
        .filter(|total| *total > 0)
        .map_or_else(
            || t("Dedicated memory capacity unavailable").to_string(),
            |total| tf("{} dedicated memory", &[&bytes(total as f64)]),
        );
    kit::device_header(ui, icon::GPU, colors(ui.ctx()).heat, &name, &detail);

    let Some(gpu) = info else {
        ui.label(
            egui::RichText::new(t("No GPU sensors available")).color(colors(ui.ctx()).ink_soft),
        );
        ui.add_space(8.0);
        gpu_consumers(app, ui);
        return;
    };
    kit::stat_row(
        ui,
        &[
            Stat::new("Load", known(gpu.utilization_percent, "%")),
            Stat::warn(
                "Temperature",
                known(gpu.temperature_c, "°C"),
                gpu.temperature_c.is_some_and(|celsius| celsius >= 80.0),
            ),
            Stat::warn(
                "Fan",
                gpu.fan_percent
                    .map_or_else(|| "–".to_string(), |fan| format!("{fan:.0} %")),
                gpu.fan_percent.is_some_and(|fan| fan >= 60.0),
            ),
            Stat::new(
                "Power",
                gpu.power_w
                    .map_or_else(|| "–".to_string(), |power| format!("{power:.0} W")),
            ),
            Stat::new(
                "VRAM",
                // Treat missing dedicated video memory on devices such as integrated GPUs as
                // unknown.
                match (gpu.memory_used_bytes, gpu.memory_total_bytes) {
                    (Some(used), Some(total)) if total > 0 => {
                        format!("{} / {}", bytes(used as f64), bytes(total as f64))
                    }
                    _ => "–".to_string(),
                },
            ),
            // Integrated graphics primarily use system RAM.
            Stat::new(
                "Shared memory",
                gpu.shared_used_bytes
                    .map_or_else(|| "–".to_string(), |used| bytes(used as f64)),
            ),
        ],
    );
    ui.add_space(8.0);
    let at = |frame: &Frame| crate::devices::gpu_at(&frame.system, index);
    let load = |frame: &Frame| {
        at(frame)
            .and_then(|gpu| gpu.utilization_percent)
            .unwrap_or(f32::NAN)
    };
    let temperature = |frame: &Frame| {
        at(frame)
            .and_then(|gpu| gpu.temperature_c)
            .unwrap_or(f32::NAN)
    };
    let fan = |frame: &Frame| {
        at(frame)
            .and_then(|gpu| gpu.fan_percent)
            .unwrap_or(f32::NAN)
    };
    let tracks = [
        Track {
            unit: Unit::Percent,
            title: "Load",
            value_text: known(gpu.utilization_percent, "%"),
            color: colors(ui.ctx()).heat,
            max: 100.0,
            scale_text: None,
            value: &load,
            threshold: None,
        },
        Track {
            unit: Unit::Celsius,
            title: "Temperature",
            value_text: known(gpu.temperature_c, "°C"),
            color: colors(ui.ctx()).disk,
            max: 100.0,
            scale_text: Some("100 °C".to_string()),
            value: &temperature,
            threshold: Some(80.0),
        },
        Track {
            unit: Unit::Percent,
            title: "Fan",
            value_text: gpu
                .fan_percent
                .map_or_else(|| "–".to_string(), |fan| format!("{fan:.0} %")),
            color: colors(ui.ctx()).ink_soft,
            max: 100.0,
            scale_text: None,
            value: &fan,
            threshold: None,
        },
    ];
    charts(app, ui, &tracks, &name);
    ui.add_space(8.0);
    gpu_consumers(app, ui);
}

fn gpu_consumers(app: &mut App, ui: &mut egui::Ui) {
    // Windows reports per-process values for each GPU. Combine them in the ranking.
    if current(app).is_some_and(|system| system.gpus.len() > 1) {
        ui.label(
            egui::RichText::new(t("Process values cover all graphics adapters"))
                .font(regular(11.5))
                .color(colors(ui.ctx()).ink_soft),
        );
        ui.add_space(4.0);
    }
    let vram_text = |node: &Node| {
        if node.usage.gpu_memory_bytes > 0 {
            bytes(node.usage.gpu_memory_bytes as f64)
        } else {
            "–".to_string()
        }
    };
    consumers(
        app,
        ui,
        "Top by GPU",
        &Ranking {
            value: &|node| {
                node.usage.gpu_percent + node.usage.gpu_memory_bytes as f32 / (1024.0 * MIB)
            },
            marked: &[SortKey::Gpu],
            extra: &[TopColumn {
                title: "VRAM",
                text: &vram_text,
                marked: false,
            }],
            only_active: true,
            in_scrolling_page: true,
        },
    );
}

/// Show which process owns each port to diagnose service startup failures.
fn listening_ports(app: &mut App, ui: &mut egui::Ui) {
    let mut rows: Vec<(u16, u32)> = app
        .data
        .tcp
        .iter()
        .flat_map(|(pid, tcp)| tcp.listening.iter().map(move |port| (*port, *pid)))
        .collect();
    if rows.is_empty() {
        return;
    }
    rows.sort_unstable();
    kit::section_title(ui, "Listening ports");
    let names: Vec<(u16, u32, String)> = rows
        .iter()
        .map(|(port, pid)| {
            let name = app
                .data
                .source_catalog()
                .iter()
                .find(|meta| meta.key.pid == *pid)
                .map_or_else(
                    || format!("PID {pid}"),
                    |meta| mon_collect::catalog::display_name(&meta.name).to_string(),
                );
            (*port, *pid, name)
        })
        .collect();
    // Use compact columns so even a long port list leaves room for resource users below.
    const COLUMN: f32 = 200.0;
    const ROW: f32 = 20.0;
    const MAX_ROWS: usize = 4;
    let width = ui.available_width();
    let columns = ((width / COLUMN).floor() as usize).max(1);
    let shown = if app.show_all_ports {
        names.len()
    } else {
        names.len().min(columns * MAX_ROWS)
    };
    let lines = shown.div_ceil(columns);
    let (area, _) = ui.allocate_exact_size(vec2(width, lines as f32 * ROW), Sense::hover());
    let painter = ui.painter_at(area);
    let mut pick = None;
    for (index, (port, pid, name)) in names.iter().take(shown).enumerate() {
        let x = area.left() + (index % columns) as f32 * COLUMN;
        let y = area.top() + (index / columns) as f32 * ROW + ROW / 2.0;
        let cell = Rect::from_min_size(pos2(x, y - ROW / 2.0), vec2(COLUMN - 6.0, ROW));
        let response = ui
            .interact(cell, ui.scope_id().with(("port", index)), Sense::click())
            .on_hover_text(format!("{name}, PID {pid}"));
        kit::describe(ui, &response, &format!("Port {port}, {name}"));
        if response.hovered() {
            painter.rect_filled(cell, 3.0, with_alpha(colors(ui.ctx()).ink, 10));
        }
        if response.clicked() {
            pick = Some(*pid);
        }
        painter.text(
            pos2(x + 44.0, y),
            Align2::RIGHT_CENTER,
            port.to_string(),
            semibold(12.5),
            colors(ui.ctx()).ink,
        );
        painter
            .with_clip_rect(Rect::from_min_size(
                pos2(x + 52.0, y - ROW / 2.0),
                vec2(COLUMN - 58.0, ROW),
            ))
            .text(
                pos2(x + 52.0, y),
                Align2::LEFT_CENTER,
                name,
                regular(12.5),
                colors(ui.ctx()).ink_soft,
            );
    }
    if names.len() > columns * MAX_ROWS {
        let text = if app.show_all_ports {
            t("Show fewer").to_string()
        } else {
            tf("+{} more", &[&(names.len() - shown).to_string()])
        };
        let toggle = ui.add(
            egui::Label::new(
                egui::RichText::new(text)
                    .font(regular(11.5))
                    .color(colors(ui.ctx()).ink_soft),
            )
            .sense(Sense::click()),
        );
        if toggle.clicked() {
            app.show_all_ports = !app.show_all_ports;
        }
    }
    if let Some(pid) = pick {
        let node = app
            .data
            .active_tree(app.cursor_ms)
            .iter()
            .find(|node| node.members.iter().any(|key| key.pid == pid))
            .map(|node| app.data.pick(node));
        if let Some(node) = node {
            app.select(node);
        }
    }
}

pub fn network(app: &mut App, ui: &mut egui::Ui) {
    performance_page(app, ui, icon::NETWORK, "Network", network_body);
}

fn network_body(app: &mut App, ui: &mut egui::Ui) {
    let system = current(app);
    kit::device_header(
        ui,
        icon::NETWORK,
        colors(ui.ctx()).network,
        t("All network interfaces"),
        t("Combined traffic on this computer"),
    );

    let connections: u32 = app.data.tcp.values().map(|tcp| tcp.established).sum();
    let listening: usize = app.data.tcp.values().map(|tcp| tcp.listening.len()).sum();
    if let Some(system) = &system {
        kit::stat_row(
            ui,
            &[
                Stat::new("Download", rate(system.net_down_per_s)),
                Stat::new("Upload", rate(system.net_up_per_s)),
                Stat::new("Connections", connections.to_string()),
                Stat::new("Listening ports", listening.to_string()),
            ],
        );
        ui.add_space(8.0);
    }
    let down = |frame: &Frame| frame.system.net_down_per_s;
    let up = |frame: &Frame| frame.system.net_up_per_s;
    let range = app.range();
    let frames = app.data.source_frames();
    let down_max = auto_max(frames, range, &down, MIB);
    let up_max = auto_max(frames, range, &up, MIB);
    let at = system.as_ref();
    let tracks = [
        Track {
            unit: Unit::Rate,
            title: "Download",
            value_text: at.map_or_else(String::new, |item| rate(item.net_down_per_s)),
            color: colors(ui.ctx()).network,
            max: down_max,
            scale_text: Some(format!("{}/s", bytes(f64::from(down_max)))),
            value: &down,
            threshold: None,
        },
        Track {
            unit: Unit::Rate,
            title: "Upload",
            value_text: at.map_or_else(String::new, |item| rate(item.net_up_per_s)),
            color: colors(ui.ctx()).memory,
            max: up_max,
            scale_text: Some(format!("{}/s", bytes(f64::from(up_max)))),
            value: &up,
            threshold: None,
        },
    ];
    charts(app, ui, &tracks, t("Network"));
    ui.add_space(8.0);

    // Per-process traffic volumes require kernel events in full mode. Connections are always
    // available.
    let tcp = app.data.tcp.clone();
    let established = move |node: &Node| -> u32 {
        node.members
            .iter()
            .filter_map(|key| tcp.get(&key.pid))
            .map(|use_| use_.established)
            .sum()
    };
    let established_text = {
        let established = established.clone();
        move |node: &Node| established(node).to_string()
    };
    listening_ports(app, ui);
    ui.add_space(8.0);
    let per_process = at.is_some_and(|system| system.net_per_process);
    if per_process {
        let down_text = |node: &Node| rate(node.usage.net_received_per_s);
        let up_text = |node: &Node| rate(node.usage.net_sent_per_s);
        consumers(
            app,
            ui,
            "Top by traffic",
            &Ranking {
                value: &|node| node.usage.net_received_per_s + node.usage.net_sent_per_s,
                marked: &[],
                extra: &[
                    TopColumn {
                        title: "Connections",
                        text: &established_text,
                        marked: false,
                    },
                    TopColumn {
                        title: "Upload",
                        text: &up_text,
                        marked: true,
                    },
                    TopColumn {
                        title: "Download",
                        text: &down_text,
                        marked: true,
                    },
                ],
                only_active: true,
                in_scrolling_page: true,
            },
        );
        return;
    }
    ui.horizontal(|ui| {
        kit::section_title(ui, "Top by connections");
        ui.label(
            egui::RichText::new(t(
                "Data volume per process needs full capture: Settings → Capture permissions.",
            ))
            .font(regular(12.0))
            .color(colors(ui.ctx()).ink_faint),
        );
    });
    top_table(
        app,
        ui,
        &Ranking {
            value: &move |node| established(node) as f32,
            marked: &[],
            extra: &[TopColumn {
                title: "Connections",
                text: &established_text,
                marked: true,
            }],
            only_active: true,
            in_scrolling_page: true,
        },
    );
}

/// Format a value with its unit or show a dash when unavailable.
fn known(value: Option<f32>, unit: &str) -> String {
    value.map_or_else(|| "–".to_string(), |value| format!("{value:.0} {unit}"))
}
