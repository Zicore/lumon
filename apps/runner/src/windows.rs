//! On Windows, the runner follows the local collector's stream so only one engine samples the
//! machine (ADR 0005, section 5).

use std::time::{Duration, Instant};

use mon_collect::catalog::Catalog;
use mon_ipc::Names;
use mon_ipc::pipe::{ConnectError, Follower};
use mon_ipc::wire::{Message, build_id};
use mon_model::{ProcKey, ProcUsage};

use crate::Options;
use crate::window::Window;

const POLL: Duration = Duration::from_millis(250);
const RETRY: Duration = Duration::from_secs(2);
/// Mark data stale after this long without a tick, as the app does when following.
const STALE: Duration = Duration::from_secs(5);

/// Current state of the collector stream.
#[derive(Default)]
struct Follow {
    window: Window,
    catalog: Catalog,
    live: Vec<ProcKey>,
    usage: Vec<(ProcKey, ProcUsage)>,
    /// A different build may use an incompatible format. Ignore its data.
    foreign: bool,
    last_update: Option<Instant>,
    /// Most recent collector error, cleared on the next error-free tick.
    error: Option<String>,
}

impl Follow {
    /// Applies a message and returns a note if the stream is incompatible.
    fn apply(&mut self, message: Message) -> Option<String> {
        match message {
            Message::Hello(hello) => {
                // A new stream starts a separate capture. Discard the previous state.
                *self = Self {
                    window: Window {
                        budget: std::mem::take(&mut self.window.budget),
                        ..Window::default()
                    },
                    ..Self::default()
                };
                self.foreign = !hello.compatible();
                self.foreign.then(|| {
                    format!(
                        "capture (pid {}) is build {}, this runner {}: waiting for a matching build",
                        hello.pid,
                        hello.build,
                        build_id()
                    )
                })
            }
            Message::Baseline(_) | Message::Tick(_) if self.foreign => None,
            Message::Baseline(update) | Message::Tick(update) => {
                for meta in update.metas {
                    self.catalog.insert(meta);
                }
                for frame in update.frames {
                    self.window.push(frame);
                }
                self.live = update.live;
                self.usage = update.usage;
                self.window.prune(&mut self.catalog, &self.live);
                self.last_update = Some(Instant::now());
                let changed = self.error != update.status.error;
                self.error = update.status.error;
                self.error.clone().filter(|_| changed)
            }
        }
    }

    /// Returns the collector error or reports that the stream has gone silent.
    fn note(&self, now: Instant) -> Option<String> {
        if let Some(error) = &self.error {
            return Some(format!("capture error: {error}"));
        }
        let silent = now.duration_since(self.last_update?);
        (silent >= STALE).then(|| {
            format!(
                "capture silent for {} s, values are stale",
                silent.as_secs()
            )
        })
    }

    fn observe_own(&mut self) {
        let own = std::process::id();
        let cpus = self
            .window
            .frames
            .back()
            .map_or(1, |frame| frame.system.logical_cpus);
        if let Some((_, usage)) = self.usage.iter().find(|(key, _)| key.pid == own) {
            self.window.budget.observe(usage, cpus);
        }
    }
}

pub fn run(options: &Options) -> Result<(), String> {
    println!(
        "mon-runner {} | Windows | build {} | capture: follows the app or collectord on this computer",
        env!("CARGO_PKG_VERSION"),
        build_id(),
    );
    let names = options
        .names
        .as_deref()
        .map_or_else(Names::production, Names::tagged);
    let begin = Instant::now();
    let mut last_line = begin;
    let mut follow = Follow::default();
    let mut waiting_note: Option<String> = None;
    let mut reading = false;
    let finished = || {
        options
            .seconds
            .is_some_and(|seconds| begin.elapsed() >= Duration::from_secs(seconds))
    };
    while !finished() {
        let mut follower = match Follower::connect(&names) {
            Ok(follower) => follower,
            Err(error) => {
                let note = match error {
                    ConnectError::NoPublisher => {
                        "no capture running: start the app or enable background recording"
                            .to_string()
                    }
                    ConnectError::OtherUser => {
                        "capture runs under another user; not read".to_string()
                    }
                    ConnectError::Io(error) => format!("capture not readable: {error}"),
                };
                if waiting_note.as_ref() != Some(&note) {
                    println!("{note}");
                    waiting_note = Some(note);
                }
                std::thread::sleep(RETRY);
                continue;
            }
        };
        while !finished() {
            let messages = match follower.poll() {
                Ok(messages) => messages,
                Err(error) => {
                    println!("capture ended: {error}");
                    reading = false;
                    break;
                }
            };
            let ticks = messages
                .iter()
                .filter(|message| matches!(message, Message::Tick(_)))
                .count();
            for message in messages {
                if let Some(note) = follow.apply(message)
                    && waiting_note.as_ref() != Some(&note)
                {
                    println!("{note}");
                    waiting_note = Some(note);
                }
            }
            if follow.foreign {
                // Retry later in case an update starts a compatible collector.
                reading = false;
                std::thread::sleep(RETRY);
                break;
            }
            if !reading && !follow.window.frames.is_empty() {
                println!("reading the capture on this computer");
                reading = true;
                waiting_note = None;
            }
            if ticks > 0 {
                follow.observe_own();
            }
            if last_line.elapsed() >= options.every && !follow.window.frames.is_empty() {
                let processes = follow.live.len();
                let note = follow.note(Instant::now());
                println!(
                    "{}",
                    follow
                        .window
                        .summary(&follow.catalog, processes, note.as_deref())
                );
                last_line = Instant::now();
            }
            std::thread::sleep(POLL);
        }
    }
    println!("{}", follow.window.budget.text());
    Ok(())
}

#[cfg(test)]
mod tests {
    use mon_ipc::wire::{Hello, Status, Update};
    use mon_model::{Frame, ProcMeta};

    use super::*;

    fn update(seq: u64, pid: u32) -> Update {
        let key = ProcKey { pid, start_time: 1 };
        Update {
            seq,
            metas: vec![ProcMeta {
                key,
                parent: None,
                parent_pid: 0,
                name: format!("p{pid}"),
                session: 1,
                command: None,
                directory: None,
                inherited: Default::default(),
            }],
            frames: vec![Frame::default()],
            live: vec![key],
            usage: vec![(key, ProcUsage::default())],
            status: Status::default(),
        }
    }

    #[test]
    fn a_new_stream_starts_over() {
        let mut follow = Follow::default();
        follow.apply(Message::Baseline(update(0, 10)));
        follow.apply(Message::Tick(update(1, 11)));
        assert_eq!(follow.window.frames.len(), 2);
        assert!(follow.catalog.contains(&ProcKey {
            pid: 11,
            start_time: 1
        }));
        let note = follow.apply(Message::Hello(Hello {
            protocol: 0,
            build: "other".to_string(),
            stream: 2,
            pid: 99,
            session: 1,
        }));
        assert!(note.is_some_and(|note| note.contains("other")));
        assert!(follow.window.frames.is_empty() && follow.catalog.is_empty());
        // Ignore all data from the incompatible build.
        follow.apply(Message::Tick(update(3, 12)));
        assert!(follow.window.frames.is_empty() && follow.catalog.is_empty());
    }

    #[test]
    fn errors_and_silence_stay_visible() {
        let mut follow = Follow::default();
        follow.apply(Message::Baseline(update(0, 10)));
        let now = Instant::now();
        assert_eq!(follow.note(now), None);
        assert!(
            follow
                .note(now + STALE)
                .is_some_and(|note| note.contains("stale"))
        );
        let mut failing = update(1, 10);
        failing.status.error = Some("ETW lost".to_string());
        assert_eq!(
            follow.apply(Message::Tick(failing.clone())).as_deref(),
            Some("ETW lost")
        );
        // Report once but show the issue on every status line.
        assert_eq!(follow.apply(Message::Tick(failing)), None);
        assert!(
            follow
                .note(Instant::now())
                .is_some_and(|note| note.contains("ETW lost"))
        );
        follow.apply(Message::Tick(update(3, 10)));
        assert_eq!(follow.note(Instant::now()), None);
    }
}
