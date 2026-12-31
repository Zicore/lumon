//! Process tree with stable sorting, filtering and clickable columns.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use eframe::egui::{self, Align2, Rect, RichText, Sense, Stroke, TextEdit, pos2, vec2};
use mon_collect::tree::{Node, NodeKind};
use mon_model::ProcUsage;

use crate::app::App;
use crate::charts::draw_sparkline;
use crate::data::ProcessView;
use crate::i18n::{t, tf};
use crate::process_columns::{self, Column, Selection};
use crate::source::Picked;
use crate::theme::{bytes, colors, icon, icons, rate, regular, semibold, with_alpha};

/// Action chosen from a row's context menu.
#[derive(Clone, Copy)]
enum MenuChoice {
    Details,
    Throttle,
    Suspend,
    End,
    CopyPid,
    CopyCommand,
}

fn row_menu(ui: &mut egui::Ui, can_act: bool) -> Option<MenuChoice> {
    let mut choice = None;
    if ui.button(t("Details")).clicked() {
        choice = Some(MenuChoice::Details);
    }
    ui.add_enabled_ui(can_act, |ui| {
        if crate::source::CAN_THROTTLE && ui.button(t("Throttle")).clicked() {
            choice = Some(MenuChoice::Throttle);
        }
        if ui.button(t("Suspend")).clicked() {
            choice = Some(MenuChoice::Suspend);
        }
        if ui.button(t("End…")).clicked() {
            choice = Some(MenuChoice::End);
        }
    });
    ui.separator();
    if ui.button(t("Copy PID")).clicked() {
        choice = Some(MenuChoice::CopyPid);
    }
    if ui.button(t("Copy command line")).clicked() {
        choice = Some(MenuChoice::CopyCommand);
    }
    choice
}

fn apply_menu(app: &mut App, ui: &egui::Ui, node: &Picked, choice: MenuChoice) {
    let (targets, _) = app.targets_of(node);
    match choice {
        MenuChoice::Details => app.select(node.clone()),
        MenuChoice::Throttle => app.toggle_throttle(&targets),
        MenuChoice::Suspend => app.toggle_suspend(&targets),
        MenuChoice::End => app.request_end(node),
        MenuChoice::CopyPid => {
            ui.ctx().copy_text(node.key.pid.to_string());
            app.set_status(t("Copied").to_string(), true);
        }
        MenuChoice::CopyCommand => {
            let command = app
                .data
                .source_catalog()
                .get(&node.key)
                .and_then(|meta| meta.command.clone());
            if let Some(command) = command {
                ui.ctx().copy_text(command);
                app.set_status(t("Copied").to_string(), true);
            }
        }
    }
}
const ROW_HEIGHT: f32 = 30.0;
/// Space beside the search field for the icon, count, bar scale and view selector.
const FILTER_ROW_REST: f32 = 620.0;
const BAR_WIDTH: f32 = 64.0;
const RESORT_EVERY: Duration = Duration::from_secs(2);
/// How long to defer sorting after the last pointer movement over the table.
const AIM_HOLD_S: f32 = 1.0;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum SortKey {
    Name,
    Pid,
    #[default]
    Cpu,
    Memory,
    Read,
    Write,
    Gpu,
}

pub fn sort_value(node: &Node, key: SortKey) -> f32 {
    match key {
        SortKey::Name => 0.0,
        SortKey::Pid => node.key.pid as f32,
        SortKey::Cpu => node.usage.cpu_percent,
        SortKey::Memory => memory_of(&node.usage) as f32,
        SortKey::Read => node.usage.read_bytes_per_s,
        SortKey::Write => node.usage.write_bytes_per_s,
        SortKey::Gpu => node.usage.gpu_percent,
    }
}

/// Break ties by case-insensitive name, exact name and finally PID for a deterministic order.
fn by_name(left: &Node, right: &Node) -> std::cmp::Ordering {
    left.label
        .to_lowercase()
        .cmp(&right.label.to_lowercase())
        .then_with(|| left.label.cmp(&right.label))
        .then_with(|| left.key.pid.cmp(&right.key.pid))
}

/// Refresh row order every few seconds. Defer automatic sorting while the pointer moves toward a
/// row to avoid accidental clicks. A stationary pointer allows sorting. Column clicks sort
/// immediately.
#[derive(Default)]
pub struct RowOrder {
    ranks: HashMap<String, usize>,
    updated: Option<Instant>,
    pub key: SortKey,
    /// Sort the column in `key` in ascending order.
    pub ascending: bool,
}

impl RowOrder {
    fn should_update(&self, paused: bool) -> bool {
        match self.updated {
            None => true,
            Some(time) => !paused && time.elapsed() >= RESORT_EVERY,
        }
    }

    /// Click the same column to reverse direction. A new column starts in its default order,
    /// ascending for names and descending for measurements.
    pub fn click(&mut self, key: SortKey) {
        if self.key == key {
            self.ascending = !self.ascending;
        } else {
            self.key = key;
            self.ascending = matches!(key, SortKey::Name | SortKey::Pid);
        }
        self.force_update();
    }

    fn compare(&self, left: &Node, right: &Node) -> std::cmp::Ordering {
        let primary = if self.key == SortKey::Name {
            by_name(left, right)
        } else if self.key == SortKey::Pid {
            left.key.pid.cmp(&right.key.pid)
        } else {
            sort_value(left, self.key).total_cmp(&sort_value(right, self.key))
        };
        let primary = if self.ascending {
            primary
        } else {
            primary.reverse()
        };
        primary.then_with(|| by_name(left, right))
    }

    fn capture(&mut self, nodes: &[Node], path: &str) {
        let mut sorted: Vec<&Node> = nodes.iter().collect();
        sorted.sort_by(|left, right| self.compare(left, right));
        for (position, node) in sorted.iter().enumerate() {
            let child_path = format!("{path}/{}", node.label);
            self.ranks.insert(child_path.clone(), position);
            self.capture(&node.children, &child_path);
        }
    }

    fn sort(&self, nodes: &mut [Node], path: &str) {
        let rank = |node: &Node| {
            self.ranks
                .get(&format!("{path}/{}", node.label))
                .copied()
                .unwrap_or(usize::MAX)
        };
        nodes.sort_by(|left, right| {
            rank(left)
                .cmp(&rank(right))
                .then_with(|| by_name(left, right))
        });
        for node in nodes {
            let child_path = format!("{path}/{}", node.label);
            self.sort(&mut node.children, &child_path);
        }
    }

    /// Freeze the current order.
    fn keep(&mut self, nodes: &[Node], path: &str) {
        for (position, node) in nodes.iter().enumerate() {
            let child_path = format!("{path}/{}", node.label);
            self.ranks.insert(child_path.clone(), position);
            self.keep(&node.children, &child_path);
        }
    }

    fn force_update(&mut self) {
        self.updated = None;
    }

    /// Mark the last sort as overdue.
    #[cfg(test)]
    pub fn expire(&mut self) {
        self.updated = Some(Instant::now() - RESORT_EVERY * 2);
    }

    /// Top-level names in the last saved order.
    #[cfg(test)]
    pub fn top_level(&self) -> Vec<String> {
        let mut roots: Vec<(&String, usize)> = self
            .ranks
            .iter()
            .filter(|(path, _)| path.matches('/').count() == 1)
            .map(|(path, rank)| (path, *rank))
            .collect();
        roots.sort_by_key(|(_, rank)| *rank);
        roots
            .into_iter()
            .map(|(path, _)| path[1..].to_string())
            .collect()
    }
}

struct Row {
    node: Node,
    depth: usize,
    path: String,
    has_children: bool,
}

fn matches_filter(node: &Node, filter: &str, app: &App) -> bool {
    if filter.is_empty() || node.label.to_lowercase().contains(filter) {
        return true;
    }
    if node.members.iter().any(|key| {
        key.pid.to_string() == filter
            || app
                .data
                .source_catalog()
                .get(key)
                .and_then(|meta| meta.command.as_deref())
                .is_some_and(|command| command.to_lowercase().contains(filter))
    }) {
        return true;
    }
    node.children
        .iter()
        .any(|child| matches_filter(child, filter, app))
}

fn flatten(
    nodes: &[Node],
    depth: usize,
    parent: &str,
    filter: &str,
    app: &App,
    rows: &mut Vec<Row>,
) {
    for node in nodes {
        if !matches_filter(node, filter, app) {
            continue;
        }
        let path = format!("{parent}/{}", node.label);
        rows.push(Row {
            node: node.clone(),
            depth,
            path: path.clone(),
            has_children: !node.children.is_empty(),
        });
        // Expand all rows while filtering so matching descendants remain visible.
        if !filter.is_empty() || app.expanded.contains(&path) {
            flatten(&node.children, depth + 1, &path, filter, app, rows);
        }
    }
}

pub fn show(app: &mut App, ui: &mut egui::Ui) {
    app.page_header(ui, icon::LIST, "Processes");
    ui.add_space(6.0);
    let view = app.process_view;
    app.data.prepare_view(app.cursor_ms, view);
    let mut tree = app.data.view_nodes(app.cursor_ms, view).to_vec();
    let io_max = io_scale(&tree);

    ui.horizontal(|ui| {
        // Shrink the search field to make room for the count, scale and view selector.
        let field_width = (ui.available_width() - FILTER_ROW_REST).clamp(100.0, 300.0);
        ui.label(
            RichText::new(icon::SEARCH)
                .font(icons(13.0))
                .color(colors(ui.ctx()).ink_soft),
        );
        let response = ui.add(
            TextEdit::singleline(&mut app.filter)
                .hint_text(t("Name, PID or command line   ( / )"))
                .desired_width(field_width),
        );
        if app.focus_filter {
            response.request_focus();
            app.focus_filter = false;
        }
        if !app.filter.is_empty() && crate::kit::glyph_button(ui, icon::CLOSE, "Clear").clicked() {
            app.filter.clear();
        }
        let count: usize = app
            .data
            .active_tree(app.cursor_ms)
            .iter()
            .map(|node| node.members.len())
            .sum();
        ui.label(
            RichText::new(tf("{} processes", &[&count.to_string()]))
                .font(regular(12.5))
                .color(colors(ui.ctx()).ink_soft),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            // Lay out the last view first, working right to left.
            for (option, name, hint) in [
                (ProcessView::Single, "Single processes", "Every process on its own line"),
                (ProcessView::Tree, "Process tree", "Parents and children as Windows started them"),
                (
                    ProcessView::Grouped,
                    "Apps & sessions",
                    "Programs, agent sessions and system, similar processes combined",
                ),
            ] {
                let text = RichText::new(t(name)).font(regular(12.5));
                if ui
                    .selectable_label(app.process_view == option, text)
                    .on_hover_text(t(hint))
                    .clicked()
                {
                    app.process_view = option;
                }
            }
            ui.add_space(12.0);
            ui.label(
                RichText::new(tf("I/O bars 0–{}", &[&rate(io_max)]))
                    .font(regular(11.5))
                    .color(colors(ui.ctx()).ink_faint),
            )
            .on_hover_text(t(
                "CPU and GPU bars refer to 100 %, memory to installed RAM, read and write to this shared scale.",
            ));
        });
    });
    ui.add_space(6.0);

    let selected = process_columns::selection(ui.ctx(), persist_columns(app));
    let layout = layout_for(&selected, &[]);
    let width = ui.available_width().max(layout.min_width());
    let aiming = aiming_at_table(ui, width);
    let scale = scale_for(app, &tree);
    if app.order.should_update(aiming || app.is_frozen()) {
        app.order.ranks.clear();
        app.order.capture(&tree, "");
        app.order.updated = Some(Instant::now());
    } else if aiming {
        // Apply pending sorts when the pointer stops, even without fresh data.
        ui.ctx()
            .request_repaint_after(Duration::from_secs_f32(AIM_HOLD_S));
    }
    app.order.sort(&mut tree, "");

    let filter = app.filter.to_lowercase();
    let lines = if view == ProcessView::Grouped {
        build_lines(&tree, &filter, app)
    } else {
        let mut rows = Vec::new();
        flatten(&tree, 0, "", &filter, app, &mut rows);
        rows.into_iter().map(Line::Row).collect()
    };
    let mut actions = Actions::default();
    let clicked = scrolling_table(
        ui,
        "process-table",
        layout.min_width(),
        lines.len(),
        |area| area,
        |ui, width| draw_header(app, ui, width, &layout, Header::Sortable),
        |ui, width, visible| {
            for line in &lines[visible] {
                draw_line(app, ui, line, width, &layout, &scale, &mut actions);
            }
        },
    );
    if let Some(key) = clicked {
        app.order.click(key);
        // Redraw immediately because the rows still show the previous order.
        ui.ctx().request_discard("sort column changed");
    }
    actions.apply(app, ui);
}

/// Extra text-only ranking column to the left of CPU usage.
pub struct TopColumn<'a> {
    pub title: &'static str,
    pub text: &'a dyn Fn(&Node) -> String,
    /// Column that determines row order.
    pub marked: bool,
}

/// Sort key and extra information for a ranking.
pub struct Ranking<'a> {
    pub value: &'a dyn Fn(&Node) -> f32,
    /// Fixed columns to mark as sort keys.
    pub marked: &'a [SortKey],
    pub extra: &'a [TopColumn<'a>],
    /// Omit groups without a value.
    pub only_active: bool,
    /// Use a fixed table height on scrolling pages because remaining page space does not indicate
    /// visible space.
    pub in_scrolling_page: bool,
}

/// Check whether the pointer is moving or pressed over the table below the current position.
fn aiming_at_table(ui: &egui::Ui, width: f32) -> bool {
    let table_rect = Rect::from_min_size(ui.cursor().min, vec2(width, ui.available_height()));
    ui.ctx().input(|input| {
        input
            .pointer
            .hover_pos()
            .is_some_and(|pointer| table_rect.contains(pointer))
            && (input.pointer.any_down()
                || input.pointer.time_since_last_movement() < AIM_HOLD_S
                || input.smooth_scroll_delta.y != 0.0)
    })
}

/// Minimum visible rows even when content above the table takes up most of the page.
const MIN_TOP_ROWS: f32 = 4.0;
/// Row count for tables on scrolling pages.
const SCROLLING_PAGE_ROWS: f32 = 12.0;

/// Show top process groups on overview and performance pages using the process list layout without
/// sections or search. Scroll the table if necessary and hold row order while scrolling or moving
/// the pointer over it.
pub fn top_table(app: &mut App, ui: &mut egui::Ui, ranking: &Ranking) {
    let mut roots = app.data.active_tree(app.cursor_ms).to_vec();
    if ranking.only_active {
        roots.retain(|node| (ranking.value)(node) > 0.0);
    }
    rank(&mut roots, ranking.value);
    let selected = process_columns::selection(ui.ctx(), persist_columns(app));
    let layout = layout_for(&selected, ranking.extra);
    let width = ui.available_width().max(layout.min_width());
    let scale = scale_for(app, &roots);
    let aiming = aiming_at_table(ui, width);
    let frozen = app.is_frozen();
    let order = app.top_orders.entry(app.page).or_default();
    if order.should_update(aiming || frozen) {
        order.ranks.clear();
        order.keep(&roots, "");
        order.updated = Some(Instant::now());
    } else if aiming {
        ui.ctx()
            .request_repaint_after(Duration::from_secs_f32(AIM_HOLD_S));
    }
    order.sort(&mut roots, "");

    let mut rows = Vec::new();
    flatten(&roots, 0, "", "", app, &mut rows);
    let lines: Vec<Line> = rows.into_iter().map(Line::Row).collect();
    let mut actions = Actions::default();
    let row_step = ROW_HEIGHT + ui.spacing().item_spacing.y;
    let room = if ranking.in_scrolling_page {
        SCROLLING_PAGE_ROWS * row_step
    } else {
        ui.available_height().max(MIN_TOP_ROWS * row_step)
    };
    let room = if room.is_finite() {
        room
    } else {
        SCROLLING_PAGE_ROWS * row_step
    };
    scrolling_table(
        ui,
        "top-table",
        layout.min_width(),
        lines.len(),
        // Keep the scroll area stable when entries disappear to prevent the outer page from
        // shrinking and jumping upward.
        |area| area.max_height(room).min_scrolled_height(room),
        |ui, width| {
            draw_header(app, ui, width, &layout, Header::Fixed(ranking.marked));
        },
        |ui, width, visible| {
            if lines.is_empty() {
                ui.label(
                    RichText::new(t("Nothing notable"))
                        .color(colors(ui.ctx()).ink_faint)
                        .font(regular(12.5)),
                );
            }
            for line in &lines[visible] {
                draw_line(app, ui, line, width, &layout, &scale, &mut actions);
            }
        },
    );
    actions.apply(app, ui);
}

/// Sort descending by value at every level.
fn rank(nodes: &mut [Node], value: &dyn Fn(&Node) -> f32) {
    nodes.sort_by(|left, right| {
        value(right)
            .total_cmp(&value(left))
            .then_with(|| by_name(left, right))
    });
    for node in nodes {
        rank(&mut node.children, value);
    }
}

/// Table header height.
const HEADER_HEIGHT: f32 = 22.0;

/// Scroll rows on both axes with scrollbars at the viewport edges even for oversized tables. Draw
/// the header above the rows after rendering them so it follows only the current frame's horizontal
/// offset. Pass the row width and visible row range to `rows`.
fn scrolling_table<H>(
    ui: &mut egui::Ui,
    id: &str,
    min_width: f32,
    row_count: usize,
    configure: impl FnOnce(egui::ScrollArea) -> egui::ScrollArea,
    header: impl FnOnce(&mut egui::Ui, f32) -> H,
    rows: impl FnOnce(&mut egui::Ui, f32, std::ops::Range<usize>),
) -> H {
    let (header_rect, _) =
        ui.allocate_exact_size(vec2(ui.available_width(), HEADER_HEIGHT), Sense::hover());
    let area = configure(egui::ScrollArea::both().id_salt(id)).auto_shrink([false, false]);
    let output = area.show_rows(ui, ROW_HEIGHT, row_count, |ui, visible| {
        let width = ui.available_width().max(min_width);
        ui.set_min_width(width);
        rows(ui, width, visible);
    });
    let visible_width = output.inner_rect.width();
    let width = visible_width.max(min_width);
    let shifted = Rect::from_min_size(
        pos2(
            header_rect.left() - output.state.clamped_offset().x,
            header_rect.top(),
        ),
        vec2(width, HEADER_HEIGHT),
    );
    let mut header_ui = ui.new_child(
        egui::UiBuilder::new()
            .id_salt((id, "header"))
            .max_rect(shifted),
    );
    header_ui.set_clip_rect(
        Rect::from_min_size(header_rect.min, vec2(visible_width, HEADER_HEIGHT))
            .intersect(ui.clip_rect()),
    );
    header(&mut header_ui, width)
}

fn persist_columns(app: &App) -> bool {
    !app.demo && app.screenshot.is_none()
}

fn layout_for<'a>(selected: &Selection, extra: &'a [TopColumn<'a>]) -> Layout<'a> {
    let mut layout = Layout {
        columns: Vec::new(),
        extra: Vec::new(),
        occupied: 0.0,
        extra_choices: extra.iter().map(|column| column.title).collect(),
    };
    // Lay out columns right to left. Horizontal scrolling keeps all enabled columns accessible.
    for column in Column::ALL.into_iter().rev() {
        if column == Column::Kind {
            for column in extra.iter().filter(|column| selected.visible(column.title)) {
                layout.extra.push((column, layout.occupied));
                layout.occupied += EXTRA_WIDTH;
            }
        }
        if selected.visible(column.title()) {
            layout.columns.push((column, layout.occupied));
            layout.occupied += column.width();
        }
    }
    layout
}

fn sort_key(column: Column) -> Option<SortKey> {
    match column {
        Column::Pid => Some(SortKey::Pid),
        Column::Cpu => Some(SortKey::Cpu),
        Column::Memory => Some(SortKey::Memory),
        Column::Read => Some(SortKey::Read),
        Column::Write => Some(SortKey::Write),
        Column::Gpu => Some(SortKey::Gpu),
        _ => None,
    }
}

fn scale_for(app: &App, tree: &[Node]) -> Scale {
    Scale {
        ram: app.data.index_at(app.cursor_ms).map_or(0, |index| {
            app.data.source_frames()[index].system.memory_total_bytes
        }),
        io: io_scale(tree),
    }
}

/// Header sorting behavior.
#[derive(Clone, Copy)]
enum Header<'a> {
    /// Sort on column clicks as in `App::order`.
    Sortable,
    /// Fixed sort columns with clicks disabled.
    Fixed(&'a [SortKey]),
}

/// Draw the header and return the clicked column if sorting is enabled.
fn draw_header(
    app: &App,
    ui: &mut egui::Ui,
    width: f32,
    layout: &Layout,
    mode: Header,
) -> Option<SortKey> {
    let sortable = matches!(mode, Header::Sortable);
    let (header, _) = ui.allocate_exact_size(vec2(width, HEADER_HEIGHT), Sense::hover());
    let painter = ui.painter_at(header);
    let mut new_key = None;
    let is_marked = |key: SortKey| match mode {
        Header::Sortable => app.order.key == key,
        Header::Fixed(marked) => marked.contains(&key),
    };
    let ascending = sortable && app.order.ascending;
    if sortable {
        let name_hit = Rect::from_min_size(header.min + vec2(26.0, 0.0), vec2(134.0, 22.0));
        if ui
            .interact(name_hit, ui.scope_id().with("sort-name"), Sense::click())
            .clicked()
        {
            new_key = Some(SortKey::Name);
        }
    }
    let direction = if ascending {
        icon::CHEVRON_UP
    } else {
        icon::EXPANDED
    };
    let name_active = is_marked(SortKey::Name);
    painter.text(
        pos2(header.left() + 40.0, header.center().y),
        Align2::LEFT_CENTER,
        t("Name"),
        if name_active {
            semibold(12.0)
        } else {
            regular(12.0)
        },
        if name_active {
            colors(ui.ctx()).ink
        } else {
            colors(ui.ctx()).ink_faint
        },
    );
    if name_active {
        painter.text(
            pos2(header.left() + 28.0, header.center().y),
            Align2::LEFT_CENTER,
            direction,
            icons(8.0),
            colors(ui.ctx()).ink,
        );
    }
    for &(column, offset) in &layout.columns {
        let right = header.right() - offset - 10.0;
        let key = sort_key(column);
        if sortable && let Some(key) = key {
            let hit = Rect::from_min_max(
                pos2(right - column.width() + 12.0, header.top()),
                pos2(right, header.bottom()),
            );
            if ui
                .interact(hit, ui.scope_id().with(column.title()), Sense::click())
                .clicked()
            {
                new_key = Some(key);
            }
        }
        let active = key.is_some_and(is_marked);
        let title_rect = painter.text(
            pos2(right, header.center().y),
            Align2::RIGHT_CENTER,
            t(column.title()),
            if active {
                semibold(12.0)
            } else {
                regular(12.0)
            },
            if active {
                colors(ui.ctx()).ink
            } else {
                colors(ui.ctx()).ink_faint
            },
        );
        if active {
            painter.text(
                pos2(title_rect.left() - 4.0, header.center().y),
                Align2::RIGHT_CENTER,
                direction,
                icons(8.0),
                colors(ui.ctx()).ink,
            );
        }
        if matches!(
            column,
            Column::Pid | Column::Publisher | Column::Description
        ) {
            ui.interact(
                Rect::from_min_max(
                    pos2(right - column.width(), header.top()),
                    pos2(right, header.bottom()),
                ),
                ui.scope_id().with(("column-hint", column.title())),
                Sense::hover(),
            )
            .on_hover_text(t(if matches!(column, Column::Publisher | Column::Description) {
                "Executable file metadata, not a verified signature. For groups, this describes the representative process. Unavailable values are shown as a dash; recordings do not contain this metadata."
            } else {
                "For groups, PID and process name identify the representative process."
            }));
        }
    }
    for (column, offset) in &layout.extra {
        painter.text(
            pos2(header.right() - offset - 10.0, header.center().y),
            Align2::RIGHT_CENTER,
            t(column.title),
            if column.marked {
                semibold(12.0)
            } else {
                regular(12.0)
            },
            if column.marked {
                colors(ui.ctx()).ink
            } else {
                colors(ui.ctx()).ink_faint
            },
        );
    }
    process_columns::menu(
        ui,
        Rect::from_min_size(header.min, vec2(22.0, 22.0)),
        persist_columns(app),
        &layout.extra_choices,
    );
    new_key
}

/// Apply row clicks after rendering.
#[derive(Default)]
struct Actions {
    toggle: Option<String>,
    pick: Option<Picked>,
    menu: Option<(Picked, MenuChoice)>,
}

impl Actions {
    fn apply(self, app: &mut App, ui: &egui::Ui) {
        if let Some(path) = self.toggle
            && !app.expanded.remove(&path)
        {
            app.expanded.insert(path);
        }
        if let Some(node) = self.pick {
            app.select(node);
        }
        if let Some((node, choice)) = self.menu {
            apply_menu(app, ui, &node, choice);
        }
    }
}

/// A section heading or process group row.
fn draw_line(
    app: &App,
    ui: &mut egui::Ui,
    line: &Line,
    width: f32,
    layout: &Layout,
    scale: &Scale,
    actions: &mut Actions,
) {
    let (rect, response) = ui.allocate_exact_size(vec2(width - 10.0, ROW_HEIGHT), Sense::click());
    let painter = ui.painter_at(rect);
    let row = match line {
        Line::Section(section) => {
            crate::kit::describe(ui, &response, t(section.kind.title()));
            draw_section(&painter, rect, section, &response, layout);
            draw_values(app, ui, rect, line, layout, scale);
            if response.clicked() {
                actions.toggle = Some(section.kind.key().to_string());
            }
            return;
        }
        Line::Row(row) => row,
    };
    let filtering = !app.filter.is_empty() && app.page == crate::app::Page::Processes;
    crate::kit::describe(ui, &response, &row.node.label);
    // A project and its oldest session share a representative. Highlight only the matching row.
    if app
        .selection
        .as_ref()
        .is_some_and(|node| crate::details::same_row(&row.node, node))
    {
        painter.rect_filled(rect, 3.0, with_alpha(colors(ui.ctx()).accent, 46));
    } else if response.hovered() {
        painter.rect_filled(rect, 3.0, with_alpha(colors(ui.ctx()).ink, 10));
    }
    painter.line_segment(
        [
            pos2(rect.left(), rect.top()),
            pos2(rect.right(), rect.top()),
        ],
        Stroke::new(1.0, with_alpha(colors(ui.ctx()).line, 90)),
    );

    let indent = rect.left() + 8.0 + (row.depth + 1) as f32 * 16.0;
    let mut toggle_hit = false;
    if row.has_children {
        let glyph = if app.expanded.contains(&row.path) || filtering {
            icon::EXPANDED
        } else {
            icon::COLLAPSED
        };
        painter.text(
            pos2(indent, rect.center().y),
            Align2::LEFT_CENTER,
            glyph,
            icons(9.0),
            colors(ui.ctx()).ink_soft,
        );
        let pointer = response.interact_pointer_pos();
        toggle_hit = pointer.is_some_and(|pointer| pointer.x < indent + 15.0);
    }
    let mut x = indent + 17.0;
    let app_icon_rect = Rect::from_center_size(pos2(x + 8.0, rect.center().y), vec2(16.0, 16.0));
    crate::app_icons::paint(
        ui,
        &painter.with_clip_rect(Rect::from_min_max(
            rect.min,
            pos2(rect.right() - layout.occupied - 4.0, rect.max.y),
        )),
        app_icon_rect,
        &row.node,
        app.local()
            .and_then(|local| local.cache_key(row.node.key))
            .as_ref(),
        !app.demo && !app.is_reviewing(),
    );
    x += 22.0;
    let mut response = response;
    if let Some((glyph, color)) = kind_mark(row.node.kind, ui.ctx()) {
        painter.text(
            pos2(x, rect.center().y),
            Align2::LEFT_CENTER,
            glyph,
            icons(10.5),
            color,
        );
        let mark_rect =
            Rect::from_min_max(pos2(x - 3.0, rect.top()), pos2(x + 14.0, rect.bottom()));
        if response
            .hover_pos()
            .is_some_and(|pointer| mark_rect.contains(pointer))
            && let Some(hint) = kind_hint(row.node.kind)
        {
            response = response.on_hover_text(t(hint));
        }
        x += 16.0;
    }
    let mut label = row.node.label.clone();
    if row.node.count > 1 {
        label.push_str(&format!("  ×{}", row.node.count));
    }
    let name_clip = painter.with_clip_rect(Rect::from_min_max(
        rect.min,
        pos2(rect.right() - layout.occupied - 8.0, rect.max.y),
    ));
    name_clip.text(
        pos2(x, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        if row.depth == 0 {
            semibold(13.0)
        } else {
            regular(13.0)
        },
        colors(ui.ctx()).ink,
    );

    draw_values(app, ui, rect, line, layout, scale);
    for (column, offset) in &layout.extra {
        painter.text(
            pos2(rect.right() - offset, rect.center().y),
            Align2::RIGHT_CENTER,
            (column.text)(&row.node),
            regular(13.0),
            if column.marked {
                colors(ui.ctx()).ink
            } else {
                colors(ui.ctx()).ink_soft
            },
        );
    }
    let file_info = if layout
        .columns
        .iter()
        .any(|(column, _)| matches!(column, Column::Description | Column::Publisher))
    {
        crate::process_info::get(
            ui.ctx(),
            &row.node,
            app.local()
                .and_then(|local| local.cache_key(row.node.key))
                .as_ref(),
            !app.demo && !app.is_reviewing(),
        )
    } else {
        None
    };
    for &(column, offset) in &layout.columns {
        let right = rect.right() - offset;
        let clip = painter.with_clip_rect(Rect::from_min_max(
            pos2(right - column.width() + 10.0, rect.top()),
            pos2(right, rect.bottom()),
        ));
        let text = match column {
            Column::Pid if row.node.kind == NodeKind::System => "–".to_string(),
            Column::Pid => row.node.key.pid.to_string(),
            Column::Executable => app
                .data
                .source_catalog()
                .get(&row.node.key)
                .map_or_else(|| "–".to_string(), |meta| meta.name.clone()),
            Column::Description => file_info
                .as_ref()
                .and_then(|info| info.description.clone())
                .unwrap_or_else(|| "–".into()),
            Column::Publisher => file_info
                .as_ref()
                .and_then(|info| info.company.clone())
                .unwrap_or_else(|| "–".into()),
            Column::Kind => t(match row.node.kind {
                NodeKind::Agent => "Agent",
                NodeKind::Application => "Application",
                NodeKind::System => "System",
                NodeKind::Orphan => "Without agent",
                NodeKind::Process => "Process",
            })
            .to_string(),
            Column::History => {
                if row.depth == 0 || row.node.usage.cpu_percent > 0.05 {
                    let series = app.data.cpu_series(&row.node.members);
                    draw_sparkline(
                        &clip,
                        Rect::from_min_max(
                            pos2(right - 120.0, rect.top() + 8.0),
                            pos2(right - 26.0, rect.bottom() - 8.0),
                        ),
                        &series,
                        3.0,
                        colors(ui.ctx()).cpu,
                    );
                    let title = format!("{} · {}", t("CPU history"), row.node.label);
                    let bounds = Rect::from_min_max(
                        pos2(right - 120.0, rect.center().y - 9.0),
                        pos2(right - 5.0, rect.center().y + 9.0),
                    );
                    if crate::kit::expand_button(ui, bounds, &title) {
                        crate::chart_view::spark(
                            ui,
                            app,
                            &title,
                            &series,
                            colors(ui.ctx()).cpu,
                            crate::chart_view::Unit::Percent,
                            3.0,
                        );
                    }
                }
                continue;
            }
            _ => continue,
        };
        if matches!(
            column,
            Column::Description | Column::Publisher | Column::Executable
        ) && response
            .hover_pos()
            .is_some_and(|point| clip.clip_rect().contains(point))
        {
            response = response.on_hover_text(&text);
        }
        clip.text(
            pos2(right, rect.center().y),
            Align2::RIGHT_CENTER,
            text,
            regular(12.0),
            colors(ui.ctx()).ink_soft,
        );
    }

    if response.clicked() {
        if toggle_hit {
            actions.toggle = Some(row.path.clone());
        } else {
            actions.pick = Some(app.data.pick(&row.node));
        }
    }
    if response.double_clicked() && row.has_children {
        actions.toggle = Some(row.path.clone());
    }
    let can_act = app.can_act();
    response.context_menu(|ui| {
        if let Some(choice) = row_menu(ui, can_act) {
            actions.menu = Some((app.data.pick(&row.node), choice));
            ui.close();
        }
    });
}

/// Symbol before the name for agents and what they left running.
pub fn kind_mark(kind: NodeKind, context: &egui::Context) -> Option<(&'static str, egui::Color32)> {
    match kind {
        NodeKind::Agent => Some((icon::BOLT, colors(context).accent)),
        NodeKind::Orphan => Some((icon::WARNING, colors(context).warning)),
        _ => None,
    }
}

/// Explanation of the symbol before the name.
pub fn kind_hint(kind: NodeKind) -> Option<&'static str> {
    match kind {
        NodeKind::Agent => Some(
            "AI agent: a coding assistant such as Claude Code, Codex or OpenCode, recognized by its program name or command line. The programs it starts are grouped under its session.",
        ),
        NodeKind::Orphan => Some(
            "Without agent: an agent session started these programs, but the agent has ended or could not be found. The programs are still running.",
        ),
        _ => None,
    }
}

/// Column positions for the current window width.
struct Layout<'a> {
    columns: Vec<(Column, f32)>,
    extra: Vec<(&'a TopColumn<'a>, f32)>,
    extra_choices: Vec<&'static str>,
    occupied: f32,
}

const EXTRA_WIDTH: f32 = 90.0;

impl Layout<'_> {
    fn min_width(&self) -> f32 {
        self.occupied + 250.0
    }
}

/// Fixed reference values for bars.
struct Scale {
    /// Installed RAM, or zero if unknown.
    ram: u64,
    /// Shared scale for reads and writes, labeled above.
    io: f32,
}

/// Show physical memory as in Task Manager. Recordings lack this metric, so use private bytes for
/// them.
pub fn memory_of(usage: &ProcUsage) -> u64 {
    if usage.private_working_set > 0 {
        usage.private_working_set
    } else {
        usage.private_bytes
    }
}

/// Right-aligned row values with a thin bar below each.
fn draw_values(app: &App, ui: &egui::Ui, rect: Rect, line: &Line, layout: &Layout, scale: &Scale) {
    let (usage, name, strong) = match line {
        Line::Section(section) => (&section.usage, t(section.kind.title()), true),
        Line::Row(row) => (&row.node.usage, row.node.label.as_str(), false),
    };
    let painter = ui.painter_at(rect);
    let right = rect.right();
    let ram_share = if scale.ram > 0 {
        memory_of(usage) as f32 / scale.ram as f32
    } else {
        0.0
    };
    for &(column, offset) in &layout.columns {
        let (text, share, color) = match column {
            Column::Cpu => (
                format!("{} %", crate::i18n::decimal(usage.cpu_percent, 1)),
                usage.cpu_percent / 100.0,
                colors(painter.ctx()).cpu,
            ),
            Column::Memory => (
                bytes(memory_of(usage) as f64),
                ram_share,
                colors(painter.ctx()).memory,
            ),
            Column::Read => (
                rate(usage.read_bytes_per_s),
                usage.read_bytes_per_s / scale.io,
                colors(painter.ctx()).disk,
            ),
            Column::Write => (
                rate(usage.write_bytes_per_s),
                usage.write_bytes_per_s / scale.io,
                colors(painter.ctx()).disk,
            ),
            Column::Gpu => (
                if usage.gpu_percent >= 0.5 {
                    format!("{:.0} %", usage.gpu_percent)
                } else {
                    "–".into()
                },
                usage.gpu_percent / 100.0,
                colors(painter.ctx()).heat,
            ),
            _ => continue,
        };
        let x = right - offset;
        painter.text(
            pos2(x, rect.center().y - 3.0),
            Align2::RIGHT_CENTER,
            &text,
            if strong {
                semibold(13.0)
            } else {
                regular(13.0)
            },
            colors(painter.ctx()).ink,
        );
        let track = Rect::from_min_max(
            pos2(
                x - BAR_WIDTH.min(column.width() - 12.0),
                rect.bottom() - 7.0,
            ),
            pos2(x, rect.bottom() - 5.0),
        );
        painter.rect_filled(track, 1.0, with_alpha(colors(painter.ctx()).ink, 14));
        let share = share.clamp(0.0, 1.0);
        if share > 0.0 {
            let filled = Rect::from_min_max(
                track.min,
                pos2(
                    track.left() + track.width() * share.max(0.03),
                    track.bottom(),
                ),
            );
            painter.rect_filled(filled, 1.0, color);
        }
        let bounds = Rect::from_min_max(
            pos2(x - column.width() + 4.0, rect.top()),
            pos2(x, rect.bottom()),
        );
        let label = t(column.title());
        if crate::kit::compact_expand_button(
            ui,
            bounds,
            pos2(bounds.left() + 9.0, bounds.center().y),
            &format!("{name} · {label}"),
        ) {
            let percent = crate::chart_view::Unit::Percent;
            let value = match column {
                Column::Cpu => percent.format(usage.cpu_percent),
                Column::Gpu => percent.format(usage.gpu_percent),
                Column::Memory => format!("{text} / {}", bytes(scale.ram as f64)),
                _ => format!("{text} / {}", rate(scale.io)),
            };
            crate::chart_view::bars(ui, app, name, vec![(label.into(), value, share, color)]);
        }
    }
}

/// List sections for applications, agents and the operating system.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SectionKind {
    Apps,
    Agents,
    System,
}

impl SectionKind {
    fn of(kind: NodeKind) -> Self {
        match kind {
            NodeKind::Agent | NodeKind::Orphan => Self::Agents,
            NodeKind::System => Self::System,
            NodeKind::Application | NodeKind::Process => Self::Apps,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Apps => "Apps",
            Self::Agents => "Agents",
            Self::System => "System & services",
        }
    }

    /// Collapsed while this key is in `App::expanded`.
    fn key(self) -> &'static str {
        match self {
            Self::Apps => "#collapsed:apps",
            Self::Agents => "#collapsed:agents",
            Self::System => "#collapsed:system",
        }
    }
}

struct Section {
    kind: SectionKind,
    groups: usize,
    processes: usize,
    usage: ProcUsage,
    collapsed: bool,
}

enum Line {
    Section(Section),
    Row(Row),
}

/// Rows with section headings. Sort each section independently.
fn build_lines(tree: &[Node], filter: &str, app: &App) -> Vec<Line> {
    let mut lines = Vec::new();
    for kind in [SectionKind::Apps, SectionKind::Agents, SectionKind::System] {
        let nodes: Vec<Node> = tree
            .iter()
            .filter(|node| SectionKind::of(node.kind) == kind)
            .filter(|node| matches_filter(node, filter, app))
            .cloned()
            .collect();
        if nodes.is_empty() {
            continue;
        }
        let mut usage = ProcUsage::default();
        for node in &nodes {
            usage.cpu_percent += node.usage.cpu_percent;
            usage.private_bytes += node.usage.private_bytes;
            usage.private_working_set += node.usage.private_working_set;
            usage.read_bytes_per_s += node.usage.read_bytes_per_s;
            usage.write_bytes_per_s += node.usage.write_bytes_per_s;
            usage.gpu_percent += node.usage.gpu_percent;
        }
        // Keep filtered sections open to expose all matches.
        let collapsed = filter.is_empty() && app.expanded.contains(kind.key());
        lines.push(Line::Section(Section {
            kind,
            groups: nodes.len(),
            processes: nodes.iter().map(|node| node.members.len()).sum(),
            usage,
            collapsed,
        }));
        if !collapsed {
            let mut rows = Vec::new();
            flatten(&nodes, 0, "", filter, app, &mut rows);
            lines.extend(rows.into_iter().map(Line::Row));
        }
    }
    lines
}

fn draw_section(
    painter: &egui::Painter,
    rect: Rect,
    section: &Section,
    response: &egui::Response,
    layout: &Layout,
) {
    painter.rect_filled(
        rect,
        3.0,
        with_alpha(
            colors(painter.ctx()).ink,
            if response.hovered() { 16 } else { 8 },
        ),
    );
    painter.text(
        pos2(rect.left() + 8.0, rect.center().y),
        Align2::LEFT_CENTER,
        if section.collapsed {
            icon::COLLAPSED
        } else {
            icon::EXPANDED
        },
        icons(9.0),
        colors(painter.ctx()).ink_soft,
    );
    let name_painter = painter.with_clip_rect(Rect::from_min_max(
        rect.min,
        pos2(rect.right() - layout.occupied - 8.0, rect.bottom()),
    ));
    let title = name_painter.text(
        pos2(rect.left() + 25.0, rect.center().y),
        Align2::LEFT_CENTER,
        t(section.kind.title()),
        semibold(13.5),
        colors(painter.ctx()).ink,
    );
    name_painter.text(
        pos2(title.right() + 8.0, rect.center().y),
        Align2::LEFT_CENTER,
        tf(
            "{} groups · {} processes",
            &[&section.groups.to_string(), &section.processes.to_string()],
        ),
        regular(12.0),
        colors(painter.ctx()).ink_soft,
    );
}

/// Round the read/write scale to 1, 2 or 5 times a power of ten in MiB, with a 1 MiB minimum.
fn io_scale(tree: &[Node]) -> f32 {
    const MIB: f32 = 1024.0 * 1024.0;
    let peak = tree
        .iter()
        .map(|node| {
            node.usage
                .read_bytes_per_s
                .max(node.usage.write_bytes_per_s)
        })
        .fold(0.0, f32::max)
        / MIB;
    if peak <= 1.0 {
        return MIB;
    }
    let magnitude = 10f32.powf(peak.log10().floor());
    for factor in [1.0, 2.0, 5.0, 10.0] {
        if peak <= factor * magnitude {
            return factor * magnitude * MIB;
        }
    }
    peak * MIB
}
