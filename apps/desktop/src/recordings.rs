//! Inventory of recording files. Keep file system access off the UI thread.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use eframe::egui::{self, RichText};
use mon_recorder::{RecordingFile, list_recordings};

use crate::i18n::{t, tf};
use crate::theme::{bytes, colors, regular, semibold};

const REFRESH: Duration = Duration::from_secs(5);

#[derive(Default)]
pub struct RecordingState {
    pub selected: bool,
    directory: PathBuf,
    files: Vec<RecordingFile>,
    error: Option<String>,
    pending: Option<Receiver<std::io::Result<Vec<RecordingFile>>>>,
    loaded: Option<Instant>,
    demo: bool,
}

impl RecordingState {
    pub fn new(demo: bool) -> Self {
        let directory = if demo {
            PathBuf::from(r"C:\Sample recordings")
        } else {
            mon_runtime::recordings_dir()
        };
        let files = if demo {
            [1_245_760, 987_136, 1_320_960]
                .into_iter()
                .enumerate()
                .map(|(index, size_bytes)| RecordingFile {
                    path: directory.join(format!("{:010}.monrec", 498_324 - index)),
                    size_bytes,
                })
                .collect()
        } else {
            Vec::new()
        };
        Self {
            directory,
            files,
            demo,
            ..Self::default()
        }
    }

    fn refresh(&mut self, context: &egui::Context) {
        if let Some(receiver) = &self.pending {
            let result = match receiver.try_recv() {
                Ok(result) => Some(result.map_err(|error| error.to_string())),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => {
                    Some(Err(t("Recording scan interrupted").to_string()))
                }
            };
            if let Some(result) = result {
                match result {
                    Ok(files) => {
                        self.files = files;
                        self.error = None;
                    }
                    Err(error) => {
                        self.files.clear();
                        self.error = Some(error);
                    }
                }
                self.pending = None;
                self.loaded = Some(Instant::now());
            }
        }
        if self.demo {
            return;
        }
        context.request_repaint_after(REFRESH);
        if self.pending.is_some() || self.loaded.is_some_and(|time| time.elapsed() < REFRESH) {
            return;
        }
        let directory = self.directory.clone();
        let repaint = context.clone();
        let (sender, receiver) = channel();
        std::thread::spawn(move || {
            let _ = sender.send(list_recordings(&directory));
            repaint.request_repaint();
        });
        self.pending = Some(receiver);
    }

    pub fn show(&mut self, ui: &mut egui::Ui) {
        self.refresh(ui.ctx());
        ui.horizontal(|ui| {
            ui.label(RichText::new(t("Recordings")).font(semibold(14.0)));
            if !self.demo && ui.button(t("Refresh")).clicked() {
                self.loaded = None;
                self.refresh(ui.ctx());
            }
            if self.pending.is_some() {
                ui.spinner();
            }
        });
        ui.label(
            RichText::new(t("Storage location"))
                .font(regular(12.0))
                .color(colors(ui.ctx()).ink_soft),
        );
        ui.add(
            egui::Label::new(self.directory.to_string_lossy())
                .wrap()
                .selectable(true),
        );
        ui.add_space(8.0);
        if let Some(error) = &self.error {
            ui.label(
                RichText::new(tf("Cannot read recordings: {}", &[error]))
                    .color(colors(ui.ctx()).warning),
            );
            return;
        }
        if self.files.is_empty() {
            ui.label(t(if self.pending.is_some() {
                "Loading recordings…"
            } else {
                "No recordings yet"
            }));
            return;
        }
        let total: u64 = self.files.iter().map(|file| file.size_bytes).sum();
        ui.label(
            RichText::new(tf(
                "{} files · {} on disk",
                &[&self.files.len().to_string(), &bytes(total as f64)],
            ))
            .color(colors(ui.ctx()).ink_soft),
        );
        ui.add_space(8.0);
        egui::ScrollArea::vertical()
            .id_salt("recording_files")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                for file in &self.files {
                    ui.separator();
                    ui.horizontal_wrapped(|ui| {
                        let name = file.path.file_name().unwrap_or_default().to_string_lossy();
                        ui.label(RichText::new(name).font(semibold(13.0)));
                        ui.label(bytes(file.size_bytes as f64))
                            .on_hover_text(tf("{} bytes", &[&file.size_bytes.to_string()]));
                    });
                    ui.add(
                        egui::Label::new(
                            RichText::new(file.path.to_string_lossy())
                                .font(regular(12.0))
                                .color(colors(ui.ctx()).ink_soft),
                        )
                        .wrap()
                        .selectable(true),
                    );
                    ui.add_space(6.0);
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn visible_text(state: &mut RecordingState, width: f32) -> String {
        fn collect(shape: &egui::epaint::Shape, text: &mut String) {
            match shape {
                egui::epaint::Shape::Text(label) => {
                    text.push_str(label.galley.text());
                    text.push('\n');
                }
                egui::epaint::Shape::Vec(shapes) => {
                    for shape in shapes {
                        collect(shape, text);
                    }
                }
                _ => {}
            }
        }
        let context = egui::Context::default();
        crate::theme::install(&context);
        let mut text = String::new();
        for _ in 0..2 {
            let mut output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width, 900.0),
                    )),
                    ..Default::default()
                },
                |ui| state.show(ui),
            );
            text.clear();
            output.textures_delta.clear();
            for shape in output.shapes {
                collect(&shape.shape, &mut text);
            }
        }
        text
    }

    #[test]
    fn file_names_sizes_and_paths_remain_visible_in_narrow_views() {
        let mut state = RecordingState::new(true);
        let file = state.files[0].clone();
        let text = visible_text(&mut state, 360.0);
        assert!(text.contains(file.path.file_name().unwrap().to_str().unwrap()));
        assert!(text.contains(&file.path.to_string_lossy().to_string()));
        assert!(text.contains(&bytes(file.size_bytes as f64)));
    }

    #[test]
    fn empty_and_failed_scans_have_distinct_messages() {
        let mut state = RecordingState::new(true);
        state.files.clear();
        assert!(visible_text(&mut state, 600.0).contains(t("No recordings yet")));
        state.error = Some("test read failure".to_string());
        let text = visible_text(&mut state, 600.0);
        assert!(text.contains("test read failure"));
        assert!(!text.contains(t("No recordings yet")));
    }
}
