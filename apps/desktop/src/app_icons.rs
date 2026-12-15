//! Bounded shared icon cache. Only the worker reads processes and executables.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use crate::platform::{app_icon, procinfo};
use eframe::egui::{self, Color32, Rect, TextureHandle, pos2};
use mon_collect::tree::{Node, NodeKind};
use mon_model::ProcKey;

use crate::cache::Bounded;
use crate::source::LocalKey;
use crate::theme::{colors, icon, icons};

const MAX_IMAGES: usize = 256;
const MAX_PROCESSES: usize = 2048;
const QUEUE_SIZE: usize = 32;

struct Loaded {
    key: ProcKey,
    image: Option<(String, app_icon::Image)>,
}

struct State {
    requests: mpsc::SyncSender<ProcKey>,
    results: mpsc::Receiver<Loaded>,
    pending: HashSet<ProcKey>,
    processes: Bounded<ProcKey, Option<String>>,
    textures: Bounded<String, TextureHandle>,
}

impl State {
    fn new() -> Self {
        let (requests, work) = mpsc::sync_channel(QUEUE_SIZE);
        let (done, results) = mpsc::sync_channel(QUEUE_SIZE);
        let _ = std::thread::Builder::new()
            .name("app-icons".into())
            .spawn(move || {
                let mut files = Bounded::new(MAX_IMAGES);
                while let Ok(key) = work.recv() {
                    let image = process_icon(key, &mut files);
                    if done.send(Loaded { key, image }).is_err() {
                        break;
                    }
                }
            });
        Self {
            requests,
            results,
            pending: HashSet::new(),
            processes: Bounded::new(MAX_PROCESSES),
            textures: Bounded::new(MAX_IMAGES),
        }
    }

    fn texture(
        &mut self,
        context: &egui::Context,
        key: ProcKey,
        allow_load: bool,
    ) -> Option<egui::TextureId> {
        while let Ok(loaded) = self.results.try_recv() {
            self.pending.remove(&loaded.key);
            let path = loaded.image.map(|(path, image)| {
                if !self.textures.items.contains_key(&path) {
                    let image = egui::ColorImage::from_rgba_unmultiplied(
                        [app_icon::SIZE, app_icon::SIZE],
                        &image.rgba,
                    );
                    // Keep executable paths out of texture and debug labels.
                    let texture = context.load_texture(
                        "application icon",
                        image,
                        egui::TextureOptions::LINEAR,
                    );
                    self.textures.insert(path.clone(), texture);
                }
                path
            });
            self.processes.insert(loaded.key, path);
        }
        if !self.pending.is_empty() {
            context.request_repaint_after(Duration::from_millis(100));
        }
        match self.processes.items.get(&key) {
            Some(Some(path)) => {
                if let Some(texture) = self.textures.items.get(path) {
                    return Some(texture.id());
                }
                // Reload an evicted texture only when the process becomes visible again.
            }
            Some(None) => return None,
            None => {}
        }
        if allow_load
            && self.pending.len() < QUEUE_SIZE
            && !self.pending.contains(&key)
            && self.requests.try_send(key).is_ok()
        {
            self.pending.insert(key);
            context.request_repaint_after(Duration::from_millis(100));
        }
        None
    }
}

fn process_icon(
    key: ProcKey,
    files: &mut Bounded<String, Option<app_icon::Image>>,
) -> Option<(String, app_icon::Image)> {
    if !procinfo::is_same_process(key) {
        return None;
    }
    let path = procinfo::image_path(key.pid)?;
    // `image_path` opens another handle. Reject PIDs reused between reads.
    if !procinfo::is_same_process(key) {
        return None;
    }
    let cache_key = path.to_lowercase();
    if !files.items.contains_key(&cache_key) {
        files.insert(cache_key.clone(), app_icon::load(&path));
    }
    files
        .items
        .get(&cache_key)?
        .clone()
        .map(|image| (cache_key, image))
}

/// Show a cached icon or a neutral fallback. Demo and review modes never initiate process or
/// file access. Rows with the same path share a texture. Remote rows always use the fallback
/// because PID and start time identify a process only within one machine.
pub fn paint(
    ui: &egui::Ui,
    painter: &egui::Painter,
    rect: Rect,
    node: &Node,
    local: Option<&LocalKey>,
    allow_load: bool,
) {
    let id = egui::Id::unique("application-icon-cache");
    let key = local.map(LocalKey::key);
    let cache = key.and_then(|_| {
        ui.ctx().data_mut(|data| {
            if allow_load && node.kind != NodeKind::System {
                Some(
                    data.get_temp_mut_or_insert_with(id, || Arc::new(Mutex::new(State::new())))
                        .clone(),
                )
            } else {
                data.get_temp::<Arc<Mutex<State>>>(id)
            }
        })
    });
    let texture = cache.zip(key).and_then(|(cache, key)| {
        cache
            .lock()
            .ok()?
            .texture(ui.ctx(), key, allow_load && node.kind != NodeKind::System)
    });
    if let Some(texture) = texture {
        painter.image(
            texture,
            rect,
            Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
            Color32::WHITE,
        );
    } else {
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            if node.kind == NodeKind::System {
                icon::SETTINGS
            } else {
                icon::FILE
            },
            icons(14.0),
            colors(ui.ctx()).ink_faint,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_cache_evicts_old_entries_and_updates_without_duplicate_slots() {
        let mut cache = Bounded::new(2);
        cache.insert(1, "old");
        cache.insert(1, "updated");
        cache.insert(2, "second");
        assert_eq!(cache.items[&1], "updated");
        cache.insert(3, "third");
        assert!(!cache.items.contains_key(&1));
        assert_eq!(cache.items.len(), 2);
        assert_eq!(cache.order.len(), 2);
    }

    #[test]
    fn stale_process_identity_cannot_load_a_reused_pid_icon() {
        let mut files = Bounded::new(2);
        assert!(
            process_icon(
                ProcKey {
                    pid: std::process::id(),
                    start_time: 1
                },
                &mut files
            )
            .is_none()
        );
        assert!(files.items.is_empty());
    }

    #[test]
    fn shared_images_failures_and_pending_requests_are_cached() {
        let context = egui::Context::default();
        let (requests, work) = mpsc::sync_channel(QUEUE_SIZE);
        let (done, results) = mpsc::sync_channel(QUEUE_SIZE);
        let mut state = State {
            requests,
            results,
            pending: HashSet::new(),
            processes: Bounded::new(MAX_PROCESSES),
            textures: Bounded::new(MAX_IMAGES),
        };
        let key = |start_time| ProcKey {
            pid: 42,
            start_time,
        };
        for n in [1, 2] {
            done.send(Loaded {
                key: key(n),
                image: Some((
                    "fixture.exe".into(),
                    app_icon::Image {
                        rgba: vec![255; app_icon::SIZE * app_icon::SIZE * 4],
                    },
                )),
            })
            .unwrap();
        }
        done.send(Loaded {
            key: key(3),
            image: None,
        })
        .unwrap();
        let first = state
            .texture(&context, key(1), false)
            .expect("loaded texture");
        assert_eq!(Some(first), state.texture(&context, key(2), false));
        assert_eq!(state.textures.items.len(), 1);
        assert!(state.texture(&context, key(3), true).is_none());
        assert!(
            work.try_recv().is_err(),
            "failed icons must not retry every frame"
        );
        state.texture(&context, key(4), false);
        assert!(
            work.try_recv().is_err(),
            "review must not queue live process access"
        );
        state.texture(&context, key(4), true);
        state.texture(&context, key(4), true);
        assert_eq!(work.try_recv().unwrap(), key(4));
        assert!(work.try_recv().is_err(), "one request per process identity");
        state.texture(&context, key(5), true);
        assert_eq!(
            work.try_recv().unwrap(),
            key(5),
            "reused PID is a new identity"
        );
        let mut output = context.run_ui(Default::default(), |_| {});
        output.textures_delta.clear();
    }
}
