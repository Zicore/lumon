//! Agents extension: tells the app what the coding agents on this computer are working on.
//!
//! The app names the running agent processes. The extension finds their session files, follows
//! them and reports titles, states and calls in progress. It never changes them, starts nothing and
//! uses no network. All texts are redacted and shortened before they leave this process.
//!
//! The app finds settings folders outside the default location in the command lines of running
//! programs. Those programs end soon, so the folders are remembered in `MON_PLUGIN_DATA`. Further
//! folders can be listed there in `agents.txt`.

mod activity;
mod claude;
mod codex;
mod follower;
mod tail;
#[cfg(test)]
mod testing;
mod text;

use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use mon_plugin::protocol::{
    self, AgentReport, CONTRACT_MAJOR, CONTRACT_MINOR, FromPlugin, ToPlugin,
};

use crate::follower::Follower;

const EVERY: Duration = Duration::from_millis(1500);
const FOLDERS_FILE: &str = "agents.txt";
const FOUND_FILE: &str = "found-folders.txt";
const MAX_FOUND: usize = 16;

/// Default folders, folders from this process's own environment and those listed by the user.
fn known_folders(data: Option<&Path>) -> Vec<PathBuf> {
    let home = std::env::home_dir().filter(|home| !home.as_os_str().is_empty());
    let mut folders: Vec<PathBuf> = [("CLAUDE_CONFIG_DIR", ".claude"), ("CODEX_HOME", ".codex")]
        .into_iter()
        .flat_map(|(variable, name)| {
            [
                std::env::var_os(variable).map(PathBuf::from),
                home.as_ref().map(|home| home.join(name)),
            ]
        })
        .flatten()
        .collect();
    if let Some(data) = data {
        folders.extend(listed_folders(&data.join(FOLDERS_FILE)));
    }
    folders
}

/// Reads the folder list, creating it with an explanation if missing.
fn listed_folders(file: &Path) -> Vec<PathBuf> {
    let Ok(text) = std::fs::read_to_string(file) else {
        let _ = std::fs::write(
            file,
            "# Further settings folders of Claude Code or Codex, one per line.\n# Turn the extension off and on after a change.\n",
        );
        return Vec::new();
    };
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(PathBuf::from)
        .collect()
}

/// Settings folders the app named, kept for the next start. The latest stand last.
struct Found {
    file: Option<PathBuf>,
    folders: Vec<PathBuf>,
}

impl Found {
    fn load(file: Option<PathBuf>) -> Self {
        let text = file
            .as_ref()
            .and_then(|file| std::fs::read_to_string(file).ok())
            .unwrap_or_default();
        let mut folders: Vec<PathBuf> = text
            .lines()
            .filter(|line| !line.is_empty())
            .map(PathBuf::from)
            .collect();
        folders.drain(..folders.len().saturating_sub(MAX_FOUND));
        Self { file, folders }
    }

    /// Remembers new folders and drops the oldest beyond the limit.
    fn add(&mut self, named: &[String]) {
        let mut changed = false;
        for folder in named {
            let folder = PathBuf::from(folder);
            if !self.folders.contains(&folder) && folder.is_dir() {
                self.folders.push(folder);
                changed = true;
            }
        }
        if !changed {
            return;
        }
        let excess = self.folders.len().saturating_sub(MAX_FOUND);
        self.folders.drain(..excess);
        if let Some(file) = &self.file {
            let lines: Vec<_> = self
                .folders
                .iter()
                .map(|folder| folder.to_string_lossy())
                .collect();
            // Without the file, the folders are found again as soon as an agent runs a command.
            let _ = std::fs::write(file, lines.join("\n") + "\n");
        }
    }
}

/// Encodes a report. If the texts exceed one message, the calls give way first.
fn encode(report: AgentReport) -> Option<Vec<u8>> {
    let mut message = FromPlugin::Agents(report);
    if let Ok(framed) = protocol::encode(&message) {
        return Some(framed);
    }
    if let FromPlugin::Agents(report) = &mut message {
        for task in &mut report.tasks {
            task.calls.truncate(2);
        }
    }
    protocol::encode(&message).ok()
}

fn main() {
    let (sender, received) = channel();
    std::thread::spawn(move || {
        let mut input = BufReader::new(std::io::stdin());
        while let Ok(message) = protocol::read::<ToPlugin>(&mut input) {
            if sender.send(message).is_err() {
                return;
            }
        }
    });
    let mut output = std::io::stdout().lock();
    match received.recv() {
        Ok(ToPlugin::Hello { major, .. }) if major == CONTRACT_MAJOR => {}
        _ => return,
    }
    let hello = FromPlugin::Hello {
        major: CONTRACT_MAJOR,
        minor: CONTRACT_MINOR,
        id: "agents".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
    };
    if protocol::write(&mut output, &hello).is_err() {
        return;
    }

    let data = std::env::var_os(protocol::DATA_DIR).map(PathBuf::from);
    let fixed = known_folders(data.as_deref());
    let mut found = Found::load(data.map(|data| data.join(FOUND_FILE)));
    let mut follower = Follower::new([fixed.clone(), found.folders.clone()].concat());
    let mut watching = false;
    let mut sent = None;
    let mut due = Instant::now();
    loop {
        let wait = due.saturating_duration_since(Instant::now());
        match received.recv_timeout(wait) {
            Ok(ToPlugin::Health { id }) => {
                if protocol::write(&mut output, &FromPlugin::Health { id }).is_err() {
                    return;
                }
            }
            Ok(ToPlugin::Agents(watch)) => {
                found.add(&watch.folders);
                follower.know([fixed.clone(), found.folders.clone()].concat());
                follower.watch(watch);
                watching = true;
            }
            Ok(ToPlugin::Shutdown) | Err(RecvTimeoutError::Disconnected) => return,
            Ok(ToPlugin::Hello { .. } | ToPlugin::Remote(_)) => {}
            Err(RecvTimeoutError::Timeout) => {
                due = Instant::now() + EVERY;
                if !watching {
                    continue;
                }
                let report = follower.poll(Instant::now());
                if sent.as_ref() == Some(&report) {
                    continue;
                }
                sent = Some(report.clone());
                let written = encode(report).is_none_or(|framed| {
                    std::io::Write::write_all(&mut output, &framed)
                        .and_then(|()| std::io::Write::flush(&mut output))
                        .is_ok()
                });
                if !written {
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mon_plugin::protocol::{AgentCall, AgentTask, MAX_AGENTS, MAX_CALLS, MAX_MESSAGE};

    #[test]
    fn listed_folders_skip_comments_and_the_file_is_created_once() {
        let folder = testing::Folder::new("listed");
        let file = folder.path().join(FOLDERS_FILE);
        assert!(listed_folders(&file).is_empty());
        assert!(std::fs::read_to_string(&file).unwrap().starts_with('#'));
        std::fs::write(&file, "# note\n\n /work/agent \n").unwrap();
        assert_eq!(listed_folders(&file), [PathBuf::from("/work/agent")]);
    }

    #[test]
    fn found_folders_survive_a_restart_within_a_limit() {
        let folder = testing::Folder::new("found");
        let file = folder.path().join(FOUND_FILE);
        let named = |index: usize| {
            let home = folder.path().join(format!("home-{index}"));
            std::fs::create_dir_all(&home).unwrap();
            home.to_string_lossy().into_owned()
        };
        let mut found = Found::load(Some(file.clone()));
        assert!(found.folders.is_empty());
        found.add(&[named(0), "/missing/folder".to_string()]);
        found.add(&[]);
        assert_eq!(
            Found::load(Some(file.clone())).folders,
            [PathBuf::from(named(0))]
        );
        for index in 1..=MAX_FOUND {
            found.add(&[named(index)]);
        }
        let kept = Found::load(Some(file)).folders;
        assert_eq!(kept, found.folders);
        assert_eq!(kept.len(), MAX_FOUND);
        assert_eq!(kept[0], PathBuf::from(named(1)));
    }

    #[test]
    fn a_full_report_fits_in_a_message() {
        let call = AgentCall {
            purpose: Some("ä".repeat(activity::PURPOSE)),
            command: Some("ä".repeat(activity::COMMAND)),
            ..AgentCall::default()
        };
        let task = AgentTask {
            request: Some("ä".repeat(activity::REQUEST)),
            statement: Some("ä".repeat(activity::REQUEST)),
            calls: vec![call; MAX_CALLS],
            ..AgentTask::default()
        };
        let report = AgentReport {
            tasks: vec![task; MAX_AGENTS],
        };
        assert!(encode(report).unwrap().len() <= MAX_MESSAGE + 4);
    }
}
