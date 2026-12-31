//! Sidebar with the selected row's identity, resource use and available actions.

use eframe::egui::{self, Align2, RichText, Sense, pos2, vec2};
use mon_collect::catalog::display_name;
use mon_collect::tree::{Node, NodeKind, build_flat};
use mon_model::ProcKey;

use crate::app::{App, Page};
use crate::charts::draw_sparkline;
use crate::data::ProcessView;
use crate::i18n::t;
use crate::kit;
use crate::source::Picked;
use crate::theme::{bytes, colors, icon, icons, rate, regular, semibold};

fn find_where<'a>(nodes: &'a [Node], test: &impl Fn(&Node) -> bool) -> Option<&'a Node> {
    nodes.iter().find_map(|node| {
        if test(node) {
            Some(node)
        } else {
            find_where(&node.children, test)
        }
    })
}

/// Check whether `node` and `wanted` represent the same row. A project and a session in its root
/// directory can share a label and representative when another session joins. Also compare whether
/// the row groups sessions.
pub(crate) fn same_row(node: &Node, wanted: &Node) -> bool {
    node.key == wanted.key
        && node.label == wanted.label
        && (node.kind != NodeKind::Agent || (node.count > 1) == (wanted.count > 1))
}

/// Find the selection in current data and report whether it is still the same row. Keep a project
/// selected while any session survives, following the last one to its own row. Follow a selected
/// session even when it moves under a project.
pub(crate) fn find_node<'a>(roots: &'a [Node], wanted: &Node) -> Option<(&'a Node, bool)> {
    if let Some(node) = find_where(roots, &|node| same_row(node, wanted)) {
        return Some((node, true));
    }
    // What an agent left running stays one row while its oldest program, the representative, ends.
    // Its name changes once the agent that ended is known.
    if wanted.kind == NodeKind::Orphan {
        let left_over = |same_name: bool| {
            find_where(roots, &|node| {
                node.kind == NodeKind::Orphan
                    && (!same_name || node.label == wanted.label)
                    && node
                        .members
                        .iter()
                        .any(|member| wanted.members.contains(member))
            })
        };
        return left_over(true)
            .or_else(|| left_over(false))
            .map(|node| (node, false));
    }
    if wanted.kind != NodeKind::Agent {
        return None;
    }
    let session = |node: &Node| node.kind == NodeKind::Agent && node.count == 1;
    let moved = if wanted.count > 1 {
        find_where(roots, &|node| {
            node.kind == NodeKind::Agent
                && node.count > 1
                && node.label == wanted.label
                && node
                    .members
                    .iter()
                    .any(|member| wanted.members.contains(member))
        })
        .or_else(|| {
            find_where(roots, &|node| {
                session(node) && wanted.members.contains(&node.key)
            })
        })
    } else {
        find_where(roots, &|node| session(node) && node.key == wanted.key)
    };
    moved.map(|node| (node, false))
}

/// Finds a selected program that still runs but whose row is gone, for example because its agent was
/// found and its row joined the agent's. Never picks a row with further programs, since actions
/// apply to the whole row.
fn find_program(app: &mut App, selected: &Picked) -> Option<Picked> {
    // The ungrouped process lists name each process with its PID.
    if app.process_view != ProcessView::Grouped {
        app.data.prepare_view(app.cursor_ms, app.process_view);
        let nodes = app.data.view_nodes(app.cursor_ms, app.process_view);
        if let Some(node) = find_where(nodes, &|node| same_row(node, selected)) {
            return Some(app.data.pick(node));
        }
    }
    let running = |key: &ProcKey| {
        app.data
            .active_tree(app.cursor_ms)
            .iter()
            .any(|root| root.members.contains(key))
    };
    let (key, moved) = match selected.kind {
        NodeKind::Orphan => (*selected.members.iter().find(|key| running(key))?, true),
        NodeKind::Application => (selected.key, true),
        NodeKind::Process => (selected.key, false),
        NodeKind::Agent | NodeKind::System => return None,
    };
    if !running(&key) {
        return None;
    }
    // The Agents page shows single programs that the process list groups.
    let wanted = |node: &Node| {
        if moved {
            node.key == key
        } else {
            same_row(node, selected)
        }
    };
    let board = crate::agents::prepare(app);
    let shown = board
        .nodes()
        .find_map(|node| find_where(std::slice::from_ref(node), &wanted))
        .map(|node| app.data.pick(node));
    let found = shown.or_else(|| {
        let usage = app.data.usage_at(app.cursor_ms);
        build_flat(&[key], app.data.source_catalog(), &usage)
            .first()
            .map(|node| app.data.pick(node))
    });
    if moved {
        app.selection.clone_from(&found);
    }
    found
}

fn row(ui: &mut egui::Ui, glyph: &str, title: &str, value: String) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::hover());
    let painter = ui.painter_at(rect);
    painter.text(
        pos2(rect.left(), rect.center().y),
        Align2::LEFT_CENTER,
        glyph,
        icons(11.5),
        colors(ui.ctx()).ink_faint,
    );
    painter.text(
        pos2(rect.left() + 20.0, rect.center().y),
        Align2::LEFT_CENTER,
        t(title),
        regular(12.5),
        colors(ui.ctx()).ink_soft,
    );
    painter.text(
        pos2(rect.right(), rect.center().y),
        Align2::RIGHT_CENTER,
        value,
        semibold(13.0),
        colors(ui.ctx()).ink,
    );
    response
}

/// Milliseconds between the Windows (1601) and Unix (1970) epochs.
pub(crate) const FILETIME_UNIX_OFFSET_MS: u64 = 11_644_473_600_000;

/// Draw a small heading with a right-aligned action.
fn caption(ui: &mut egui::Ui, title: &str, action: impl FnOnce(&mut egui::Ui)) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(t(title))
                .font(regular(11.5))
                .color(colors(ui.ctx()).ink_faint),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), action);
    });
}

/// Read the path once per selection. Exited processes have no current path and remote paths cannot
/// be read locally.
fn selection_path(app: &mut App, node: &Node) -> Option<String> {
    if app.demo || app.is_reviewing() || !app.shows_local() {
        return None;
    }
    if app
        .selection_path
        .as_ref()
        .is_none_or(|(key, _)| *key != node.key)
    {
        let path = app
            .local()
            .and_then(|local| local.cache_key(node.key))
            .and_then(|process| process.image_path());
        app.selection_path = Some((node.key, path));
    }
    app.selection_path
        .as_ref()
        .and_then(|(_, path)| path.clone())
}

pub fn show(app: &mut App, ui: &mut egui::Ui) {
    let Some(selected) = app.selection.clone() else {
        return;
    };
    // Refresh only selections from the displayed data to avoid assigning them the wrong source.
    if !app.shows_origin_of(&selected) {
        app.selection = None;
        return;
    }
    let found = find_node(app.data.active_tree(app.cursor_ms), &selected);
    let mut live = found.map(|(node, _)| app.data.pick(node));
    // Follow the selection when it changes rows so the tables highlight the right one.
    if found.is_some_and(|(_, same)| !same) {
        app.selection.clone_from(&live);
    }
    if live.is_none() {
        live = find_program(app, &selected);
    }
    let node = live.clone().unwrap_or_else(|| selected.clone());

    ui.horizontal(|ui| {
        let (glyph, color) = match node.kind {
            NodeKind::Agent => (icon::BOLT, crate::theme::colors(ui.ctx()).accent),
            NodeKind::Orphan => (icon::WARNING, colors(ui.ctx()).warning),
            NodeKind::System => (icon::PROCESS, colors(ui.ctx()).ink_soft),
            _ => (icon::PROCESS, colors(ui.ctx()).ink_soft),
        };
        let mark = ui.label(RichText::new(glyph).font(icons(15.0)).color(color));
        if let Some(hint) = crate::processes::kind_hint(node.kind) {
            mark.on_hover_text(t(hint));
        }
        ui.label(RichText::new(&node.label).font(semibold(16.0)));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if kit::glyph_button(ui, icon::CLOSE, "Close (Esc)").clicked() {
                app.selection = None;
            }
        });
    });
    if live.is_none() {
        ui.label(
            RichText::new(t("No longer running"))
                .font(regular(12.0))
                .color(colors(ui.ctx()).warning),
        );
    }
    if node.kind == NodeKind::Orphan {
        ui.label(
            RichText::new(t(
                "The agent that started this has ended or could not be found",
            ))
            .font(regular(12.0))
            .color(colors(ui.ctx()).warning),
        );
    }

    let series = app.data.cpu_series(&node.members);
    let (spark, _) = ui.allocate_exact_size(vec2(ui.available_width(), 46.0), Sense::hover());
    draw_sparkline(
        &ui.painter_at(spark),
        egui::Rect::from_min_max(spark.min, spark.max - vec2(27.0, 0.0)),
        &series,
        3.0,
        colors(ui.ctx()).cpu,
    );
    let title = format!("{} · {}", t("CPU history"), node.label);
    if kit::expand_button(ui, spark, &title) {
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
    ui.add_space(4.0);

    let usage = node.usage;
    row(
        ui,
        icon::CPU,
        "CPU",
        format!("{} %", crate::i18n::decimal(usage.cpu_percent, 1)),
    );
    // Match the lists by showing physical memory in use and committed memory.
    row(
        ui,
        icon::MEMORY,
        "Memory",
        bytes(crate::processes::memory_of(&usage) as f64),
    )
    .on_hover_text(t(
        "Private memory in RAM (private working set), as in the lists and in Task Manager.",
    ));
    if usage.private_working_set > 0 {
        row(
            ui,
            icon::MEMORY,
            "Committed",
            bytes(usage.private_bytes as f64),
        )
        .on_hover_text(t(
            "Private memory the processes have reserved, including what Windows has moved to the page file or compressed. Usually larger than the memory in RAM.",
        ));
    }
    if usage.net_received_per_s + usage.net_sent_per_s >= 1.0 {
        row(
            ui,
            icon::NETWORK,
            "Network",
            format!(
                "↓ {}   ↑ {}",
                rate(usage.net_received_per_s),
                rate(usage.net_sent_per_s)
            ),
        );
    }
    row(ui, icon::DOWN, "Read", rate(usage.read_bytes_per_s));
    row(ui, icon::UP, "Write", rate(usage.write_bytes_per_s));
    // On a computer with several cards, name the one that works. Loads on different cards do not add
    // up.
    let loads = app
        .data
        .index_at(app.cursor_ms)
        .map(|index| &app.data.source_frames()[index])
        .filter(|frame| !frame.gpu_loads.is_empty())
        .map(|frame| mon_model::gpu_loads(&frame.gpu_loads, &node.members));
    if let Some(loads) = loads {
        for (index, load) in loads.iter().enumerate() {
            if *load >= 0.5 {
                row(
                    ui,
                    icon::GPU,
                    &format!("GPU {index}"),
                    format!("{load:.0} %"),
                );
            }
        }
        if usage.gpu_memory_bytes > 0 {
            row(
                ui,
                icon::GPU,
                "Graphics memory",
                bytes(usage.gpu_memory_bytes as f64),
            );
        }
    } else if usage.gpu_percent >= 0.5 || usage.gpu_memory_bytes > 0 {
        row(
            ui,
            icon::GPU,
            "GPU",
            format!(
                "{:.0} %, {}",
                usage.gpu_percent,
                bytes(usage.gpu_memory_bytes as f64)
            ),
        );
    }
    if usage.hard_faults_per_s >= 1.0 {
        row(
            ui,
            icon::DROP,
            "Hard faults",
            format!("{:.0}/s", usage.hard_faults_per_s),
        );
    }
    row(ui, icon::LIST, "Processes", node.members.len().to_string());
    row(ui, icon::PROCESS, "Threads", usage.threads.to_string());
    row(ui, icon::INFO, "PID", node.key.pid.to_string());
    // FILETIME counts 100 ns units since 1601. Start time distinguishes same-named sessions.
    let started_ms = (node.key.start_time / 10_000).saturating_sub(FILETIME_UNIX_OFFSET_MS);
    if started_ms > 0 && !app.demo {
        let running = mon_runtime::now_ms().saturating_sub(started_ms) / 1000;
        row(
            ui,
            icon::HISTORY,
            "Running for",
            crate::theme::duration(running),
        );
    }

    let mut listening = Vec::new();
    let mut established = 0;
    for key in &node.members {
        if let Some(tcp) = app.data.tcp.get(&key.pid) {
            listening.extend(tcp.listening.iter().copied());
            established += tcp.established;
        }
    }
    listening.sort_unstable();
    listening.dedup();
    if established > 0 {
        row(ui, icon::NETWORK, "Connections", established.to_string());
    }
    if !listening.is_empty() {
        let text = listening
            .iter()
            .take(6)
            .map(u16::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        row(ui, icon::NETWORK, "Listening", text);
    }

    // Process actions
    ui.add_space(8.0);
    let (targets, _) = app.targets_of(&node);
    let enabled = app.can_act() && !targets.is_empty() && live.is_some();
    ui.add_enabled_ui(enabled, |ui| {
        ui.horizontal_wrapped(|ui| {
            let throttled = targets
                .iter()
                .any(|target| app.throttled.contains(&target.key()));
            let (text, tip) = if throttled {
                ("Unthrottle", "Restore normal priority")
            } else {
                (
                    "Throttle",
                    "Efficiency mode and lowest priority. Keeps running, uses less.",
                )
            };
            if crate::source::CAN_THROTTLE
                && kit::icon_button(ui, icon::THROTTLE, text, tip).clicked()
            {
                app.toggle_throttle(&targets);
            }
            let suspended = targets
                .iter()
                .any(|target| app.suspended.contains(&target.key()));
            let (glyph, text) = if suspended {
                (icon::PLAY, "Resume")
            } else {
                (icon::PAUSE, "Suspend")
            };
            if kit::icon_button(ui, glyph, text, "").clicked() {
                app.toggle_suspend(&targets);
            }
            let end = egui::Button::new(
                RichText::new(format!("{}  {}", icon::STOP, t("End…")))
                    .font(icons(12.5))
                    .color(colors(ui.ctx()).critical),
            );
            if ui.add(end).on_hover_text("Del").clicked() {
                app.request_end(&node);
            }
        });
    });
    if !enabled && live.is_some() && node.kind != NodeKind::System && !app.can_act() {
        let reason = if !app.shows_local() {
            "Only possible on this computer"
        } else {
            "Only available in the live view"
        };
        ui.label(
            RichText::new(t(reason))
                .font(regular(11.5))
                .color(colors(ui.ctx()).ink_faint),
        );
    }
    if node.kind == NodeKind::System && targets.is_empty() {
        ui.label(
            RichText::new(t("Protected system process"))
                .font(regular(11.5))
                .color(colors(ui.ctx()).ink_faint),
        );
    }

    // Origin
    let catalog = app.data.source_catalog();
    let mut chain = Vec::new();
    for starter in catalog
        .start_chain(&node.key)
        .take(crate::analysis::MAX_CHAIN)
    {
        // The programs between the agent and this one were never seen.
        if starter.by_session {
            chain.push("…".to_string());
        }
        let name = catalog.get(&starter.key).map_or("", |meta| &meta.name);
        chain.push(display_name(name).to_string());
    }
    // A row that groups sessions has no single session.
    let session = (node.kind != NodeKind::System
        && (node.kind != NodeKind::Agent || node.count == 1))
        .then(|| catalog.agent_session(&node.key).cloned())
        .flatten();
    let command = catalog.get(&node.key).and_then(|meta| meta.command.clone());
    let directory = catalog
        .get(&node.key)
        .and_then(|meta| meta.directory.clone());
    ui.add_space(10.0);
    kit::rule(ui);
    ui.add_space(6.0);
    if !chain.is_empty() {
        chain.reverse();
        ui.label(
            RichText::new(t("Started by"))
                .font(regular(11.5))
                .color(colors(ui.ctx()).ink_faint),
        );
        ui.label(RichText::new(chain.join(" › ")).font(regular(12.5)));
        ui.add_space(4.0);
    }
    let work = (node.kind != NodeKind::Agent || node.count == 1)
        .then(|| crate::agents::work_of(app, node.key))
        .flatten();
    if let Some((title, task)) = work {
        let mut open = false;
        caption(ui, "Works for", |ui| {
            if app.page != Page::Agents {
                open = kit::glyph_button(ui, icon::BOLT, "Show agent").clicked();
            }
        });
        ui.add(egui::Label::new(RichText::new(title).font(semibold(12.5))).wrap());
        if let Some(task) = task {
            kit::soft(ui, &task, 12.0);
        }
        ui.add_space(4.0);
        if open {
            crate::agents::open(app, node.key);
        }
    }
    if let Some(session) = session {
        let mut copy = false;
        caption(ui, "Agent session", |ui| {
            copy = kit::glyph_button(ui, icon::COPY, "Copy").clicked();
        });
        ui.add(
            egui::Label::new(
                RichText::new(format!("{} · {}", session.agent, session.id))
                    .font(regular(11.5))
                    .color(colors(ui.ctx()).ink_soft),
            )
            .wrap(),
        )
        .on_hover_text(t(
            "Session ID the agent passes to the programs it starts. It identifies the session in the agent's own history.",
        ));
        ui.add_space(4.0);
        if copy {
            ui.ctx().copy_text(session.id);
            app.set_status(t("Copied").to_string(), true);
        }
    }
    // Treat remote paths as plain text.
    let local = app.shows_local();
    if let Some(directory) = directory {
        let mut open = false;
        caption(ui, "Working directory", |ui| {
            if local {
                open = kit::glyph_button(ui, icon::FOLDER, "Open in Explorer").clicked();
            }
        });
        ui.add(
            egui::Label::new(RichText::new(&directory).font(regular(11.5)).color(colors(ui.ctx()).ink_soft))
                .wrap(),
        )
        .on_hover_text(t(
            "Read when the agent started. A hint to the project; the agent may have changed folders since.",
        ));
        ui.add_space(4.0);
        if open && let Some(local) = app.local() {
            local.show_in_explorer(&directory, false);
        }
    }
    if let Some(path) = selection_path(app, &node) {
        let mut open = false;
        caption(ui, "Location", |ui| {
            open = kit::glyph_button(ui, icon::FOLDER, "Show in Explorer").clicked();
        });
        ui.add(
            egui::Label::new(
                RichText::new(&path)
                    .font(regular(11.5))
                    .color(colors(ui.ctx()).ink_soft),
            )
            .wrap(),
        );
        ui.add_space(4.0);
        if open && let Some(local) = app.local() {
            local.show_in_explorer(&path, true);
        }
    }
    if let Some(command) = command {
        let mut copy = false;
        caption(ui, "Command line", |ui| {
            copy = kit::glyph_button(ui, icon::COPY, "Copy").clicked();
        });
        if copy {
            ui.ctx().copy_text(command.clone());
            app.set_status(t("Copied").to_string(), true);
        }
        egui::ScrollArea::vertical()
            .max_height(140.0)
            .show(ui, |ui| {
                ui.add(
                    egui::Label::new(
                        RichText::new(command)
                            .font(regular(11.5))
                            .color(colors(ui.ctx()).ink_soft),
                    )
                    .wrap(),
                );
            });
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use mon_collect::catalog::Catalog;
    use mon_collect::tree::{NodeKind, build_tree};
    use mon_model::{ProcKey, ProcMeta};

    use super::find_node;

    fn key(pid: u32) -> ProcKey {
        ProcKey {
            pid,
            start_time: u64::from(pid),
        }
    }

    fn catalog() -> Catalog {
        let mut catalog = Catalog::default();
        for (pid, directory) in [
            (10, r"C:\examples\shop"),
            (20, r"C:\examples\shop\.worktrees\task-12"),
            (30, r"C:\examples\shop\.worktrees\task-13"),
        ] {
            catalog.insert(ProcMeta {
                key: key(pid),
                parent: None,
                parent_pid: 0,
                name: "claude.exe".to_string(),
                session: 1,
                command: None,
                directory: Some(directory.to_string()),
                inherited: Default::default(),
            });
        }
        catalog
    }

    #[test]
    fn selection_follows_sessions_into_and_out_of_a_project_row() {
        let catalog = catalog();
        let tree = |pids: &[u32]| {
            let live: Vec<ProcKey> = pids.iter().copied().map(key).collect();
            build_tree(&live, &catalog, &HashMap::new())
        };

        // A second session moves the first under a project row.
        let alone = tree(&[20]);
        assert_eq!(alone[0].label, "claude · task-12");
        let both = tree(&[10, 20]);
        let (session, same) = find_node(&both, &alone[0]).expect("Sitzung");
        assert!(!same);
        assert_eq!(session.label, "claude · task-12 · PID 20");

        // The project row shares its representative with the oldest session but retains its own
        // identity.
        let project = both[0].clone();
        assert_eq!(
            (project.kind, project.count, project.key),
            (NodeKind::Agent, 2, key(10))
        );
        let (found, same) = find_node(&both, &project).expect("Projektzeile");
        assert!(same);
        assert_eq!(found.count, 2);

        // Keep the project selected when the oldest session exits and a new one joins.
        let shifted = tree(&[20, 30]);
        let (found, same) = find_node(&shifted, &project).expect("Projektzeile");
        assert!(!same);
        assert_eq!(
            (found.label.as_str(), found.key),
            ("claude · shop", key(20))
        );

        // When only one session remains, select its row.
        let last = tree(&[20]);
        let (found, _) = find_node(&last, found).expect("letzte Sitzung");
        assert_eq!((found.label.as_str(), found.count), ("claude · task-12", 1));

        // Other missing rows have no replacement.
        assert!(find_node(&tree(&[30]), &alone[0]).is_none());
    }

    /// A session in the project directory shares the project's name and represents it. Keep only
    /// the session selected.
    #[test]
    fn a_session_in_the_project_folder_is_not_its_project_row() {
        let catalog = catalog();
        let tree = |pids: &[u32]| {
            let live: Vec<ProcKey> = pids.iter().copied().map(key).collect();
            build_tree(&live, &catalog, &HashMap::new())
        };
        let alone = tree(&[10]);
        assert_eq!(
            (alone[0].label.as_str(), alone[0].count),
            ("claude · shop", 1)
        );
        let both = tree(&[10, 20]);
        let project = &both[0];
        assert_eq!(
            (project.label.as_str(), project.key, project.count),
            ("claude · shop", key(10), 2)
        );
        assert!(!super::same_row(project, &alone[0]));

        let (session, same) = find_node(&both, &alone[0]).expect("Sitzung");
        assert!(!same);
        assert_eq!(
            (session.label.as_str(), session.count),
            ("claude · shop · PID 10", 1)
        );
        // Actions affect only the selected session.
        assert!(!session.members.contains(&key(20)));

        // Conversely, a selected project becomes the remaining session.
        let (found, same) = find_node(&alone, project).expect("letzte Sitzung");
        assert!(!same);
        assert_eq!((found.key, found.count), (key(10), 1));
    }
}
