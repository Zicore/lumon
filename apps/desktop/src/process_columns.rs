//! Shared column selection for all process tables.

use std::collections::BTreeSet;

use eframe::egui::{self, Rect, RichText};

use crate::i18n::t;
use crate::theme::{colors, icon, icons};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Column {
    Pid,
    Executable,
    Description,
    Publisher,
    Kind,
    Cpu,
    History,
    Memory,
    Read,
    Write,
    Gpu,
}

impl Column {
    pub const ALL: [Self; 11] = [
        Self::Pid,
        Self::Executable,
        Self::Description,
        Self::Publisher,
        Self::Kind,
        Self::Cpu,
        Self::History,
        Self::Memory,
        Self::Read,
        Self::Write,
        Self::Gpu,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::Pid => "PID",
            Self::Executable => "Process name",
            Self::Description => "Description",
            Self::Publisher => "Publisher (file)",
            Self::Kind => "Type",
            Self::Cpu => "CPU",
            Self::History => "CPU history",
            Self::Memory => "Memory",
            Self::Read => "Read",
            Self::Write => "Write",
            Self::Gpu => "GPU",
        }
    }

    pub fn width(self) -> f32 {
        match self {
            Self::Pid => 76.0,
            Self::Executable => 160.0,
            Self::Description | Self::Publisher => 190.0,
            Self::Kind => 110.0,
            Self::Cpu => 80.0,
            Self::History => 140.0,
            Self::Gpu => 60.0,
            _ => 90.0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selection {
    hidden: BTreeSet<String>,
}

impl Default for Selection {
    fn default() -> Self {
        Self {
            hidden: [
                "PID",
                "Process name",
                "Type",
                "Description",
                "Publisher (file)",
            ]
            .map(String::from)
            .into(),
        }
    }
}

impl Selection {
    pub fn visible(&self, title: &str) -> bool {
        !self.hidden.contains(title)
    }

    pub fn set(&mut self, title: &str, visible: bool) {
        if visible {
            self.hidden.remove(title);
        } else {
            self.hidden.insert(title.into());
        }
    }

    fn encode(&self) -> String {
        format!(
            "columns-v2\n{}",
            self.hidden.iter().cloned().collect::<Vec<_>>().join("\n")
        )
    }

    fn decode(text: &str) -> Option<Self> {
        let mut lines = text.lines();
        let version = lines.next()?;
        if !matches!(version, "columns-v1" | "columns-v2") {
            return None;
        }
        let mut hidden: BTreeSet<String> = lines
            .filter(|line| !line.is_empty())
            .map(String::from)
            .collect();
        if version == "columns-v1" {
            hidden.extend(["Description".into(), "Publisher (file)".into()]);
        }
        Some(Self { hidden })
    }
}

fn id() -> egui::Id {
    egui::Id::unique("process-column-selection")
}

pub fn selection(ctx: &egui::Context, persist: bool) -> Selection {
    ctx.data_mut(|data| data.get_temp::<Selection>(id()))
        .unwrap_or_else(|| {
            let selection = if persist && !cfg!(test) {
                std::fs::read_to_string(mon_collect::data_dir().join("columns.txt"))
                    .ok()
                    .and_then(|text| Selection::decode(&text))
                    .unwrap_or_default()
            } else {
                Selection::default()
            };
            store(ctx, selection.clone());
            selection
        })
}

pub fn store(ctx: &egui::Context, selection: Selection) {
    ctx.data_mut(|data| data.insert_temp(id(), selection));
}

pub fn menu(ui: &mut egui::Ui, rect: Rect, persist: bool, extras: &[&str]) {
    let mut selected = selection(ui.ctx(), persist);
    let before = selected.clone();
    ui.put(rect, |ui: &mut egui::Ui| {
        egui::containers::menu::MenuButton::new(RichText::new(icon::SETTINGS).font(icons(12.0)))
            .config(
                egui::containers::menu::MenuConfig::new()
                    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside),
            )
            .ui(ui, |ui| {
                ui.label(t("Columns"));
                ui.label(t("Applies to all process tables."));
                ui.separator();
                ui.add_enabled(false, egui::Checkbox::new(&mut true, t("Name")));
                for column in Column::ALL {
                    let title = column.title();
                    let mut visible = selected.visible(title);
                    if ui.checkbox(&mut visible, t(title)).changed() {
                        selected.set(title, visible);
                    }
                }
                if !extras.is_empty() {
                    ui.separator();
                    for title in extras {
                        let mut visible = selected.visible(title);
                        if ui.checkbox(&mut visible, t(title)).changed() {
                            selected.set(title, visible);
                        }
                    }
                }
                ui.separator();
                if ui.button(t("Reset columns")).clicked() {
                    selected = Selection::default();
                }
                if let Some(error) = ui
                    .ctx()
                    .data_mut(|data| data.get_temp::<String>(id().with("error")))
                {
                    ui.colored_label(colors(ui.ctx()).warning, error);
                }
            })
            .0
            .on_hover_text(t("Choose columns"))
    });
    if selected != before {
        if persist && !cfg!(test) {
            let result = std::fs::write(
                mon_collect::data_dir().join("columns.txt"),
                selected.encode(),
            );
            ui.ctx().data_mut(|data| {
                if result.is_err() {
                    data.insert_temp(
                        id().with("error"),
                        t("Could not save column selection.").to_string(),
                    );
                } else {
                    data.remove::<String>(id().with("error"));
                }
            });
        }
        store(ui.ctx(), selected);
        ui.ctx().request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_toggles_columns_and_restores_defaults() {
        use egui::{Event, PointerButton, RawInput, Shape, pos2, vec2};
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let mut time = 0.0;
        let mut frame = |events| {
            time += 0.1;
            let mut out = ctx.run_ui(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(600.0, 900.0))),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ui| {
                    menu(
                        ui,
                        Rect::from_min_size(pos2(10.0, 10.0), vec2(24.0, 24.0)),
                        false,
                        &["Threads"],
                    )
                },
            );
            out.textures_delta.clear();
            out
        };
        fn find(shape: &Shape, label: &str) -> Option<egui::Pos2> {
            match shape {
                Shape::Text(text) if text.galley.text() == label => {
                    Some(text.pos + text.galley.size() / 2.0)
                }
                Shape::Vec(shapes) => shapes.iter().find_map(|shape| find(shape, label)),
                _ => None,
            }
        }
        let click = |pos, pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(vec![]);
        let gear = pos2(20.0, 20.0);
        frame(vec![Event::PointerMoved(gear)]);
        frame(vec![click(gear, true)]);
        frame(vec![click(gear, false)]);
        let out = frame(vec![]);
        let pid = out
            .shapes
            .iter()
            .find_map(|s| find(&s.shape, "PID"))
            .expect("open column menu");
        frame(vec![Event::PointerMoved(pid)]);
        frame(vec![click(pid, true)]);
        frame(vec![click(pid, false)]);
        assert!(selection(&ctx, false).visible("PID"));
        let out = frame(vec![]);
        let reset = out
            .shapes
            .iter()
            .find_map(|s| find(&s.shape, "Reset columns"))
            .expect("reset button");
        frame(vec![Event::PointerMoved(reset)]);
        frame(vec![click(reset, true)]);
        frame(vec![click(reset, false)]);
        assert_eq!(selection(&ctx, false), Selection::default());
    }

    #[test]
    fn old_preferences_keep_new_metadata_columns_hidden() {
        let old = Selection::decode("columns-v1\nRead\nWrite").unwrap();
        assert!(old.visible("PID"));
        assert!(!old.visible("Read"));
        assert!(!old.visible("Description"));
        assert!(!old.visible("Publisher (file)"));
        let mut selected = old;
        selected.set("Description", true);
        selected.set("Publisher (file)", true);
        assert_eq!(Selection::decode(&selected.encode()), Some(selected));
    }

    #[test]
    fn selection_round_trips_and_unknown_settings_do_not_hide_new_columns() {
        let mut selected = Selection::default();
        selected.set("PID", true);
        selected.set("Read", false);
        selected.set("Threads", false);
        assert_eq!(Selection::decode(&selected.encode()), Some(selected));
        assert_eq!(Selection::decode("broken"), None);
        assert!(
            Selection::decode("columns-v1\nFuture column")
                .unwrap()
                .visible("CPU")
        );
    }
}
