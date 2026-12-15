//! Fetch file metadata only for visible columns. The worker handles process and file access.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use crate::platform::{
    file_info::{self, Info},
    procinfo,
};
use eframe::egui;
use mon_collect::tree::{Node, NodeKind};
use mon_model::ProcKey;

use crate::cache::Bounded;
use crate::source::LocalKey;

const QUEUE: usize = 32;
const FILES: usize = 256;
const PROCESSES: usize = 2048;
type ResultItem = (ProcKey, Option<Arc<Info>>);

struct State {
    requests: mpsc::SyncSender<ProcKey>,
    results: mpsc::Receiver<ResultItem>,
    pending: HashSet<ProcKey>,
    processes: Bounded<ProcKey, Option<Arc<Info>>>,
}

impl State {
    fn new() -> Self {
        let (requests, work) = mpsc::sync_channel(QUEUE);
        let (done, results) = mpsc::sync_channel(QUEUE);
        let _ = std::thread::Builder::new()
            .name("process-file-info".into())
            .spawn(move || {
                let mut files = Bounded::new(FILES);
                while let Ok(key) = work.recv() {
                    if done.send((key, process_info(key, &mut files))).is_err() {
                        break;
                    }
                }
            });
        Self {
            requests,
            results,
            pending: HashSet::new(),
            processes: Bounded::new(PROCESSES),
        }
    }

    fn get(&mut self, ctx: &egui::Context, key: ProcKey, allow_load: bool) -> Option<Arc<Info>> {
        while let Ok((key, info)) = self.results.try_recv() {
            self.pending.remove(&key);
            self.processes.insert(key, info);
        }
        if !self.pending.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        if let Some(info) = self.processes.items.get(&key) {
            return info.clone();
        }
        if allow_load
            && self.pending.len() < QUEUE
            && !self.pending.contains(&key)
            && self.requests.try_send(key).is_ok()
        {
            self.pending.insert(key);
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        None
    }
}

fn process_info(key: ProcKey, files: &mut Bounded<String, Option<Arc<Info>>>) -> Option<Arc<Info>> {
    if !procinfo::is_same_process(key) {
        return None;
    }
    let path = procinfo::image_path(key.pid)?;
    if !procinfo::is_same_process(key) {
        return None;
    }
    let name = path.to_lowercase();
    if !files.items.contains_key(&name) {
        files.insert(name.clone(), file_info::load(&path).map(Arc::new));
    }
    files.items.get(&name)?.clone()
}

/// Only use this cache for local processes. Its keys, PID and start time, are machine-specific.
pub fn get(
    ctx: &egui::Context,
    node: &Node,
    local: Option<&LocalKey>,
    allow_load: bool,
) -> Option<Arc<Info>> {
    let key = local?.key();
    if node.kind == NodeKind::System {
        return None;
    }
    let id = egui::Id::unique("process-file-info-cache");
    let cache = ctx.data_mut(|data| {
        if allow_load {
            Some(
                data.get_temp_mut_or_insert_with(id, || Arc::new(Mutex::new(State::new())))
                    .clone(),
            )
        } else {
            data.get_temp::<Arc<Mutex<State>>>(id)
        }
    })?;
    cache.lock().ok()?.get(ctx, key, allow_load)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_failures_and_review_do_not_request_process_access() {
        let ctx = egui::Context::default();
        let (requests, work) = mpsc::sync_channel(QUEUE);
        let (done, results) = mpsc::sync_channel(QUEUE);
        let mut state = State {
            requests,
            results,
            pending: HashSet::new(),
            processes: Bounded::new(PROCESSES),
        };
        let key = ProcKey {
            pid: 123,
            start_time: 456,
        };
        assert!(state.get(&ctx, key, false).is_none());
        assert!(work.try_recv().is_err());
        state.get(&ctx, key, true);
        assert_eq!(work.try_recv().unwrap(), key);
        state.get(&ctx, key, true);
        assert!(work.try_recv().is_err(), "pending request duplicated");
        done.send((key, None)).unwrap();
        state.get(&ctx, key, true);
        assert!(work.try_recv().is_err(), "negative result retried");
        let shared = Arc::new(Info {
            company: Some("Example".into()),
            description: None,
        });
        done.send((key, Some(shared.clone()))).unwrap();
        assert!(Arc::ptr_eq(&state.get(&ctx, key, false).unwrap(), &shared));
        for pid in 200..300 {
            state.get(&ctx, ProcKey { pid, start_time: 1 }, true);
        }
        assert_eq!(state.pending.len(), QUEUE);
    }

    #[test]
    fn reused_pid_cannot_load_metadata() {
        let key = ProcKey {
            pid: std::process::id(),
            start_time: 0,
        };
        assert!(process_info(key, &mut Bounded::new(FILES)).is_none());
    }
}
