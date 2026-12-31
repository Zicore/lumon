//! Manage setup and permissions separately from measurements.

use eframe::egui::{self, RichText};
use mon_collect::Mode;

use crate::app::App;
use crate::i18n::{self, t, tf};
use crate::kit;
use crate::theme::{colors, icon, icons, regular, semibold};

/// Show extension status and resource usage. Enabling an extension requires a separate action.
fn extensions(app: &mut App, ui: &mut egui::Ui) {
    use mon_plugin::host::State;
    let soft = colors(ui.ctx()).ink_soft;
    if app.extensions.entries.is_empty() {
        ui.label(RichText::new(t("No extensions installed.")).color(soft));
        return;
    }
    let mut toggle = None;
    let mut requests = Vec::new();
    for (index, entry) in app.extensions.entries.iter().enumerate() {
        let manifest = match &entry.manifest {
            Ok(manifest) => manifest,
            Err(reason) => {
                let folder = entry
                    .dir
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                ui.label(
                    RichText::new(i18n::tf("{}: not readable ({})", &[&folder, reason]))
                        .color(colors(ui.ctx()).warning),
                );
                continue;
            }
        };
        ui.horizontal(|ui| {
            let mut on = entry.enabled();
            let label = format!("{} {}", manifest.name, manifest.version);
            if ui
                .add_enabled(
                    !app.demo && entry.plugin.is_some(),
                    egui::Checkbox::new(&mut on, label),
                )
                .changed()
            {
                toggle = Some((index, on));
            }
            if let Some(reason) = &entry.refused {
                ui.label(
                    RichText::new(t(reason))
                        .small()
                        .color(colors(ui.ctx()).warning),
                );
                return;
            }
            let plugin = entry.plugin.as_ref();
            let state = match plugin.map(|plugin| plugin.state()) {
                None | Some(State::Off) => t("Off").to_string(),
                Some(State::Starting) => t("Starting…").to_string(),
                Some(State::Running) => {
                    let usage = plugin.and_then(|plugin| plugin.pid()).and_then(|pid| {
                        app.local_data()
                            .live_usage
                            .iter()
                            .find(|(key, _)| key.pid == pid)
                            .map(|(_, usage)| *usage)
                    });
                    match usage {
                        Some(usage) => i18n::tf(
                            "Running · {} % CPU · {}",
                            &[
                                &i18n::decimal(usage.cpu_percent, 1),
                                &crate::theme::bytes(usage.private_bytes as f64),
                            ],
                        ),
                        None => t("Running").to_string(),
                    }
                }
                Some(State::Stopping { .. }) => t("Stopping…").to_string(),
                Some(State::Restarting { reason, .. }) => {
                    i18n::tf("Restarting shortly: {}", &[reason])
                }
                Some(State::Failed(reason)) => i18n::tf("Stopped: {}", &[reason]),
            };
            ui.label(RichText::new(state).small().color(soft));
        });
        let running = entry
            .plugin
            .as_ref()
            .is_some_and(|plugin| plugin.state() == &State::Running);
        if manifest
            .capabilities
            .contains(&mon_plugin::manifest::Capability::AgentSessions)
        {
            ui.indent(("agents", index), |ui| {
                kit::faint(
                    ui,
                    t("Adds the Agents page: what the agents on this computer are working on, with their tests and builds. Reads the local session files of Claude Code and Codex. The texts stay on this computer and are not recorded."),
                );
            });
        }
        if let (true, Some(state)) = (running, &entry.remote) {
            let confirm = app
                .extensions
                .confirm_revoke
                .filter(|(extension, _)| *extension == index)
                .map(|(_, device)| device);
            ui.indent(("remote", index), |ui| {
                remote_computers(ui, index, state, confirm, &mut requests);
            });
        }
    }
    if let Some((index, on)) = toggle {
        app.extensions
            .set_enabled(index, on, std::time::Instant::now());
        if on
            && app
                .extensions
                .agents()
                .is_some_and(|agents| std::ptr::eq(agents, &app.extensions.entries[index]))
        {
            app.set_status(
                t("The Agents page is now in the navigation").to_string(),
                true,
            );
        }
    }
    for (index, action) in requests {
        match action {
            Action::Ask(device) => app.extensions.confirm_revoke = Some((index, device)),
            Action::Keep => app.extensions.confirm_revoke = None,
            Action::Send(request) => {
                app.extensions.confirm_revoke = None;
                if let Err(error) = app.extensions.request(index, request) {
                    app.set_status(error, false);
                }
            }
        }
    }
    ui.label(
        RichText::new(t(
            "Extensions run as separate processes without administrator rights and end with this program. Computers they report appear in the computer switcher.",
        ))
        .small()
        .color(soft),
    );
}

enum Action {
    Send(mon_plugin::protocol::RemoteRequest),
    /// Confirm before revoking access.
    Ask(u32),
    Keep,
}

fn ago(unix_ms: u64) -> String {
    let minutes = mon_runtime::now_ms().saturating_sub(unix_ms) / 60_000;
    match minutes {
        0 => t("just now").to_string(),
        1..=119 => i18n::tf("{} min ago", &[&minutes.to_string()]),
        120..=2879 => i18n::tf("{} h ago", &[&(minutes / 60).to_string()]),
        _ => i18n::tf("{} days ago", &[&(minutes / 1440).to_string()]),
    }
}

/// Invite, confirm and revoke remote machines for an extension.
fn remote_computers(
    ui: &mut egui::Ui,
    index: usize,
    state: &mon_plugin::protocol::RemoteState,
    confirm: Option<u32>,
    requests: &mut Vec<(usize, Action)>,
) {
    use mon_plugin::protocol::RemoteRequest;
    let soft = colors(ui.ctx()).ink_soft;
    let warning = colors(ui.ctx()).warning;
    let mut push = |action| requests.push((index, action));
    match &state.listening {
        Some(address) => {
            ui.label(
                RichText::new(i18n::tf("Accepting computers on {}", &[address]))
                    .small()
                    .color(soft),
            );
        }
        None => {
            ui.label(
                RichText::new(t("Not accepting computers"))
                    .small()
                    .color(warning),
            );
        }
    }
    if let Some(error) = &state.error {
        ui.label(RichText::new(error).small().color(warning));
    }
    for device in state.devices.iter().filter(|device| device.pending) {
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(i18n::tf(
                    "{} ({}) asks to send its data · key {}",
                    &[&device.name, &device.os, &device.key],
                ))
                .color(warning),
            );
            if ui.button(t("Allow")).clicked() {
                push(Action::Send(RemoteRequest::Confirm {
                    device: device.id,
                    accept: true,
                }));
            }
            if ui.button(t("Reject")).clicked() {
                push(Action::Send(RemoteRequest::Confirm {
                    device: device.id,
                    accept: false,
                }));
            }
        });
        ui.label(
            RichText::new(t(
                "Allow only if the key matches the one the runner shows in its log.",
            ))
            .small()
            .color(soft),
        );
    }
    for device in state.devices.iter().filter(|device| !device.pending) {
        ui.horizontal_wrapped(|ui| {
            let link = if device.connected {
                t("connected").to_string()
            } else {
                i18n::tf("last connected {}", &[&ago(device.seen_ms)])
            };
            ui.label(format!("{} · {}", device.name, device.os));
            ui.label(
                RichText::new(i18n::tf("{} · key {}", &[&link, &device.key]))
                    .small()
                    .color(soft),
            );
            if confirm == Some(device.id) {
                ui.label(RichText::new(t("Revoke access for this computer?")).color(warning));
                if ui.button(t("Revoke")).clicked() {
                    push(Action::Send(RemoteRequest::Revoke { device: device.id }));
                }
                if ui.button(t("Keep")).clicked() {
                    push(Action::Keep);
                }
            } else if ui.button(t("Revoke access…")).clicked() {
                push(Action::Ask(device.id));
            }
        });
    }
    if state.listening.is_none() {
        return;
    }
    match &state.invitation {
        None => {
            if ui.button(t("Add computer…")).clicked() {
                push(Action::Send(RemoteRequest::Invite));
            }
        }
        Some(invitation) => {
            let minutes = state
                .invitation_until_ms
                .saturating_sub(mon_runtime::now_ms())
                .div_ceil(60_000);
            ui.label(i18n::tf(
                "Invitation, valid for {} min and only once. It is a secret: transfer it only over a trusted connection.",
                &[&minutes.to_string()],
            ));
            ui.add(
                egui::Label::new(RichText::new(invitation).monospace().small())
                    .wrap()
                    .selectable(true),
            );
            ui.horizontal(|ui| {
                if ui.button(t("Copy")).clicked() {
                    ui.ctx().copy_text(invitation.clone());
                }
                if ui.button(t("Cancel invitation")).clicked() {
                    push(Action::Send(RemoteRequest::CancelInvitations));
                }
            });
            ui.label(
                RichText::new(t(
                    "First start on this PC: scripts\\runner-service.ps1 -Action Pair -Target user@host. It waits until you press Copy here, takes the invitation from the clipboard and empties it.",
                ))
                .small()
                .color(soft),
            );
        }
    }
}

fn card(ui: &mut egui::Ui, glyph: &str, title: &str, body: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(colors(ui.ctx()).raised)
        .stroke(egui::Stroke::new(1.0, colors(ui.ctx()).line))
        .corner_radius(10)
        .inner_margin(18.0)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width().max(0.0));
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(glyph)
                        .font(icons(18.0))
                        .color(colors(ui.ctx()).ink_soft),
                );
                ui.label(RichText::new(t(title)).font(semibold(16.0)));
            });
            ui.add_space(9.0);
            body(ui);
        });
    ui.add_space(12.0);
}

pub fn show(app: &mut App, ui: &mut egui::Ui) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(icon::SETTINGS)
                .font(icons(21.0))
                .color(colors(ui.ctx()).ink_soft),
        );
        ui.label(RichText::new(t("Settings")).font(semibold(23.0)));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(
                RichText::new(tf("Version {}", &[env!("CARGO_PKG_VERSION")]))
                    .font(regular(12.5))
                    .color(colors(ui.ctx()).ink_soft),
            );
        });
    });
    ui.label(
        RichText::new(t("Capture, permissions and preferences")).color(colors(ui.ctx()).ink_soft),
    );
    if app.demo {
        ui.label(
            RichText::new(t("Sample data: system changes are disabled."))
                .color(colors(ui.ctx()).warning),
        );
    }
    ui.add_space(16.0);
    egui::ScrollArea::vertical()
        .id_salt("settings")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            card(ui, icon::SETTINGS, "Appearance", |ui| appearance(app, ui));
            card(ui, icon::LOCK, "Capture permissions", |ui| capture(app, ui));
            // Linux reads sensors directly and has no background recording.
            #[cfg(windows)]
            card(ui, icon::BOLT, "Sensor access", |ui| crate::sensors::settings(app, ui));
            #[cfg(windows)]
            card(ui, icon::HISTORY, "Background recording", |ui| {
                ui.label(RichText::new(t("Records even when this window is closed, so you can review earlier hangs.")).color(colors(ui.ctx()).ink_soft));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let mut enabled = app.autostart;
                    if ui.add_enabled(!app.demo, egui::Checkbox::new(&mut enabled, t("Record at sign-in"))).changed() {
                        app.set_autostart(enabled);
                    }
                    let busy = app.background_job.is_some();
                    let restart = ui
                        .add_enabled(!app.demo && app.autostart && !busy, egui::Button::new(t(if busy { "Restarting…" } else { "Restart" })))
                        .on_hover_text(t("Ends the running background recording and starts the version next to this program, for example after an update."));
                    if restart.clicked() {
                        app.restart_background();
                    }
                });
                ui.label(RichText::new(t("Applies to your Windows account. No administrator rights needed. Turning it off ends the running recording right away.")).small().color(colors(ui.ctx()).ink_soft));
            });
            card(ui, icon::COMPUTER, "Extensions", |ui| extensions(app, ui));
            card(ui, icon::HOME, "Overview", |ui| {
                let mut shown = !app.all_clear_dismissed;
                if ui.checkbox(&mut shown, t("Show “All clear” when nothing is notable")).changed() {
                    crate::overview::set_all_clear_hidden(app, !shown);
                }
                ui.label(RichText::new(t("Findings always appear, whatever this setting says.")).small().color(colors(ui.ctx()).ink_soft));
            });
            card(ui, icon::INFO, "Language", |ui| {
                ui.horizontal(|ui| {
                    let german = i18n::is_german();
                    for (name, wanted) in [("English", false), ("Deutsch", true)] {
                        if ui.selectable_label(german == wanted, name).clicked() && german != wanted {
                            i18n::set_german(wanted, !app.demo);
                        }
                    }
                });
                ui.label(RichText::new(t("Changes apply immediately. Copied reports remain in English.")).small().color(colors(ui.ctx()).ink_soft));
            });
        });
}

fn appearance(app: &App, ui: &mut egui::Ui) {
    let context = ui.ctx().clone();
    let selected = crate::theme::appearance(&context);
    let error_id = egui::Id::unique("appearance-save-error");
    ui.horizontal_wrapped(|ui| {
        for value in crate::theme::Appearance::ALL {
            if ui
                .selectable_label(selected == value, t(value.label()))
                .clicked()
            {
                let result =
                    crate::theme::choose(&context, value, !app.demo && app.screenshot.is_none());
                context.data_mut(|data| data.insert_temp(error_id, result.is_err()));
            }
        }
    });
    ui.label(
        RichText::new(t(
            "Changes apply immediately. System follows the light or dark appearance of the operating system.",
        ))
        .small()
        .color(colors(&context).ink_soft),
    );
    if context
        .data_mut(|data| data.get_temp::<bool>(error_id))
        .unwrap_or(false)
    {
        ui.colored_label(
            colors(&context).warning,
            t("Could not save appearance. The selection applies to this session."),
        );
    }
}

fn capture(app: &mut App, ui: &mut egui::Ui) {
    let (label, color) = match &app.local_data().mode {
        Some(Mode::Full) => ("Full capture active", colors(ui.ctx()).good),
        Some(Mode::FullFailed(_)) => ("Kernel events unavailable", colors(ui.ctx()).warning),
        Some(Mode::Basic) => ("Basic capture", colors(ui.ctx()).ink_soft),
        None => ("Waiting for capture status", colors(ui.ctx()).ink_soft),
    };
    ui.label(RichText::new(t(label)).color(color));
    #[cfg(windows)]
    ui.label(RichText::new(t("Basic capture works without administrator rights. Full capture adds kernel events for processes that live less than a second and the network traffic of each process.")).color(colors(ui.ctx()).ink_soft));
    if let Some(Mode::FullFailed(reason)) = &app.local_data().mode {
        ui.label(RichText::new(reason).color(colors(ui.ctx()).warning));
    }
    #[cfg(target_os = "linux")]
    ui.label(RichText::new(t("On Linux the app reads /proc once a second. Processes that start and end between two readings are missed; the app records only while it is open.")).color(colors(ui.ctx()).ink_soft));
    #[cfg(windows)]
    if !matches!(app.local_data().mode, Some(Mode::Full)) {
        ui.add_space(10.0);
        if ui
            .add_enabled(
                !app.demo && app.local_data().mode.is_some(),
                egui::Button::new(t("Restart as administrator")),
            )
            .clicked()
        {
            match crate::platform::relaunch_elevated() {
                Ok(()) => ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close),
                Err(error) => app.set_status(error, false),
            }
        }
        ui.label(RichText::new(t("Windows asks for confirmation. This restarts the app; sensor access is configured separately below.")).small().color(colors(ui.ctx()).ink_soft));
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, PointerButton, RawInput, Rect, Shape, pos2, vec2};

    #[test]
    fn appearance_buttons_change_widgets_and_painted_content_together() {
        let mut app = App::for_test();
        app.demo = true;
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let mut time = 0.0;
        let mut frame = |events| {
            time += 0.1;
            let mut output = ctx.run_ui(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(700.0, 300.0))),
                    events,
                    time: Some(time),
                    ..Default::default()
                },
                |ui| appearance(&app, ui),
            );
            output.textures_delta.clear();
            output
        };
        fn find(shape: &Shape, text: &str) -> Option<egui::Pos2> {
            match shape {
                Shape::Text(shape) if shape.galley.text() == text => {
                    Some(shape.pos + shape.galley.size() / 2.0)
                }
                Shape::Vec(shapes) => shapes.iter().find_map(|shape| find(shape, text)),
                _ => None,
            }
        }
        frame(vec![]);
        for value in [
            crate::theme::Appearance::Light,
            crate::theme::Appearance::Dark,
        ] {
            let output = frame(vec![]);
            let point = output
                .shapes
                .iter()
                .find_map(|shape| find(&shape.shape, t(value.label())))
                .unwrap();
            frame(vec![Event::PointerMoved(point)]);
            for pressed in [true, false] {
                frame(vec![Event::PointerButton {
                    pos: point,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                }]);
            }
            frame(vec![]);
            assert_eq!(crate::theme::appearance(&ctx), value);
            assert_eq!(
                ctx.style_of(ctx.theme()).visuals.panel_fill,
                colors(&ctx).surface
            );
            assert_eq!(
                ctx.style_of(ctx.theme()).visuals.override_text_color,
                Some(colors(&ctx).ink)
            );
        }
    }

    /// Copy the invitation verbatim. On Windows, eframe needs the `clipboard` feature in
    /// `Cargo.toml` to write to the system clipboard.
    #[test]
    fn the_copy_button_hands_the_whole_invitation_to_the_clipboard() {
        let invitation = format!("mon-invite-1:47811:{}:{}", "a".repeat(64), "b".repeat(64));
        let state = mon_plugin::protocol::RemoteState {
            listening: Some("0.0.0.0:47811".to_string()),
            invitation: Some(invitation.clone()),
            invitation_until_ms: mon_runtime::now_ms() + 600_000,
            ..Default::default()
        };
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let mut time = 0.0;
        let mut frame = |events| {
            time += 0.1;
            let mut requests = Vec::new();
            let mut output = ctx.run_ui(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 600.0))),
                    events,
                    time: Some(time),
                    ..Default::default()
                },
                |ui| remote_computers(ui, 0, &state, None, &mut requests),
            );
            output.textures_delta.clear();
            output
        };
        fn find(shape: &Shape, text: &str) -> Option<egui::Pos2> {
            match shape {
                Shape::Text(shape) if shape.galley.text() == text => {
                    Some(shape.pos + shape.galley.size() / 2.0)
                }
                Shape::Vec(shapes) => shapes.iter().find_map(|shape| find(shape, text)),
                _ => None,
            }
        }
        frame(vec![]);
        let output = frame(vec![]);
        let point = output
            .shapes
            .iter()
            .find_map(|shape| find(&shape.shape, t("Copy")))
            .expect("Kopierknopf");
        frame(vec![Event::PointerMoved(point)]);
        let mut copied = Vec::new();
        for pressed in [true, false] {
            let output = frame(vec![Event::PointerButton {
                pos: point,
                button: PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            }]);
            copied.extend(
                output
                    .platform_output
                    .commands
                    .into_iter()
                    .filter_map(|command| match command {
                        egui::OutputCommand::CopyText(text) => Some(text),
                        _ => None,
                    }),
            );
        }
        assert_eq!(copied, vec![invitation]);
    }
}
