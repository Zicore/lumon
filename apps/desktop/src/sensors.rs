//! Set up sensor access for CPU temperature and motherboard fans (ADR 0003).

use std::sync::mpsc::{Receiver, TryRecvError, channel};

use crate::platform::sensors::{Setup, is_installed, is_outdated, run_setup};
use eframe::egui::{self, RichText};

use crate::app::App;
use crate::i18n::t;
use crate::theme::colors;

#[derive(Default)]
pub struct SensorState {
    /// Check for the sidecar under Program Files at startup and after each setup.
    pub installed: bool,
    /// The installed copy predates the bundled version.
    outdated: bool,
    job: Option<(Setup, Receiver<Result<(), String>>)>,
}

impl SensorState {
    pub fn detect() -> Self {
        Self {
            installed: is_installed(),
            outdated: is_outdated(),
            job: None,
        }
    }

    fn start(&mut self, setup: Setup, context: &egui::Context) {
        let (sender, receiver) = channel();
        let repaint = context.clone();
        std::thread::spawn(move || {
            let _ = sender.send(run_setup(setup));
            repaint.request_repaint();
        });
        self.job = Some((setup, receiver));
    }

    /// Result of the current setup once it finishes.
    fn poll(&mut self) -> Option<(Setup, Result<(), String>)> {
        let (setup, receiver) = self.job.as_ref()?;
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err("Sensor setup stopped".to_string()),
        };
        let setup = *setup;
        self.job = None;
        self.installed = is_installed();
        self.outdated = is_outdated();
        Some((setup, result))
    }
}

/// Finish setup even when Settings is closed.
pub fn poll(app: &mut App, context: &egui::Context) {
    if let Some((setup, result)) = app.sensors.poll() {
        match (setup, result) {
            (Setup::Install, Ok(())) => app.set_status(t("Sensor access set up").into(), true),
            (Setup::Remove, Ok(())) => app.set_status(t("Sensor access removed").into(), true),
            (_, Err(error)) => app.set_status(error, false),
        }
    }
    if app.sensors.job.is_some() {
        context.request_repaint_after(std::time::Duration::from_millis(500));
    }
}

fn live(app: &App) -> bool {
    // Settings always apply to the running system, regardless of the recording on display.
    app.local_data().frames.last().is_some_and(|frame| {
        mon_runtime::now_ms().saturating_sub(frame.time_ms) <= 4_000
            && frame.system.sensors.is_some()
    })
}

pub fn settings(app: &mut App, ui: &mut egui::Ui) {
    let live = live(app);
    let (label, color) = if app.sensors.job.is_some() {
        ("Sensor access…", colors(ui.ctx()).ink_soft)
    } else if app.sensors.outdated {
        ("Sensor update available", colors(ui.ctx()).warning)
    } else if live {
        ("Sensor readings active", colors(ui.ctx()).good)
    } else if app.sensors.installed {
        ("Installed, no current readings", colors(ui.ctx()).warning)
    } else {
        ("Not configured", colors(ui.ctx()).ink_soft)
    };
    ui.label(RichText::new(t(label)).color(color));
    ui.label(RichText::new(t("CPU temperature and motherboard fans use a separate background component. Setup needs administrator confirmation once; the app itself can stay in basic capture.")).color(colors(ui.ctx()).ink_soft));
    ui.add_space(6.0);
    ui.label(
        RichText::new(t(
            "Sensor access starts at sign-in and runs without a console window.",
        ))
        .small()
        .color(colors(ui.ctx()).ink_soft),
    );
    if app.sensors.job.is_some() {
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(t("Waiting for sensor setup to finish…"));
        });
        return;
    }
    ui.add_space(10.0);
    ui.add_enabled_ui(!app.demo, |ui| {
        ui.horizontal_wrapped(|ui| {
            let action = if app.sensors.outdated {
                "Update sensor access"
            } else if app.sensors.installed || live {
                "Set up again"
            } else {
                "Set up sensor access"
            };
            if ui.button(t(action)).clicked() {
                app.sensors.start(Setup::Install, ui.ctx());
            }
            if app.sensors.installed && ui.button(t("Remove sensor access")).clicked() {
                app.sensors.start(Setup::Remove, ui.ctx());
            }
        });
    });
    ui.label(RichText::new(t("Setup, updates and removal require Windows administrator confirmation. Removal stops the sensor component and removes its sign-in task.")).small().color(colors(ui.ctx()).ink_soft));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sensor_status_uses_fresh_live_data_even_while_reviewing_old_measurements() {
        let mut app = App::for_test();
        let mut old = mon_model::Frame::default();
        old.system.sensors = Some(mon_model::SensorMetric::default());
        app.data.review = Some(crate::data::Review {
            frames: vec![old],
            catalog: Default::default(),
            start_ms: 0,
            note: None,
        });
        assert!(
            !live(&app),
            "Alte Sensorwerte bedeuten keinen aktiven Sensorzugriff"
        );
        let mut frame = mon_model::Frame {
            time_ms: mon_runtime::now_ms(),
            ..Default::default()
        };
        frame.system.sensors = Some(mon_model::SensorMetric::default());
        app.data.frames.push(frame);
        assert!(live(&app));
        app.data.frames[0].time_ms -= 10_000;
        assert!(!live(&app), "Veraltete Live-Daten gelten nicht als aktiv");
    }

    #[test]
    fn setup_result_is_processed_after_leaving_settings() {
        let mut app = App::for_test();
        let (sender, receiver) = channel();
        app.sensors.job = Some((Setup::Install, receiver));
        sender.send(Err("cancelled for test".into())).unwrap();
        app.page = crate::app::Page::Overview;
        poll(&mut app, &egui::Context::default());
        assert!(app.sensors.job.is_none());
        assert!(
            app.status
                .as_ref()
                .is_some_and(|(text, _, ok)| text == "cancelled for test" && !ok)
        );
    }
}
