//! Press Ctrl+K, type and press Enter to reach any page, application or common action from the
//! keyboard.

use crate::source::Picked;
use eframe::egui::{self, Align2, Key, RichText, Sense, TextEdit, pos2, vec2};

use crate::app::{App, Page};
use crate::i18n::t;
use crate::theme::{colors, icon, icons, regular, with_alpha};

const MAX_ROWS: usize = 9;
const ROW_HEIGHT: f32 = 30.0;

#[derive(Default)]
pub struct PaletteState {
    query: String,
    selected: usize,
    /// Focus the input field on the first pass.
    focused: bool,
}

#[derive(Clone)]
enum Command {
    Open(Page),
    Inspect(Box<Picked>),
    TogglePause,
    BackToNow,
    SwitchLanguage,
    Analyze,
}

struct Entry {
    glyph: &'static str,
    title: String,
    note: &'static str,
    command: Command,
}

fn entries(app: &App) -> Vec<Entry> {
    let page = |glyph, title: &str, target| Entry {
        glyph,
        title: t(title).to_string(),
        note: "Page",
        command: Command::Open(target),
    };
    let mut list = vec![
        page(icon::HOME, "Overview", Page::Overview),
        page(icon::LIST, "Processes", Page::Processes),
        page(icon::SEARCH, "Analysis", Page::Analysis),
        page(icon::CPU, "CPU", Page::Cpu),
        page(icon::CPU, "Performance", Page::Cpu),
        page(icon::BOLT, "Sensors", Page::Sensors),
        page(icon::MEMORY, "Memory", Page::Memory),
        page(icon::DISK, "Disks", Page::Disks),
        page(icon::GPU, "GPU", Page::Gpu),
        page(icon::NETWORK, "Network", Page::Network),
        page(icon::STORAGE, "Storage", Page::Storage),
        page(icon::HISTORY, "History", Page::History),
        page(icon::AUTOSTART, "Autostarts", Page::Autostarts),
        page(icon::SETTINGS, "Settings", Page::Settings),
    ];
    let action = |glyph, title: &str, command| Entry {
        glyph,
        title: t(title).to_string(),
        note: "Action",
        command,
    };
    if crate::agents::available(app) {
        list.insert(1, page(icon::BOLT, "Agents", Page::Agents));
    }
    if crate::computers::available(app) {
        list.insert(0, page(icon::COMPUTER, "Computers", Page::Computers));
    }
    list.push(if app.is_frozen() {
        action(icon::PLAY, "Resume", Command::TogglePause)
    } else {
        action(icon::PAUSE, "Pause", Command::TogglePause)
    });
    // Start analysis only on explicit selection and leave an active measurement running.
    if crate::analysis::unavailable(app).is_none() && !app.load_analysis.is_running() {
        list.push(action(icon::SEARCH, "Analyze now", Command::Analyze));
    }
    if app.cursor_ms.is_some() || app.is_reviewing() {
        list.push(action(icon::BACK, "Back to now", Command::BackToNow));
    }
    list.push(action(
        icon::INFO,
        "Deutsch / English",
        Command::SwitchLanguage,
    ));
    list.extend(
        app.data
            .active_tree(app.cursor_ms)
            .iter()
            .map(|node| Entry {
                glyph: icon::PROCESS,
                title: node.label.clone(),
                note: "Program",
                command: Command::Inspect(Box::new(app.data.pick(node))),
            }),
    );
    list
}

/// Rank word prefixes before matches within words, preserving the original order within each group.
fn matching(list: Vec<Entry>, query: &str) -> Vec<Entry> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return list;
    }
    let mut hits: Vec<(usize, Entry)> = list
        .into_iter()
        .filter_map(|entry| {
            let title = entry.title.to_lowercase();
            let position = title.find(&query)?;
            let at_start = position == 0;
            Some((usize::from(!at_start), entry))
        })
        .collect();
    hits.sort_by_key(|(rank, _)| *rank);
    hits.into_iter().map(|(_, entry)| entry).collect()
}

fn run(app: &mut App, command: Command, context: &egui::Context) {
    match command {
        Command::Open(page) => app.open(page),
        Command::Inspect(node) => app.select(*node),
        Command::TogglePause => app.toggle_freeze(),
        Command::BackToNow => app.back_to_live(),
        Command::SwitchLanguage => {
            crate::i18n::set_german(!crate::i18n::is_german(), true);
        }
        Command::Analyze => crate::analysis::start(app, context),
    }
}

pub fn show(app: &mut App, context: &egui::Context) {
    let Some(mut state) = app.palette.take() else {
        return;
    };
    let hits = matching(entries(app), &state.query);
    let mut chosen = None;
    let modal = egui::Modal::new(egui::Id::unique("palette")).show(context, |ui| {
        ui.set_width(520.0);
        let (down, up, enter) = ui.input_mut(|input| {
            (
                input.consume_key(egui::Modifiers::NONE, Key::ArrowDown),
                input.consume_key(egui::Modifiers::NONE, Key::ArrowUp),
                input.consume_key(egui::Modifiers::NONE, Key::Enter),
            )
        });
        let shown = hits.len().min(MAX_ROWS);
        if down && shown > 0 {
            state.selected = (state.selected + 1) % shown;
        }
        if up && shown > 0 {
            state.selected = (state.selected + shown - 1) % shown;
        }
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(icon::SEARCH)
                    .font(icons(13.0))
                    .color(colors(ui.ctx()).ink_soft),
            );
            let field = ui.add(
                TextEdit::singleline(&mut state.query)
                    .hint_text(t("Page, program or action"))
                    .desired_width(f32::INFINITY),
            );
            if !state.focused {
                field.request_focus();
                state.focused = true;
            }
            if field.changed() {
                state.selected = 0;
            }
        });
        ui.add_space(4.0);
        if hits.is_empty() {
            ui.label(
                RichText::new(t("Nothing found"))
                    .font(regular(12.5))
                    .color(colors(ui.ctx()).ink_faint),
            );
        }
        state.selected = state.selected.min(shown.saturating_sub(1));
        for (index, entry) in hits.iter().take(shown).enumerate() {
            let (rect, response) =
                ui.allocate_exact_size(vec2(ui.available_width(), ROW_HEIGHT), Sense::click());
            crate::kit::describe(ui, &response, &entry.title);
            let painter = ui.painter_at(rect);
            if response.hovered() {
                state.selected = index;
            }
            if index == state.selected {
                painter.rect_filled(rect, 3.0, with_alpha(colors(ui.ctx()).accent, 46));
            }
            painter.text(
                pos2(rect.left() + 10.0, rect.center().y),
                Align2::LEFT_CENTER,
                entry.glyph,
                icons(13.0),
                colors(ui.ctx()).ink_soft,
            );
            painter.text(
                pos2(rect.left() + 34.0, rect.center().y),
                Align2::LEFT_CENTER,
                &entry.title,
                regular(13.5),
                colors(ui.ctx()).ink,
            );
            painter.text(
                pos2(rect.right() - 10.0, rect.center().y),
                Align2::RIGHT_CENTER,
                t(entry.note),
                regular(11.5),
                colors(ui.ctx()).ink_faint,
            );
            if response.clicked() {
                chosen = Some(entry.command.clone());
            }
        }
        if enter && let Some(entry) = hits.get(state.selected) {
            chosen = Some(entry.command.clone());
        }
    });
    if let Some(command) = chosen {
        run(app, command, context);
    } else if !modal.should_close() {
        app.palette = Some(state);
    }
}
