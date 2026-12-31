//! Finds the session files of the watched agents and keeps what they say up to date.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use mon_plugin::protocol::{
    AgentProcess, AgentReport, AgentState, AgentTask, AgentWatch, MAX_AGENTS, MAX_CALLS,
};

use crate::activity::Activity;
use crate::tail::Tail;
use crate::{claude, codex};

/// Bytes read per pass over all sessions together.
const BUDGET: usize = 6 * 1024 * 1024;
/// Listing folders again for files not found earlier.
const SEARCH_EVERY: Duration = Duration::from_secs(20);
/// How long an earlier session of a process stays after its last program ended.
const KEEP: Duration = Duration::from_secs(10 * 60);
/// A Codex thread written to this recently is in use.
const RECENT: Duration = Duration::from_secs(3 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Agent {
    Claude,
    Codex,
}

/// A session of one agent.
type Key = (Agent, String);

/// Settings folders of both agents.
#[derive(Clone, Debug, Default)]
pub struct Homes {
    pub claude: Vec<PathBuf>,
    pub codex: Vec<PathBuf>,
}

impl Homes {
    /// Files a folder's agent, recognized by its contents.
    pub fn add(&mut self, folder: &Path) {
        for (list, mark) in [
            (&mut self.claude, "projects"),
            (&mut self.codex, "sessions"),
        ] {
            // Both agents have a `sessions` folder. Only Claude Code has `projects`.
            let other = mark == "sessions" && folder.join("projects").is_dir();
            if !other && folder.join(mark).is_dir() && !list.iter().any(|known| known == folder) {
                list.push(folder.to_path_buf());
            }
        }
    }
}

/// What is known about a running agent. Its programs name folders and sessions only while they run,
/// so both are remembered.
#[derive(Default)]
struct Seen {
    entry: Option<claude::Registered>,
    /// Sessions named by programs, with the time of the last mention.
    sessions: Vec<(String, Instant)>,
}

impl Seen {
    fn mention(&mut self, sessions: &[String], now: Instant) {
        for session in sessions {
            match self.sessions.iter_mut().find(|(known, _)| known == session) {
                Some((_, seen)) => *seen = now,
                None => self.sessions.push((session.clone(), now)),
            }
        }
        // The latest one stays as long as the agent runs.
        let latest = self.sessions.iter().map(|(_, seen)| *seen).max();
        self.sessions
            .retain(|(_, seen)| Some(*seen) == latest || now.duration_since(*seen) < KEEP);
    }

    fn sessions(&self) -> impl Iterator<Item = &String> {
        self.sessions.iter().map(|(session, _)| session)
    }
}

struct Session {
    tail: Option<Tail>,
    activity: Activity,
    searched: Option<Instant>,
}

pub struct Follower {
    /// Folders known without the app's help.
    known: Vec<PathBuf>,
    homes: Homes,
    processes: Vec<AgentProcess>,
    /// By process ID and start time.
    seen: HashMap<(u32, u64), Seen>,
    sessions: HashMap<Key, Session>,
    /// Codex threads by ID.
    threads: HashMap<String, PathBuf>,
    recent: Vec<String>,
    threads_listed: Option<Instant>,
    names: Vec<Tail>,
    thread_names: HashMap<String, String>,
    /// Session whose turn it is to read first, so that every session gets part of the budget.
    turn: usize,
}

impl Follower {
    pub fn new(known: Vec<PathBuf>) -> Self {
        let mut follower = Self {
            known: Vec::new(),
            homes: Homes::default(),
            processes: Vec::new(),
            seen: HashMap::new(),
            sessions: HashMap::new(),
            threads: HashMap::new(),
            recent: Vec::new(),
            threads_listed: None,
            names: Vec::new(),
            thread_names: HashMap::new(),
            turn: 0,
        };
        follower.know(known);
        follower
    }

    /// Follows the named agents. Folders named once stay known.
    pub fn watch(&mut self, watch: AgentWatch) {
        self.processes = watch.processes;
        let current: HashSet<(u32, u64)> = self.processes.iter().map(id).collect();
        self.seen.retain(|process, _| current.contains(process));
    }

    /// Adds settings folders.
    pub fn know(&mut self, folders: impl IntoIterator<Item = PathBuf>) {
        for folder in folders {
            if !self.known.contains(&folder) {
                self.known.push(folder);
            }
        }
        let mut homes = Homes::default();
        for folder in &self.known {
            homes.add(folder);
        }
        if homes.codex != self.homes.codex {
            self.threads_listed = None;
            self.names = homes
                .codex
                .iter()
                .map(|home| Tail::new(home.join("session_index.jsonl")))
                .collect();
        }
        self.homes = homes;
    }

    /// Reads what is new within the budget and reports all watched sessions.
    pub fn poll(&mut self, now: Instant) -> AgentReport {
        let mut budget = BUDGET;
        // Each task with the start of its agent, if known.
        let mut tasks = Vec::new();
        for process in &self.processes {
            let seen = self.seen.entry(id(process)).or_default();
            seen.mention(&process.sessions, now);
            if process.agent != "claude" {
                continue;
            }
            let entry = self
                .homes
                .claude
                .iter()
                .find_map(|home| claude::registered(home, process));
            // The agent rewrites its entry often. Reading it halfway keeps the last one.
            if entry.is_some() {
                seen.entry = entry;
            }
            match seen.entry.clone() {
                Some(entry) => tasks.push((
                    AgentTask {
                        title: entry.name,
                        state: entry.state,
                        since_ms: entry.since_ms,
                        ..task(process, entry.session)
                    },
                    entry.started_ms,
                )),
                None => tasks.extend(
                    seen.sessions()
                        .map(|session| (task(process, session.clone()), None)),
                ),
            }
        }
        tasks.extend(
            self.codex_tasks(now, &mut budget)
                .into_iter()
                .map(|task| (task, None)),
        );
        // Session IDs become file names.
        tasks.retain(|(task, _)| is_id(&task.session));
        tasks.truncate(MAX_AGENTS);

        let keys: Vec<Key> = tasks
            .iter()
            .map(|(task, _)| (agent_of(task), task.session.clone()))
            .collect();
        for key in &keys {
            self.locate(key, now);
        }
        let current: HashSet<&Key> = keys.iter().collect();
        self.sessions.retain(|key, _| current.contains(key));
        self.read(&keys, &mut budget);

        for ((task, started), key) in tasks.iter_mut().zip(&keys) {
            if let Some(session) = self.sessions.get(key) {
                describe(task, &session.activity, *started);
            }
            if key.0 == Agent::Codex {
                task.title = self.thread_names.get(&key.1).cloned();
            }
            if task.title.is_none() {
                let session = self.sessions.get(key);
                task.title = session.and_then(|session| session.activity.branch.clone());
            }
        }
        AgentReport {
            tasks: tasks.into_iter().map(|(task, _)| task).collect(),
        }
    }

    /// Threads known from running programs, plus threads in use if only one Codex runs. With
    /// several, the files do not say which process a thread belongs to.
    fn codex_tasks(&mut self, now: Instant, budget: &mut usize) -> Vec<AgentTask> {
        let processes: Vec<AgentProcess> = self
            .processes
            .iter()
            .filter(|process| process.agent == "codex")
            .map(|process| AgentProcess {
                sessions: self
                    .seen
                    .get(&id(process))
                    .map_or_else(Vec::new, |seen| seen.sessions().cloned().collect()),
                ..process.clone()
            })
            .collect();
        if processes.is_empty() {
            return Vec::new();
        }
        if self
            .threads_listed
            .is_none_or(|listed| now.duration_since(listed) >= SEARCH_EVERY)
        {
            self.threads_listed = Some(now);
            self.list_threads();
        }
        for names in &mut self.names {
            names.read(budget, |line| {
                if let Some((thread, name)) = codex::name(line) {
                    self.thread_names.insert(thread, name);
                }
            });
        }
        let mut tasks: Vec<AgentTask> = processes
            .iter()
            .flat_map(|process| {
                process
                    .sessions
                    .iter()
                    .map(|session| task(process, session.clone()))
            })
            .collect();
        if let [process] = processes.as_slice() {
            for thread in &self.recent {
                if !process.sessions.contains(thread) {
                    tasks.push(task(process, thread.clone()));
                }
            }
        }
        tasks
    }

    fn list_threads(&mut self) {
        self.threads = self
            .homes
            .codex
            .iter()
            .flat_map(|home| codex::transcripts(home))
            .collect();
        let mut recent: Vec<(SystemTime, String)> = self
            .threads
            .iter()
            .filter_map(|(thread, path)| {
                let modified = std::fs::metadata(path).ok()?.modified().ok()?;
                let age = SystemTime::now()
                    .duration_since(modified)
                    .unwrap_or_default();
                (age <= RECENT).then(|| (modified, thread.clone()))
            })
            .collect();
        recent.sort_by(|left, right| right.cmp(left));
        recent.truncate(MAX_AGENTS / 2);
        self.recent = recent.into_iter().map(|(_, thread)| thread).collect();
    }

    fn locate(&mut self, key: &Key, now: Instant) {
        let session = self.sessions.entry(key.clone()).or_insert_with(|| Session {
            tail: None,
            activity: Activity::default(),
            searched: None,
        });
        let due = session
            .searched
            .is_none_or(|searched| now.duration_since(searched) >= SEARCH_EVERY);
        if session.tail.is_some() || !due {
            return;
        }
        session.searched = Some(now);
        let path = match key.0 {
            Agent::Claude => self
                .homes
                .claude
                .iter()
                .find_map(|home| claude::transcript(home, &key.1)),
            Agent::Codex => self.threads.get(&key.1).cloned(),
        };
        session.tail = path.map(Tail::new);
    }

    fn read(&mut self, keys: &[Key], budget: &mut usize) {
        for step in 0..keys.len() {
            let turn = (self.turn + step) % keys.len();
            let Some(Session {
                tail: Some(tail),
                activity,
                ..
            }) = self.sessions.get_mut(&keys[turn])
            else {
                continue;
            };
            let end = tail.read(budget, |line| match keys[turn].0 {
                Agent::Claude => claude::line(activity, line),
                Agent::Codex => codex::line(activity, line),
            });
            if !end {
                // Continue here in the next pass.
                self.turn = turn;
                return;
            }
        }
    }
}

fn id(process: &AgentProcess) -> (u32, u64) {
    (process.pid, process.start_time)
}

fn agent_of(task: &AgentTask) -> Agent {
    if task.agent == "codex" {
        Agent::Codex
    } else {
        Agent::Claude
    }
}

fn task(process: &AgentProcess, session: String) -> AgentTask {
    AgentTask {
        agent: process.agent.clone(),
        pid: process.pid,
        start_time: process.start_time,
        session,
        ..AgentTask::default()
    }
}

fn is_id(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 64
        && text
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '-')
}

/// Adds what the transcript says. The state from the process entry takes precedence.
fn describe(task: &mut AgentTask, activity: &Activity, started: Option<u64>) {
    if task.state == AgentState::Unknown {
        task.state = activity.state;
        task.since_ms = activity.since_ms;
    }
    if let Some(title) = &activity.title {
        task.title = Some(title.clone());
    }
    task.request = activity.request.clone();
    task.statement = activity.statement.clone();
    let mut calls = activity.calls(started, task.state == AgentState::Idle);
    calls.drain(..calls.len().saturating_sub(MAX_CALLS));
    task.calls = calls;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Folder;

    const THREAD: &str = "0190aaaa-bbbb-7ccc-8ddd-eeeeffff0000";

    fn process(agent: &str, pid: u32, sessions: &[&str]) -> AgentProcess {
        AgentProcess {
            agent: agent.to_string(),
            pid,
            start_time: 900,
            sessions: sessions.iter().map(|session| session.to_string()).collect(),
        }
    }

    fn follow(folder: &Folder, processes: Vec<AgentProcess>) -> Follower {
        let mut follower = Follower::new(vec![folder.path().to_path_buf()]);
        follower.watch(AgentWatch {
            processes,
            folders: Vec::new(),
        });
        follower
    }

    const CALL: &str = r#"{"type":"assistant","timestamp":"2026-01-01T10:00:00Z","message":{"id":"m1","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"make test"}}]}}"#;

    #[test]
    fn a_claude_session_is_found_by_its_process_entry() {
        let folder = Folder::new("follow-claude");
        folder.write(
            "sessions/42.json",
            r#"{"sessionId":"s-1","procStart":"900","status":"busy","statusUpdatedAt":7,"name":"Shop","nameSource":"auto"}"#,
        );
        folder.write("projects/shop/s-1.jsonl", &format!("{CALL}\n"));
        let mut follower = follow(&folder, vec![process("claude", 42, &["older"])]);
        let report = follower.poll(Instant::now());
        let [task] = report.tasks.as_slice() else {
            panic!("{report:?}");
        };
        assert_eq!((task.session.as_str(), task.pid), ("s-1", 42));
        assert_eq!(task.title.as_deref(), Some("Shop"));
        assert_eq!((task.state, task.since_ms), (AgentState::Working, Some(7)));
        assert_eq!(task.calls[0].command.as_deref(), Some("make test"));
        // A session without a name is called after its branch.
        folder.write(
            "sessions/42.json",
            r#"{"sessionId":"s-2","procStart":"900","status":"busy","name":"shop-3f","nameSource":"derived"}"#,
        );
        folder.write(
            "projects/shop/s-2.jsonl",
            &format!(
                "{}\n",
                CALL.replacen('{', r#"{"gitBranch":"fix/slow-search","#, 1)
            ),
        );
        let report = follower.poll(Instant::now());
        assert_eq!(report.tasks[0].title.as_deref(), Some("Slow search"));
        // Once the agent is idle, an unanswered call no longer runs.
        folder.write(
            "sessions/42.json",
            r#"{"sessionId":"s-1","procStart":"900","status":"idle"}"#,
        );
        assert!(follower.poll(Instant::now()).tasks[0].calls.is_empty());
        // Without the process, its session is forgotten.
        follower.watch(AgentWatch::default());
        assert!(follower.poll(Instant::now()).tasks.is_empty());
        assert!(follower.sessions.is_empty());
    }

    #[test]
    fn a_folder_named_once_stays_known_and_its_file_is_not_read_again() {
        let folder = Folder::new("follow-named");
        folder.write(
            "sessions/42.json",
            r#"{"sessionId":"s-1","procStart":"900","status":"busy","name":"Shop"}"#,
        );
        folder.write("projects/shop/s-1.jsonl", &format!("{CALL}\n"));
        let watch = || AgentWatch {
            processes: vec![process("claude", 42, &[])],
            folders: Vec::new(),
        };
        let mut follower = Follower::new(Vec::new());
        follower.watch(watch());
        assert_eq!(follower.poll(Instant::now()).tasks, []);
        follower.know([folder.path().to_path_buf()]);
        let report = follower.poll(Instant::now());
        assert_eq!(report.tasks[0].title.as_deref(), Some("Shop"));

        // The shell that named the folder has ended.
        follower.watch(watch());
        let key = (Agent::Claude, "s-1".to_string());
        let mut budget = BUDGET;
        assert_eq!(follower.poll(Instant::now()), report);
        follower.read(std::slice::from_ref(&key), &mut budget);
        assert_eq!(budget, BUDGET, "nothing was left to read");
        // An entry caught while it is written changes nothing.
        folder.write("sessions/42.json", "{\"sessionId\":");
        assert_eq!(follower.poll(Instant::now()), report);
    }

    #[test]
    fn sessions_stay_after_their_programs_ended() {
        let folder = Folder::new("follow-kept");
        for session in ["s-1", "s-2"] {
            folder.write(
                &format!("projects/shop/{session}.jsonl"),
                &format!("{CALL}\n"),
            );
        }
        let mut follower = follow(&folder, vec![process("claude", 42, &["s-1"])]);
        let start = Instant::now();
        let mut sessions = |named: Option<&[&str]>, after: Duration| -> Vec<String> {
            if let Some(named) = named {
                follower.watch(AgentWatch {
                    processes: vec![process("claude", 42, named)],
                    folders: Vec::new(),
                });
            }
            let report = follower.poll(start + after);
            assert!(report.tasks.iter().all(|task| !task.calls.is_empty()));
            report.tasks.into_iter().map(|task| task.session).collect()
        };
        assert_eq!(sessions(None, Duration::ZERO), ["s-1"]);
        assert_eq!(sessions(Some(&[]), KEEP * 3), ["s-1"]);
        assert_eq!(sessions(Some(&["s-2"]), KEEP * 4), ["s-2"]);
        assert_eq!(
            sessions(Some(&["s-1"]), KEEP * 4 + KEEP / 2),
            ["s-2", "s-1"]
        );
        assert_eq!(sessions(Some(&[]), KEEP * 6), ["s-1"]);
    }

    #[test]
    fn without_an_entry_the_session_of_its_programs_counts() {
        let folder = Folder::new("follow-fallback");
        folder.write("projects/shop/s-2.jsonl", &format!("{CALL}\n"));
        let mut follower = follow(
            &folder,
            vec![process("claude", 42, &["s-2", "../s-2", "missing"])],
        );
        let report = follower.poll(Instant::now());
        assert_eq!(report.tasks.len(), 2, "a path is not a session");
        assert_eq!(report.tasks[0].state, AgentState::Working);
        assert_eq!(report.tasks[1].session, "missing");
        assert_eq!(report.tasks[1].state, AgentState::Unknown);
    }

    #[test]
    fn recent_codex_threads_belong_to_the_only_codex() {
        let folder = Folder::new("follow-codex");
        folder.write(
            &format!("sessions/2026/01/01/rollout-2026-01-01T10-00-00-{THREAD}.jsonl"),
            "{\"timestamp\":\"2026-01-01T10:00:00Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\"}}\n",
        );
        folder.write(
            "session_index.jsonl",
            &format!("{{\"id\":\"{THREAD}\",\"thread_name\":\"Search\"}}\n"),
        );
        let mut one = follow(&folder, vec![process("codex", 7, &[])]);
        let report = one.poll(Instant::now());
        assert_eq!(report.tasks[0].title.as_deref(), Some("Search"));
        assert_eq!(report.tasks[0].state, AgentState::Working);
        let mut two = follow(
            &folder,
            vec![process("codex", 7, &[]), process("codex", 8, &[THREAD])],
        );
        let report = two.poll(Instant::now());
        assert_eq!(report.tasks.len(), 1);
        assert_eq!(report.tasks[0].pid, 8);
    }

    #[test]
    fn every_session_gets_its_turn_within_the_budget() {
        let folder = Folder::new("follow-budget");
        let filler = format!("{}\n", "x".repeat(1024 * 1024 - 1)).repeat(5);
        let sessions = ["s-1", "s-2", "s-3"];
        for session in sessions {
            folder.write(
                &format!("projects/shop/{session}.jsonl"),
                &format!("{filler}{CALL}\n"),
            );
        }
        let mut follower = follow(&folder, vec![process("claude", 42, &sessions)]);
        let read = |report: AgentReport| {
            report
                .tasks
                .iter()
                .filter(|task| !task.calls.is_empty())
                .count()
        };
        assert_eq!(read(follower.poll(Instant::now())), 1);
        assert_eq!(read(follower.poll(Instant::now())), 2);
        assert_eq!(read(follower.poll(Instant::now())), 3);
    }
}
