//! Agents page: which agents run, what they are working on and what uses the processor and the
//! graphics card for them.
//! It only shows. Actions on processes stay in the details sidebar.

use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Align2, Color32, CornerRadius, Rect, RichText, Sense, pos2, vec2};
use mon_collect::catalog::Platform;
use mon_collect::tree::Node;
use mon_model::{GpuLoads, ProcKey, ProcUsage, SourceId};
use mon_plugin::host;
use mon_plugin::protocol::AgentReport;

use crate::agent_commands::Kind;
use crate::agent_work::{self, Agent, Board, Card, Job, State, Which, load};
use crate::app::{App, Page};
use crate::charts::{draw_bar, draw_sparkline};
use crate::devices::GpuIndex;
use crate::i18n::{t, tf};
use crate::kit::{self, Detail, Share, Stat, faint, line, percent, soft};
use crate::processes::memory_of;
use crate::theme::{brief, bytes, colors, duration, icon, icons, regular, semibold, with_alpha};

/// Agents with a color of their own in the bar.
const SLOTS: usize = 5;
/// Load from which an agent gets a color.
const NOTABLE: f32 = 0.5;
const REORDER_EVERY: Duration = Duration::from_secs(3);
/// How long the order stays after the last pointer movement, so that rows do not slip away.
const AIM_HOLD_S: f32 = 1.5;
/// Tasks shown before an agent is expanded.
const SHOWN_JOBS: usize = 3;
const SHOWN_PROCESSES: usize = 12;
const NARROW: f32 = 620.0;
/// Graphics memory worth mentioning.
const NOTABLE_MEMORY: u64 = 256 << 20;

type Built = (u64, Option<u64>, SourceId, bool);

#[derive(Default)]
pub struct AgentsState {
    board: Rc<Board>,
    built: Option<Built>,
    order: HashMap<String, usize>,
    ordered: Option<Instant>,
    slots: [Option<String>; SLOTS],
    /// Whether any agent uses the graphics card. All rows then keep a column for it.
    graphics: bool,
    /// Whether agents use several graphics cards. Loads then name their card.
    several: bool,
    /// Agent to scroll to after following a link.
    target: Option<String>,
    /// Data generation for which the extension last received the list of agents.
    pub watched: u64,
    /// Sample report that replaces the extension.
    pub sample: Option<AgentReport>,
}

impl AgentsState {
    pub fn new(sample: Option<AgentReport>) -> Self {
        Self {
            sample,
            ..Self::default()
        }
    }
}

/// Whether the page has an entry in the navigation.
pub fn available(app: &App) -> bool {
    app.agents.sample.is_some() || app.extensions.agents().is_some()
}

fn row_id(agent: &str) -> String {
    format!("agents/{agent}")
}

/// Opens the page at the agent that owns this process.
pub fn open(app: &mut App, key: ProcKey) {
    let id = app
        .agents
        .board
        .find(key)
        .map(|(agent, _)| agent.id.clone());
    if let Some(id) = id {
        app.expanded.insert(row_id(&id));
        app.agents.target = Some(id);
    }
    app.open(Page::Agents);
}

/// Work this process belongs to, for display on other pages: the agent's title and the task.
pub fn work_of(app: &mut App, key: ProcKey) -> Option<(String, Option<String>)> {
    if !available(app) {
        return None;
    }
    prepare(app);
    let (agent, job) = app.agents.board.find(key)?;
    Some((agent.title.clone(), job.map(|job| job.title.clone())))
}

/// Refreshes the board once per capture.
pub fn prepare(app: &mut App) -> Rc<Board> {
    // The report describes the present on this computer only.
    let live = app.shows_local() && app.cursor_ms.is_none() && !app.is_reviewing();
    let key = (app.data.generation, app.cursor_ms, app.source().id, live);
    if app.agents.built == Some(key) {
        return Rc::clone(&app.agents.board);
    }
    // The identity of the boot is rounded, too coarse to match a call with its program.
    #[cfg(target_os = "linux")]
    let boot_ms = crate::platform::system::boot_ms();
    #[cfg(not(target_os = "linux"))]
    let boot_ms = None::<u64>;
    let platform = app.data.source_catalog().platform();
    let (local, demo) = (app.shows_local(), app.demo);
    let started = move |key: ProcKey| match platform {
        _ if demo => None,
        Platform::Windows => {
            (key.start_time / 10_000).checked_sub(crate::details::FILETIME_UNIX_OFFSET_MS)
        }
        // Linux counts ticks of 10 ms since boot.
        Platform::Linux if local => {
            boot_ms.map(|boot| boot.saturating_add(key.start_time.saturating_mul(10)))
        }
        Platform::Linux | Platform::Unknown => None,
    };
    let frame = app
        .data
        .index_at(app.cursor_ms)
        .map(|index| &app.data.source_frames()[index]);
    let report = app
        .agents
        .sample
        .as_ref()
        .or_else(|| app.extensions.agents()?.agents.as_ref());
    let usage = app.data.usage_at(app.cursor_ms);
    let board = agent_work::build(&agent_work::Sources {
        tree: app.data.active_tree(app.cursor_ms),
        catalog: app.data.source_catalog(),
        usage: &usage,
        frame,
        report: report.filter(|_| live),
        started: &started,
        now_ms: moment(app),
    });
    app.agents.board = Rc::new(board);
    app.agents.built = Some(key);
    Rc::clone(&app.agents.board)
}

/// Time the page describes.
fn moment(app: &App) -> u64 {
    app.cursor_ms.unwrap_or_else(mon_runtime::now_ms)
}

/// Assigns ranks and colors. Both change only every few seconds and rest while the pointer moves.
fn arrange(state: &mut AgentsState, context: &egui::Context) {
    let aiming = context.input(|input| {
        input.pointer.has_pointer() && input.pointer.time_since_last_movement() < AIM_HOLD_S
    });
    let due = state
        .ordered
        .is_none_or(|at| !aiming && at.elapsed() >= REORDER_EVERY);
    if !due {
        return;
    }
    state.ordered = Some(Instant::now());
    let board = Rc::clone(&state.board);
    state.graphics = board
        .agents
        .iter()
        .any(|agent| agent.usage.gpu_percent >= NOTABLE);
    let used = |card: &&Card| card.shares.agents >= NOTABLE;
    state.several = board.cards.iter().filter(used).count() > 1;
    state.order = board
        .agents
        .iter()
        .enumerate()
        .map(|(rank, agent)| (agent.id.clone(), rank))
        .collect();
    let top: Vec<&str> = board
        .agents
        .iter()
        .filter(|agent| load(&agent.usage) >= NOTABLE)
        .take(SLOTS)
        .map(|agent| agent.id.as_str())
        .collect();
    // An agent keeps its color while it stays among the busiest.
    for slot in &mut state.slots {
        if slot.as_deref().is_some_and(|id| !top.contains(&id)) {
            *slot = None;
        }
    }
    for id in top {
        if state.slots.iter().flatten().any(|taken| taken == id) {
            continue;
        }
        if let Some(free) = state.slots.iter_mut().find(|slot| slot.is_none()) {
            *free = Some(id.to_string());
        }
    }
}

/// Colors in the order of the bar. Neighbors stay distinguishable with color vision deficiencies.
fn slot_colors(context: &egui::Context) -> [Color32; SLOTS] {
    let palette = colors(context);
    [
        palette.cpu,
        palette.network,
        palette.disk,
        palette.memory,
        palette.heat,
    ]
}

/// What the user chose. Applied after drawing.
enum Action {
    Toggle(String),
    /// Opens an agent and scrolls to it.
    Show(String),
    Select(Box<Node>),
    Settings,
}

pub fn show(app: &mut App, ui: &mut egui::Ui) {
    let board = prepare(app);
    arrange(&mut app.agents, ui.ctx());
    app.page_header(ui, icon::BOLT, "Agents");
    ui.add_space(6.0);
    let mut action = None;
    egui::ScrollArea::vertical()
        .id_salt("agents")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            notice(app, ui, &mut action);
            if app.data.index_at(app.cursor_ms).is_none() {
                soft(ui, t("Starting capture"), 13.0);
                return;
            }
            overview(app, ui, &board, &mut action);
            ui.add_space(12.0);
            lists(app, ui, &board, &mut action);
        });
    app.agents.target = None;
    match action {
        Some(Action::Toggle(id)) => {
            let id = row_id(&id);
            if !app.expanded.remove(&id) {
                app.expanded.insert(id);
            }
        }
        Some(Action::Show(id)) => {
            app.expanded.insert(row_id(&id));
            app.agents.target = Some(id);
        }
        Some(Action::Select(node)) => {
            let node = app.data.pick(&node);
            app.select(node);
        }
        Some(Action::Settings) => app.open(Page::Settings),
        None => {}
    }
}

/// Explains why titles and tasks are missing.
fn notice(app: &App, ui: &mut egui::Ui, action: &mut Option<Action>) {
    if app.agents.sample.is_some() && app.shows_local() && app.cursor_ms.is_none() {
        return;
    }
    let (text, warning, settings) = if !app.shows_local() {
        (
            t("Titles and tasks come from files on this computer. For other computers, only their programs are known.").to_string(),
            false,
            false,
        )
    } else if app.cursor_ms.is_some() || app.is_reviewing() {
        (
            t("Titles and tasks are not recorded. For past moments, only the programs are known.")
                .to_string(),
            false,
            false,
        )
    } else {
        let plugin = app
            .extensions
            .agents()
            .and_then(|entry| entry.plugin.as_ref());
        match plugin.map(|plugin| plugin.state()) {
            None => (
                t("The Agents extension is off. Without it, titles and tasks are missing.")
                    .to_string(),
                false,
                true,
            ),
            Some(host::State::Failed(reason)) => (
                tf(
                    "The Agents extension stopped: {}. Titles and tasks are missing.",
                    &[reason],
                ),
                true,
                true,
            ),
            Some(host::State::Restarting { reason, .. }) => (
                tf("The Agents extension restarts shortly: {}", &[reason]),
                true,
                false,
            ),
            Some(_) => return,
        }
    };
    ui.horizontal_wrapped(|ui| {
        let palette = colors(ui.ctx());
        let color = if warning {
            palette.warning
        } else {
            palette.ink_soft
        };
        let glyph = if warning { icon::WARNING } else { icon::INFO };
        ui.label(RichText::new(glyph).font(icons(13.0)).color(color));
        ui.label(RichText::new(text).font(regular(12.5)).color(color));
        if settings && kit::icon_button(ui, icon::SETTINGS, "Settings", "").clicked() {
            *action = Some(Action::Settings);
        }
    });
    ui.add_space(8.0);
}

fn overview(app: &App, ui: &mut egui::Ui, board: &Board, action: &mut Option<Action>) {
    let working = board
        .agents
        .iter()
        .filter(|agent| {
            agent.state == State::Working || (agent.state == State::Unknown && agent.is_active())
        })
        .count();
    let agents = board
        .agents
        .iter()
        .filter(|agent| agent.state != State::Left)
        .count();
    let waiting = board
        .agents
        .iter()
        .filter(|agent| agent.state == State::Waiting)
        .count();
    let jobs: usize = board.agents.iter().map(|agent| agent.jobs.len()).sum();
    let memory: u64 = board
        .agents
        .iter()
        .map(|agent| memory_of(&agent.usage))
        .sum();
    // Without agents the bars below say it all.
    if !board.agents.is_empty() {
        let mut stats = vec![
            Stat::new(
                "Agents working",
                tf("{} of {}", &[&working.to_string(), &agents.to_string()]),
            ),
            Stat::new("Running tasks", jobs.to_string()),
            Stat::new("Memory of the agents", bytes(memory as f64)),
        ];
        if waiting > 0 {
            stats.insert(
                1,
                Stat::warn("Waiting for your answer", waiting.to_string(), true),
            );
        }
        kit::stat_row(ui, &stats);
        ui.add_space(12.0);
    }
    kit::section_title(ui, "Who uses the computer");
    ui.add_space(4.0);
    kit::card(ui, |ui| loads(app, ui, board, action));
}

/// One bar each for the processor and the graphics cards. They share their colors and a legend.
fn loads(app: &App, ui: &mut egui::Ui, board: &Board, action: &mut Option<Action>) {
    let source = format!(
        "{} · {}",
        app.source().name,
        crate::theme::clock(moment(app))
    );
    let known: Vec<&Agent> = app
        .agents
        .slots
        .iter()
        .flatten()
        .filter_map(|id| board.agents.iter().find(|agent| agent.id == *id))
        .collect();
    let mut clicked = None;
    let rows: Vec<Vec<Share>> = std::iter::once(&board.processor)
        .chain(&board.cards)
        .map(|card| {
            let parts = parts(app, ui.ctx(), &known, card);
            let index = load_row(app, ui, board, card, &source, &parts);
            clicked = clicked.or(index);
            parts
        })
        .collect();
    // All bars have the same parts in the same order.
    let legend: Vec<(usize, &Share)> = (0..rows[0].len())
        .filter_map(|index| {
            let part = rows
                .iter()
                .map(|parts| &parts[index])
                .find(|part| part.value >= NOTABLE)?;
            part.glyph.is_some().then_some((index, part))
        })
        .collect();
    ui.add_space(2.0);
    let named = kit::legend(ui, legend.iter().map(|(_, part)| (*part, false)));
    let clicked = clicked.or(named.map(|position| legend[position].0));
    if let Some(agent) = clicked.and_then(|index| known.get(index)) {
        *action = Some(Action::Show(agent.id.clone()));
    }
}

/// Room for the name of the processor or card and its load.
const NAME_WIDTH: f32 = 126.0;

/// Name and measured load on the left, who uses it on the right. Returns the clicked part.
fn load_row(
    app: &App,
    ui: &mut egui::Ui,
    board: &Board,
    card: &Card,
    source: &str,
    parts: &[Share],
) -> Option<usize> {
    let palette = colors(ui.ctx());
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
    let (glyph, name, title) = match card.which {
        Which::Processor => (icon::CPU, "CPU".to_string(), t("Processor").to_string()),
        Which::Only => (icon::GPU, "GPU".to_string(), t("Graphics card").to_string()),
        Which::At(index) => (
            icon::GPU,
            format!("GPU {index}"),
            crate::resources::gpu_title(app, GpuIndex::At(index), true),
        ),
        Which::All => (
            icon::GPU,
            "GPU".to_string(),
            t("Graphics cards").to_string(),
        ),
    };
    let area = rect.with_max_x(rect.left() + NAME_WIDTH);
    let response = ui.interact(area, ui.auto_id_with(("load", &name)), Sense::hover());
    let painter = ui.painter_at(area);
    let y = rect.center().y;
    painter.text(
        pos2(rect.left() + 8.0, y),
        Align2::CENTER_CENTER,
        glyph,
        icons(14.0),
        palette.ink_soft,
    );
    let label = painter.text(
        pos2(rect.left() + 24.0, y),
        Align2::LEFT_CENTER,
        &name,
        regular(13.0),
        palette.ink_soft,
    );
    let notes = notes(app, board, card);
    if !notes.is_empty() {
        painter.text(
            pos2(label.right() + 5.0, y),
            Align2::LEFT_CENTER,
            icon::INFO,
            icons(10.0),
            palette.ink_faint,
        );
    }
    let full = if card.which == Which::Processor {
        90.0
    } else {
        95.0
    };
    painter.text(
        pos2(area.right() - 14.0, y),
        Align2::RIGHT_CENTER,
        card.measured.map_or_else(|| "–".to_string(), percent),
        semibold(14.5),
        if card.measured.is_some_and(|load| load >= full) {
            palette.warning
        } else {
            palette.ink
        },
    );
    let spoken = [
        title.clone(),
        card.measured.map(percent).unwrap_or_default(),
        notes.join(" "),
    ];
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::Role::Image, true, spoken.join(" ").trim())
    });
    response.on_hover_ui(|ui| {
        ui.set_max_width(420.0);
        let load = card.measured.map(percent).unwrap_or_default();
        ui.label(RichText::new(format!("{title}  {load}")).font(semibold(13.0)));
        let used = format!("{} {}", t("Agents"), percent(card.shares.agents));
        let mut lines: Vec<Detail> = vec![(Some(icon::BOLT), used)];
        lines.extend(kinds(board.by_kind(card.reading), "the agents themselves"));
        let memory: u64 = board
            .agents
            .iter()
            .map(|agent| agent.usage.gpu_memory_bytes)
            .sum();
        // It is known only for all cards together.
        if card.which != Which::Processor && memory >= NOTABLE_MEMORY {
            lines.push((
                Some(icon::MEMORY),
                tf(
                    "Agents hold {} of graphics memory.",
                    &[&bytes(memory as f64)],
                ),
            ));
        }
        lines.extend(notes.into_iter().map(|note| (None, note)));
        kit::details(ui, &lines);
    });
    let bar = rect.with_min_x(area.right());
    kit::share_track(ui, bar, &title, source.to_string(), parts)
}

/// What the numbers of a bar do not say themselves.
fn notes(app: &App, board: &Board, card: &Card) -> Vec<String> {
    let mut notes = Vec::new();
    let shares = &card.shares;
    if card.which == Which::All {
        notes.push(t("This recording does not tell which graphics card a program used. The loads cover all cards.").to_string());
    } else if let Some(measured) = card.measured.filter(|_| card.overlap() >= 5.0) {
        notes.push(tf(
            if card.which == Which::Processor {
                "Programs and the whole processor are measured at slightly different times. Together, the programs come to more than its {}."
            } else {
                "Programs can use different parts of the graphics card at the same time. Their loads then add up to more than the {} of the whole card."
            },
            &[&percent(measured)],
        ));
    } else if shares.unattributed >= 5.0 {
        notes.push(unattributed(app, board, card).to_string());
    }
    notes
}

/// Why part of a load has no known program.
fn unattributed(app: &App, board: &Board, card: &Card) -> &'static str {
    if card.which != Which::Processor {
        // Linux reports the load of the card but not which program causes it.
        let silent = app.data.source_catalog().platform() != Platform::Windows
            && board
                .cards
                .iter()
                .all(|card| card.shares.total <= card.shares.unattributed);
        return t(if silent {
            "This computer does not report which programs use its graphics card."
        } else {
            "Not attributed: load the graphics card reports without naming a program for it."
        });
    }
    // Only here can the user change what is captured.
    let limited = cfg!(windows)
        && app.shows_local()
        && app.cursor_ms.is_none()
        && !app.is_reviewing()
        && app.data.mode == Some(mon_collect::Mode::Basic);
    t(if limited {
        "Not attributed: mostly programs that started and ended between two measurements. With administrator rights, Lumon captures such short programs too: Settings → Capture permissions."
    } else {
        "Not attributed: mostly programs that started and ended between two measurements."
    })
}

fn kind_glyph(kind: Option<Kind>) -> &'static str {
    kind.map_or(icon::BOLT, Kind::glyph)
}

/// The kinds of work behind a load. Load outside of a job is called `without`.
fn kinds(loads: Vec<(Option<Kind>, f32)>, without: &'static str) -> impl Iterator<Item = Detail> {
    loads
        .into_iter()
        .filter(|(_, load)| *load >= NOTABLE)
        .map(|(kind, load)| {
            let name = t(kind.map_or(without, Kind::label));
            (Some(kind_glyph(kind)), format!("{name} {}", percent(load)))
        })
}

/// Parts of a bar: the busiest agents in their colors, everyone else, what has no known program and
/// what is idle.
fn parts(app: &App, context: &egui::Context, known: &[&Agent], card: &Card) -> Vec<Share> {
    let palette = colors(context);
    let shares = &card.shares;
    let mut named = 0.0;
    let mut parts: Vec<Share> = known
        .iter()
        .map(|agent| {
            let load = Some(card.reading.of(&agent.usage, &agent.gpu))
                .filter(|load| *load >= NOTABLE)
                .unwrap_or_default();
            named += load;
            let by_kind = agent.by_kind(card.reading);
            let color = agent_color(app, agent, context).unwrap_or(palette.accent);
            let mut detail = Vec::new();
            if agent.title != agent.label {
                detail.push((None, agent.title.clone()));
            }
            detail.extend(kinds(by_kind.clone(), "the agent itself"));
            Share {
                link: true,
                ..Share::new(shorten(&agent.label, 34), load, color)
                    .glyph(kind_glyph(by_kind.first().and_then(|(kind, _)| *kind)))
                    .detail(detail)
            }
        })
        .collect();
    let rest = Some(shares.agents - named)
        .filter(|rest| *rest >= NOTABLE)
        .unwrap_or_default();
    let top = |glyph, loads: &[(String, f32)]| -> Vec<Detail> {
        loads
            .iter()
            .filter(|(_, load)| *load >= NOTABLE)
            .map(|(name, load)| (Some(glyph), format!("{name} {}", percent(*load))))
            .collect()
    };
    // What programs leave open is idle only if the load of the whole is known. Several cards
    // together have no whole to compare with.
    let (open, idle) = match card.measured {
        Some(measured) => (
            Share::new(t("Not attributed"), shares.unattributed, palette.ink_faint).detail(vec![(
                None,
                unattributed(app, &app.agents.board, card).to_string(),
            )]),
            100.0 - measured,
        ),
        None if card.which == Which::All => (Share::new("", 0.0, palette.line), 0.0),
        None => (
            Share::new(t("Not known"), 100.0 - shares.total, palette.ink_faint),
            0.0,
        ),
    };
    parts.extend([
        Share::new(
            t("Further agents"),
            rest,
            palette.ink.lerp_to_gamma(palette.accent, 0.35),
        )
        .glyph(icon::BOLT),
        Share::new(t("Other programs"), shares.programs, palette.ink_soft)
            .glyph(icon::APPS)
            .detail(top(icon::APPS, &shares.top_programs)),
        Share::new(t("System"), shares.system, palette.ink_faint)
            .glyph(icon::SETTINGS)
            .detail(top(icon::SETTINGS, &shares.top_system)),
        Share {
            open: true,
            ..open.glyph(icon::UNKNOWN)
        },
        Share::new(t("Idle"), idle, palette.line),
    ]);
    parts
}

fn shorten(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    let short: String = text.chars().take(limit - 1).collect();
    format!("{}…", short.trim_end())
}

fn lists(app: &App, ui: &mut egui::Ui, board: &Board, action: &mut Option<Action>) {
    let mut agents: Vec<&Agent> = board.agents.iter().collect();
    // New agents follow the known ones until the next ranking.
    agents.sort_by_key(|agent| {
        app.agents
            .order
            .get(&agent.id)
            .copied()
            .unwrap_or(usize::MAX)
    });
    let left = |agent: &&Agent| agent.state == State::Left;
    let (left, present): (Vec<&Agent>, Vec<&Agent>) = agents.into_iter().partition(left);
    let (active, idle): (Vec<&Agent>, Vec<&Agent>) =
        present.into_iter().partition(|agent| agent.is_active());

    // They need a reaction, so they stand first even without any load.
    let (waiting, active): (Vec<&Agent>, Vec<&Agent>) = active
        .into_iter()
        .partition(|agent| agent.state == State::Waiting);

    if !waiting.is_empty() {
        kit::section_title(ui, "Waiting for your answer");
        ui.add_space(4.0);
        for agent in &waiting {
            card(app, ui, agent, action);
        }
        ui.add_space(8.0);
    }
    if active.is_empty() && idle.is_empty() && waiting.is_empty() {
        empty(ui);
    } else if active.is_empty() {
        kit::section_title(ui, "Working agents");
        ui.add_space(4.0);
        soft(ui, t("No agent is working right now."), 13.0);
    } else {
        kit::section_title(ui, "Working agents");
        ui.add_space(4.0);
        for agent in active {
            card(app, ui, agent, action);
        }
    }
    if !left.is_empty() {
        ui.add_space(8.0);
        kit::section_title(ui, "Still running without an agent");
        ui.add_space(4.0);
        for agent in left {
            card(app, ui, agent, action);
        }
    }
    if !idle.is_empty() {
        ui.add_space(8.0);
        ui.label(
            RichText::new(tf("Idle agents ({})", &[&idle.len().to_string()])).font(semibold(13.5)),
        );
        ui.add_space(4.0);
        for agent in idle {
            if app.expanded.contains(&row_id(&agent.id)) {
                card(app, ui, agent, action);
            } else {
                idle_row(app, ui, agent, action);
            }
        }
    }
    ui.add_space(10.0);
}

fn empty(ui: &mut egui::Ui) {
    kit::card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(icon::BOLT)
                    .font(icons(28.0))
                    .color(colors(ui.ctx()).ink_faint),
            );
            ui.add_space(8.0);
            ui.vertical(|ui| {
                ui.label(RichText::new(t("No agent is running")).font(semibold(16.0)));
                soft(
                    ui,
                    t("As soon as Claude Code, Codex or another agent starts on this computer, it appears here with its tasks and their programs."),
                    12.5,
                );
            });
        });
    });
}

fn state_text(agent: &Agent, now_ms: u64) -> String {
    let since = agent
        .since_ms
        .map(|since| duration(now_ms.saturating_sub(since) / 1000));
    let (plain, timed) = match agent.state {
        State::Working => ("Working", "Working for {}"),
        State::Waiting => ("Waiting for your answer", "Waiting for your answer for {}"),
        State::Idle if !agent.jobs.is_empty() => (
            "Turn finished, tasks run on",
            "Turn finished {} ago, tasks run on",
        ),
        State::Idle => ("No current task", "Idle for {}"),
        State::Left => return t("The agent has ended").to_string(),
        State::Unknown if agent.is_active() => return t("Running").to_string(),
        State::Unknown => return t("No current task").to_string(),
    };
    since.map_or_else(|| t(plain).to_string(), |since| tf(timed, &[&since]))
}

/// The state as a symbol. The headings and tooltips say it in words.
fn state_glyph(agent: &Agent) -> &'static str {
    match agent.state {
        State::Waiting => icon::MESSAGE,
        State::Left => icon::WARNING,
        State::Idle if !agent.jobs.is_empty() => icon::CHECK,
        State::Working => icon::PLAY,
        State::Unknown if agent.is_active() => icon::PLAY,
        State::Idle | State::Unknown => icon::SLEEP,
    }
}

/// Symbol of the state and how long it has lasted. Returns the right edge.
fn state_mark(
    painter: &egui::Painter,
    left_center: egui::Pos2,
    agent: &Agent,
    now_ms: u64,
    color: Color32,
) -> f32 {
    let glyph = painter.text(
        left_center + vec2(6.0, 0.0),
        Align2::CENTER_CENTER,
        state_glyph(agent),
        icons(11.0),
        color,
    );
    let Some(since) = agent.since_ms.filter(|_| agent.state != State::Left) else {
        return glyph.right();
    };
    painter
        .text(
            left_center + vec2(17.0, 0.0),
            Align2::LEFT_CENTER,
            brief(now_ms.saturating_sub(since) / 1000),
            semibold(12.0),
            color,
        )
        .right()
}

fn state_color(agent: &Agent, context: &egui::Context) -> Color32 {
    let palette = colors(context);
    match agent.state {
        State::Working => palette.good,
        State::Waiting | State::Left => palette.warning,
        _ if agent.is_active() => palette.good,
        _ => palette.ink_faint,
    }
}

/// Color of the agent in the bar, also used for its curve and its tasks.
fn agent_color(app: &App, agent: &Agent, context: &egui::Context) -> Option<Color32> {
    let slot = app
        .agents
        .slots
        .iter()
        .position(|slot| slot.as_ref() == Some(&agent.id))?;
    Some(slot_colors(context)[slot])
}

fn card(app: &App, ui: &mut egui::Ui, agent: &Agent, action: &mut Option<Action>) {
    let expanded = app.expanded.contains(&row_id(&agent.id));
    let palette = colors(ui.ctx());
    let color = agent_color(app, agent, ui.ctx());
    let shown = egui::Frame::new()
        .fill(palette.raised)
        .corner_radius(8)
        .inner_margin(egui::Margin {
            left: 14,
            right: 12,
            top: 8,
            bottom: 8,
        })
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 2.0;
            head(app, ui, agent, expanded, action);
            if let Some(statement) = &agent.statement {
                if expanded {
                    detail(ui, "Latest statement", statement);
                } else {
                    one_line(ui, statement);
                }
            }
            if expanded && let Some(request) = &agent.request {
                detail(ui, "Latest request", request);
            }
            if expanded && !agent.jobs.is_empty() {
                caption(ui, "Tasks");
            }
            let limit = if expanded { usize::MAX } else { SHOWN_JOBS };
            for job in agent.jobs.iter().take(limit) {
                job_row(app, ui, job, color, expanded, action);
                if expanded {
                    for node in &job.nodes {
                        processes(app, ui, agent, node, action);
                    }
                    ended(ui, 18.0 + KIND_WIDTH, job.ended);
                }
            }
            let hidden = agent.jobs.len().saturating_sub(limit);
            if hidden > 0 {
                let load: f32 = agent.jobs[limit..]
                    .iter()
                    .map(|job| job.usage.cpu_percent)
                    .sum();
                let text = if hidden == 1 {
                    tf("1 more task · {}", &[&percent(load)])
                } else {
                    tf("{} more tasks · {}", &[&hidden.to_string(), &percent(load)])
                };
                if text_link(ui, 18.0, &text) {
                    *action = Some(Action::Toggle(agent.id.clone()));
                }
            }
            if expanded {
                more(app, ui, agent, action);
            }
        });
    let rect = shown.response.rect;
    let strip = Rect::from_min_max(rect.min, pos2(rect.left() + 4.0, rect.bottom()));
    ui.painter().rect_filled(
        strip,
        CornerRadius {
            nw: 8,
            sw: 8,
            ne: 0,
            se: 0,
        },
        color.unwrap_or(palette.line),
    );
    if app.agents.target.as_ref() == Some(&agent.id) {
        ui.scroll_to_rect(rect, Some(egui::Align::Min));
    }
    ui.add_space(6.0);
}

/// Title, origin and state on the left, load on the right. Expands on click.
fn head(app: &App, ui: &mut egui::Ui, agent: &Agent, expanded: bool, action: &mut Option<Action>) {
    let palette = colors(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 42.0), Sense::click());
    let painter = ui.painter_at(rect);
    if response.hovered() {
        painter.rect_filled(rect, 4.0, with_alpha(palette.ink, 8));
    }
    let (top, bottom) = (rect.top() + 12.0, rect.top() + 31.0);
    painter.text(
        pos2(rect.left() + 6.0, top),
        Align2::CENTER_CENTER,
        if expanded {
            icon::EXPANDED
        } else {
            icon::COLLAPSED
        },
        icons(9.0),
        palette.ink_faint,
    );
    painter.text(
        pos2(rect.right(), top),
        Align2::RIGHT_CENTER,
        percent(agent.usage.cpu_percent),
        semibold(17.0),
        palette.ink,
    );
    painter.text(
        pos2(rect.right() - LOAD_WIDTH + 2.0, top),
        Align2::CENTER_CENTER,
        icon::CPU,
        icons(12.0),
        palette.ink_faint,
    );
    painter.text(
        pos2(rect.right(), bottom),
        Align2::RIGHT_CENTER,
        bytes(memory_of(&agent.usage) as f64),
        regular(11.5),
        palette.ink_soft,
    );
    let mut right = rect.right() - LOAD_WIDTH - COLUMN_GAP;
    if app.agents.graphics {
        let gpu = graphics(
            app,
            &painter,
            pos2(right, top),
            (&agent.usage, &agent.gpu),
            semibold(14.5),
            palette.ink,
        );
        if gpu || agent.usage.gpu_memory_bytes >= NOTABLE_MEMORY {
            painter.text(
                pos2(right, bottom),
                Align2::RIGHT_CENTER,
                bytes(agent.usage.gpu_memory_bytes as f64),
                regular(11.5),
                palette.ink_soft,
            );
        }
        right -= graphics_width(app);
    }
    if rect.width() > NARROW {
        let area = Rect::from_min_max(
            pos2(right - 130.0, rect.top() + 6.0),
            pos2(right, rect.bottom() - 6.0),
        );
        draw_sparkline(
            &painter,
            area,
            &app.data.cpu_series(&agent.members),
            10.0,
            agent_color(app, agent, ui.ctx()).unwrap_or(palette.ink_faint),
        );
        right = area.left() - 16.0;
    }
    let left = rect.left() + 18.0;
    let title = line(
        &painter,
        pos2(left, top),
        right - left,
        &agent.title,
        semibold(14.5),
        palette.ink,
    );
    let mut x = state_mark(
        &painter,
        pos2(left, bottom),
        agent,
        moment(app),
        state_color(agent, ui.ctx()),
    );
    if let Some(place) = agent.place.as_ref().filter(|place| **place != agent.title) {
        x = folder_mark(&painter, pos2(x + 14.0, bottom), right, place);
    }
    line(
        &painter,
        pos2(x + 14.0, bottom),
        right - x - 14.0,
        &agent.name,
        regular(12.0),
        palette.ink_faint,
    );
    kit::describe(
        ui,
        &response,
        &format!("{} · {}", agent.title, percent(agent.usage.cpu_percent)),
    );
    if response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_ui(|ui| {
            if title.width() + 2.0 >= right - left {
                ui.label(&agent.title);
            }
            ui.label(state_text(agent, moment(app)));
            graphics_hover(&app.agents.board, ui, (&agent.usage, &agent.gpu));
            if agent.usage.gpu_memory_bytes > 0 {
                faint(
                    ui,
                    &tf(
                        "Graphics memory {}",
                        &[&bytes(agent.usage.gpu_memory_bytes as f64)],
                    ),
                );
            }
            ui.label(t(if expanded {
                "Show less"
            } else {
                "Show request, tasks and programs"
            }));
        })
        .clicked()
    {
        *action = Some(Action::Toggle(agent.id.clone()));
    }
}

/// Project and worktree behind the symbol of a folder. Returns the right edge.
fn folder_mark(painter: &egui::Painter, left_center: egui::Pos2, right: f32, place: &str) -> f32 {
    let color = colors(painter.ctx()).ink_soft;
    let width = right - left_center.x - 18.0;
    if width < 30.0 {
        return left_center.x;
    }
    painter.text(
        left_center + vec2(6.0, 0.0),
        Align2::CENTER_CENTER,
        icon::FOLDER,
        icons(11.0),
        color,
    );
    let at = left_center + vec2(18.0, 0.0);
    line(painter, at, width, place, regular(12.0), color).right()
}

/// Usage of an agent, task or program and its load on each graphics card.
type Used<'a> = (&'a ProcUsage, &'a GpuLoads);

fn card_load((which, load): (Which, f32)) -> String {
    match which {
        Which::At(index) => format!("GPU {index} · {}", percent(load)),
        Which::Processor => format!("CPU {}", percent(load)),
        Which::Only | Which::All => format!("GPU {}", percent(load)),
    }
}

/// Load on the graphics card this usage keeps busiest, the same as in the bar of that card.
fn busiest(board: &Board, (usage, gpu): Used) -> Option<(Which, f32)> {
    let busiest = *board.cards_of(usage, gpu).first()?;
    (busiest.1 >= NOTABLE).then_some(busiest)
}

/// Names the loads with their cards.
fn graphics_hover(board: &Board, ui: &mut egui::Ui, (usage, gpu): Used) {
    let loads = board.cards_of(usage, gpu);
    if !loads.is_empty() {
        let loads: Vec<String> = loads.into_iter().map(card_load).collect();
        faint(ui, &loads.join(", "));
    }
}

/// Load on the graphics card, right-aligned in its own column. The symbol gives way to the number
/// of the card if there is a choice. Returns whether there is any load.
fn graphics(
    app: &App,
    painter: &egui::Painter,
    at: egui::Pos2,
    used: Used,
    font: egui::FontId,
    color: Color32,
) -> bool {
    let Some((which, load)) = busiest(&app.agents.board, used) else {
        return false;
    };
    let faint = colors(painter.ctx()).ink_faint;
    painter.text(at, Align2::RIGHT_CENTER, percent(load), font, color);
    match which {
        Which::At(index) if app.agents.several => painter.text(
            at - vec2(graphics_width(app) - 18.0, 0.0),
            Align2::LEFT_CENTER,
            format!("GPU {index}"),
            regular(11.0),
            faint,
        ),
        _ => painter.text(
            at - vec2(graphics_width(app) - 24.0, 0.0),
            Align2::CENTER_CENTER,
            icon::GPU,
            icons(12.0),
            faint,
        ),
    };
    true
}

/// Width of the column. The number of the card takes more room.
fn graphics_width(app: &App) -> f32 {
    if app.agents.several { 108.0 } else { 84.0 }
}

fn one_line(ui: &mut egui::Ui, text: &str) {
    ui.horizontal(|ui| {
        ui.add_space(18.0);
        ui.add(
            egui::Label::new(
                RichText::new(text)
                    .font(regular(12.5))
                    .color(colors(ui.ctx()).ink_soft),
            )
            .truncate(),
        );
    });
    ui.add_space(2.0);
}

fn caption(ui: &mut egui::Ui, text: &str) {
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.add_space(18.0);
        faint(ui, t(text));
    });
}

fn detail(ui: &mut egui::Ui, title: &str, text: &str) {
    caption(ui, title);
    ui.horizontal(|ui| {
        ui.add_space(18.0);
        soft(ui, text, 12.5);
    });
}

/// Width reserved for the kind of work, so that all titles line up.
const KIND_WIDTH: f32 = 108.0;
const LOAD_WIDTH: f32 = 70.0;
const COLUMN_GAP: f32 = 20.0;

fn job_row(
    app: &App,
    ui: &mut egui::Ui,
    job: &Job,
    color: Option<Color32>,
    expanded: bool,
    action: &mut Option<Action>,
) {
    let palette = colors(ui.ctx());
    let node = job.nodes.first();
    let second = [job.command.as_deref(), Some(job.chain.as_str())]
        .into_iter()
        .flatten()
        .filter(|text| !text.is_empty() && *text != job.title)
        .collect::<Vec<_>>()
        .join("  ·  ");
    // The command is a detail. Until then the tooltip shows it.
    let two_lines = expanded && !second.is_empty();
    let height = if two_lines { 40.0 } else { 26.0 };
    let sense = if node.is_some() {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), height), sense);
    let painter = ui.painter_at(rect);
    let selected = node.is_some_and(|node| {
        app.selection
            .as_ref()
            .is_some_and(|selection| selection.key == node.key && selection.label == node.label)
    });
    if selected {
        painter.rect_filled(rect, 4.0, with_alpha(palette.accent, 40));
    } else if response.hovered() && node.is_some() {
        painter.rect_filled(rect, 4.0, with_alpha(palette.ink, 12));
    }
    let top = rect.top() + 13.0;
    let left = rect.left() + 18.0;
    let pill = Rect::from_min_size(pos2(left, top - 9.0), vec2(KIND_WIDTH - 10.0, 18.0));
    painter.rect_filled(pill, 4.0, palette.raised_more);
    painter.text(
        pos2(pill.left() + 13.0, top),
        Align2::CENTER_CENTER,
        job.kind.glyph(),
        icons(11.0),
        palette.ink_soft,
    );
    painter.with_clip_rect(pill).text(
        pos2(pill.left() + 25.0, top),
        Align2::LEFT_CENTER,
        t(job.kind.label()),
        regular(11.0),
        palette.ink_soft,
    );

    let mut right = rect.right();
    if node.is_some() {
        let load = job.usage.cpu_percent;
        painter.text(
            pos2(right, top),
            Align2::RIGHT_CENTER,
            percent(load),
            semibold(13.0),
            palette.ink,
        );
        draw_bar(
            &painter,
            Rect::from_min_size(
                pos2(right - LOAD_WIDTH + 14.0, rect.top() + 23.0),
                vec2(LOAD_WIDTH - 14.0, 3.0),
            ),
            load / 100.0,
            color.unwrap_or(palette.ink_faint),
        );
    }
    right -= LOAD_WIDTH + COLUMN_GAP;
    if app.agents.graphics {
        graphics(
            app,
            &painter,
            pos2(right, top),
            (&job.usage, &job.gpu),
            semibold(12.5),
            palette.ink,
        );
        right -= graphics_width(app);
    }
    if let Some(started) = job.started_ms {
        let since = painter.text(
            pos2(right, top),
            Align2::RIGHT_CENTER,
            brief(moment(app).saturating_sub(started) / 1000),
            regular(12.0),
            palette.ink_soft,
        );
        right = since.left() - 14.0;
    }
    let left = left + KIND_WIDTH;
    line(
        &painter,
        pos2(left, top),
        right - left,
        &job.title,
        regular(13.0),
        palette.ink,
    );
    if two_lines {
        line(
            &painter,
            pos2(left, rect.top() + 30.0),
            rect.right() - LOAD_WIDTH - COLUMN_GAP - left,
            &second,
            regular(11.5),
            palette.ink_faint,
        );
    }
    let Some(node) = node else {
        return;
    };
    kit::describe(
        ui,
        &response,
        &format!("{} · {}", job.title, percent(job.usage.cpu_percent)),
    );
    if response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_ui(|ui| {
            ui.set_max_width(520.0);
            ui.label(&job.title);
            if !second.is_empty() {
                faint(ui, &second);
            }
            if let Some(started) = job.started_ms {
                let since = duration(moment(app).saturating_sub(started) / 1000);
                faint(ui, &tf("Running for {}", &[&since]));
            }
            graphics_hover(&app.agents.board, ui, (&job.usage, &job.gpu));
            if job.background {
                faint(ui, t("Runs in the background while the agent continues."));
            }
        })
        .clicked()
    {
        *action = Some(Action::Select(Box::new(node.clone())));
    }
}

/// Programs of a job as a tree, busiest first. Long lists open on request.
fn processes(
    app: &App,
    ui: &mut egui::Ui,
    agent: &Agent,
    node: &Node,
    action: &mut Option<Action>,
) {
    let list = format!(
        "{}/programs/{}-{}",
        agent.id, node.key.pid, node.key.start_time
    );
    let mut rows = Vec::new();
    let mut pending = vec![(node, 0)];
    while let Some((node, depth)) = pending.pop() {
        rows.push((node, depth));
        pending.extend(node.children.iter().rev().map(|child| (child, depth + 1)));
    }
    // Hiding a single row would save no space.
    let long = rows.len() > SHOWN_PROCESSES + 1;
    let all = long && app.expanded.contains(&row_id(&list));
    let hidden = if long && !all {
        rows.split_off(SHOWN_PROCESSES)
    } else {
        Vec::new()
    };
    for (node, depth) in rows {
        process_row(app, ui, node, depth, action);
    }
    if long {
        let text = if all {
            t("Show fewer programs").to_string()
        } else {
            let load: f32 = hidden.iter().map(|(node, _)| own_load(node)).sum();
            tf(
                "{} more programs · {}",
                &[&hidden.len().to_string(), &percent(load)],
            )
        };
        if text_link(ui, 18.0 + KIND_WIDTH, &text) {
            *action = Some(Action::Toggle(list));
        }
    }
    ui.add_space(4.0);
}

/// Line of text that shows more or less of a list.
fn text_link(ui: &mut egui::Ui, indent: f32, text: &str) -> bool {
    ui.horizontal(|ui| {
        ui.add_space(indent);
        let color = colors(ui.ctx()).ink_soft;
        let label = RichText::new(text).font(regular(12.0)).color(color);
        let link = ui.add(egui::Label::new(label).sense(Sense::click()));
        kit::describe(ui, &link, text);
        link.on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
    })
    .inner
}

/// Load of the program itself, without the ones it started.
fn own_load(node: &Node) -> f32 {
    let below: f32 = node
        .children
        .iter()
        .map(|child| child.usage.cpu_percent)
        .sum();
    (node.usage.cpu_percent - below).max(0.0)
}

fn process_row(
    app: &App,
    ui: &mut egui::Ui,
    node: &Node,
    depth: usize,
    action: &mut Option<Action>,
) {
    let palette = colors(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 21.0), Sense::click());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let painter = ui.painter_at(rect);
    let selected = app
        .selection
        .as_ref()
        .is_some_and(|selection| selection.key == node.key && selection.label == node.label);
    if selected {
        painter.rect_filled(rect, 3.0, with_alpha(palette.accent, 40));
    } else if response.hovered() {
        painter.rect_filled(rect, 3.0, with_alpha(palette.ink, 12));
    }
    let y = rect.center().y;
    painter.text(
        pos2(rect.right(), y),
        Align2::RIGHT_CENTER,
        percent(node.usage.cpu_percent),
        regular(12.0),
        palette.ink_soft,
    );
    let mut right = rect.right() - LOAD_WIDTH - COLUMN_GAP;
    if app.agents.graphics {
        graphics(
            app,
            &painter,
            pos2(right, y),
            (&node.usage, &app.agents.board.gpu_of(node)),
            regular(12.0),
            palette.ink_soft,
        );
        right -= graphics_width(app);
    }
    let memory = painter.text(
        pos2(right, y),
        Align2::RIGHT_CENTER,
        bytes(memory_of(&node.usage) as f64),
        regular(11.5),
        palette.ink_faint,
    );
    let left = rect.left() + 18.0 + KIND_WIDTH + 14.0 * depth.min(6) as f32;
    let name = line(
        &painter,
        pos2(left, y),
        memory.left() - 12.0 - left,
        &node.label,
        regular(12.5),
        palette.ink,
    );
    let command = app
        .data
        .source_catalog()
        .get(&node.key)
        .and_then(|meta| meta.command.as_deref())
        .unwrap_or_default();
    line(
        &painter,
        pos2(name.right() + 8.0, y),
        memory.left() - 20.0 - name.right(),
        &format!("{}  {}", node.key.pid, arguments(command)),
        regular(11.5),
        palette.ink_faint,
    );
    kit::describe(ui, &response, &format!("{} {}", node.label, node.key.pid));
    if response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
    {
        *action = Some(Action::Select(Box::new(node.clone())));
    }
}

/// Command line without the program, whose name stands before it.
fn arguments(command: &str) -> &str {
    let rest = match command.strip_prefix('"') {
        Some(quoted) => quoted.split_once('"').map(|(_, rest)| rest),
        None => command.split_once(' ').map(|(_, rest)| rest),
    };
    rest.unwrap_or_default().trim_start()
}

/// Load of programs that ended during the last measurement and therefore have no row.
fn ended(ui: &mut egui::Ui, indent: f32, load: f32) {
    if load >= NOTABLE {
        ui.horizontal(|ui| {
            ui.add_space(indent);
            faint(
                ui,
                &tf("Programs that have just ended · {}", &[&percent(load)]),
            );
        });
        ui.add_space(4.0);
    }
}

/// Remaining facts of an expanded agent.
fn more(app: &App, ui: &mut egui::Ui, agent: &Agent, action: &mut Option<Action>) {
    if let Some(directory) = &agent.directory {
        detail(ui, "Working directory", directory);
    }
    if !agent.helpers.is_empty() {
        caption(ui, "Helper programs of the agent");
        for node in &agent.helpers {
            process_row(app, ui, node, 0, action);
        }
    }
    let in_jobs: f32 = agent.jobs.iter().map(|job| job.ended).sum();
    ended(ui, 18.0, agent.ended - in_jobs);
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.add_space(18.0);
        if kit::icon_button(
            ui,
            icon::INFO,
            "Show details",
            "Opens the details of the agent and all its programs",
        )
        .clicked()
        {
            *action = Some(Action::Select(Box::new(agent.node.clone())));
        }
    });
}

fn idle_row(app: &App, ui: &mut egui::Ui, agent: &Agent, action: &mut Option<Action>) {
    let palette = colors(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::click());
    let painter = ui.painter_at(rect);
    painter.rect_filled(
        rect,
        4.0,
        if response.hovered() {
            palette.raised_more
        } else {
            palette.raised
        },
    );
    let y = rect.center().y;
    let mut memory = bytes(memory_of(&agent.usage) as f64);
    if agent.usage.cpu_percent >= NOTABLE {
        memory = format!("{}  ·  {memory}", percent(agent.usage.cpu_percent));
    }
    if let Some(gpu) = busiest(&app.agents.board, (&agent.usage, &agent.gpu)) {
        memory = format!("{}  ·  {memory}", card_load(gpu));
    }
    painter.text(
        pos2(rect.left() + 20.0, y),
        Align2::CENTER_CENTER,
        icon::COLLAPSED,
        icons(9.0),
        palette.ink_faint,
    );
    let usage = painter.text(
        pos2(rect.right() - 12.0, y),
        Align2::RIGHT_CENTER,
        memory,
        regular(11.5),
        palette.ink_soft,
    );
    let state = usage.left().min(rect.right() - 76.0) - 90.0;
    state_mark(
        &painter,
        pos2(state, y),
        agent,
        moment(app),
        palette.ink_faint,
    );
    let left = rect.left() + 32.0;
    let right = state - 14.0;
    let title = line(
        &painter,
        pos2(left, y),
        right - left,
        &agent.title,
        regular(13.0),
        palette.ink,
    );
    if let Some(place) = agent.place.as_ref().filter(|place| **place != agent.title) {
        folder_mark(&painter, pos2(title.right() + 14.0, y), right, place);
    }
    kit::describe(ui, &response, &agent.title);
    if response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_ui(|ui| {
            ui.label(state_text(agent, moment(app)));
            faint(ui, &agent.name);
        })
        .clicked()
    {
        *action = Some(Action::Toggle(agent.id.clone()));
    }
    if app.agents.target.as_ref() == Some(&agent.id) {
        ui.scroll_to_rect(rect, Some(egui::Align::Center));
    }
    ui.add_space(1.0);
}
