//! Claude Code: `sessions/<pid>.json` describes each running process and
//! `projects/<folder>/<session>.jsonl` is the transcript.
//!
//! Both formats are internal. Unknown records and missing fields are skipped.

use std::path::{Path, PathBuf};

use mon_plugin::protocol::{AgentCall, AgentProcess, AgentState};
use serde::Deserialize;
use serde_json::Value;
use serde_json::value::RawValue;

use crate::activity::{Activity, COMMAND, PURPOSE, REQUEST, TITLE};
use crate::text::{clean, parse_time, prose, topic};

/// Larger inputs contain file contents, not descriptions.
const MAX_INPUT: usize = 128 * 1024;

/// Entry a running process keeps about itself.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Registered {
    pub session: String,
    pub name: Option<String>,
    pub state: AgentState,
    pub since_ms: Option<u64>,
    pub started_ms: Option<u64>,
}

/// Reads the entry of `process`. An entry left by an earlier process with the same PID is ignored.
pub fn registered(home: &Path, process: &AgentProcess) -> Option<Registered> {
    let file = home.join("sessions").join(format!("{}.json", process.pid));
    let entry: Value = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
    let start = entry.get("procStart").and_then(|start| match start {
        Value::String(text) => text.parse().ok(),
        other => other.as_u64(),
    });
    if start.is_some_and(|start: u64| start != process.start_time) {
        return None;
    }
    let text = |name: &str| entry.get(name).and_then(Value::as_str);
    let time = |name: &str| entry.get(name).and_then(Value::as_u64);
    // Derived names repeat the folder, which the app shows anyway.
    let name = text("name").filter(|_| text("nameSource") != Some("derived"));
    Some(Registered {
        session: text("sessionId")?.to_string(),
        name: name.and_then(|name| clean(name, TITLE)),
        state: match text("status") {
            Some("busy") => AgentState::Working,
            Some("waiting") => AgentState::Waiting,
            Some("idle") => AgentState::Idle,
            _ => AgentState::Unknown,
        },
        since_ms: time("statusUpdatedAt"),
        started_ms: time("startedAt"),
    })
}

/// Finds the transcript of a session. Its folder name depends on where the session began.
pub fn transcript(home: &Path, session: &str) -> Option<PathBuf> {
    let name = format!("{session}.jsonl");
    std::fs::read_dir(home.join("projects"))
        .ok()?
        .flatten()
        .map(|folder| folder.path().join(&name))
        .find(|path| path.is_file())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record<'a> {
    #[serde(rename = "type")]
    kind: String,
    timestamp: Option<String>,
    #[serde(default)]
    is_sidechain: bool,
    #[serde(default)]
    is_meta: bool,
    #[serde(borrow)]
    message: Option<&'a RawValue>,
    #[serde(borrow)]
    tool_use_result: Option<&'a RawValue>,
    #[serde(borrow)]
    content: Option<&'a RawValue>,
    #[serde(borrow)]
    attachment: Option<&'a RawValue>,
    ai_title: Option<String>,
    custom_title: Option<String>,
    last_prompt: Option<String>,
    git_branch: Option<String>,
}

#[derive(Deserialize)]
struct Message<'a> {
    #[serde(default)]
    id: String,
    #[serde(borrow)]
    content: Option<&'a RawValue>,
    stop_reason: Option<String>,
}

#[derive(Deserialize)]
struct Block<'a> {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(borrow)]
    input: Option<&'a RawValue>,
    text: Option<String>,
    tool_use_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ToolResult {
    background_task_id: Option<String>,
    /// Set if a subagent was started and goes on in the background.
    #[serde(default)]
    is_async: bool,
    agent_id: Option<String>,
}

impl ToolResult {
    /// Name under which the end of the work is announced.
    fn task(self) -> Option<String> {
        self.background_task_id
            .or(self.agent_id.filter(|_| self.is_async))
    }
}

/// Applies one transcript line.
pub fn line(activity: &mut Activity, line: &[u8]) {
    let Ok(text) = std::str::from_utf8(line) else {
        return;
    };
    // Most bytes belong to records without a role here. Some repeat calls and notifications from
    // other records.
    const USED: [&str; 7] = [
        "\"type\":\"assistant\"",
        "\"type\":\"user\"",
        "\"type\":\"ai-title\"",
        "\"type\":\"custom-title\"",
        "\"type\":\"last-prompt\"",
        "\"type\":\"queue-operation\"",
        "\"type\":\"queued_command\"",
    ];
    if !USED.iter().any(|used| text.contains(used)) {
        return;
    }
    let Ok(record) = serde_json::from_str::<Record>(text) else {
        return;
    };
    if record.is_sidechain {
        return;
    }
    if let Some(branch) = &record.git_branch {
        activity.branch = topic(branch);
    }
    let time = record.timestamp.as_deref().and_then(parse_time);
    match record.kind.as_str() {
        "ai-title" => {
            if let Some(title) = record.ai_title.and_then(|title| clean(&title, TITLE)) {
                activity.title = Some(title);
            }
        }
        "custom-title" => {
            if let Some(title) = record.custom_title.and_then(|title| clean(&title, TITLE)) {
                activity.title = Some(title);
            }
        }
        "last-prompt" => {
            if let Some(request) = record.last_prompt.and_then(|text| prose(&text, REQUEST)) {
                activity.request = Some(request);
            }
        }
        "assistant" => {
            if let Some(message) = record.message {
                assistant(activity, message, time);
            }
        }
        "user" => user(activity, &record, time),
        "queue-operation" => {
            if let Some(content) = record.content {
                notification(activity, content.get());
            }
        }
        "attachment" => {
            if let Some(attachment) = record.attachment
                && attachment.get().contains("\"type\":\"queued_command\"")
            {
                notification(activity, attachment.get());
            }
        }
        _ => {}
    }
}

fn blocks<'a>(content: Option<&'a RawValue>) -> Vec<Block<'a>> {
    let Some(Ok(items)) = content.map(|raw| serde_json::from_str::<Vec<&RawValue>>(raw.get()))
    else {
        return Vec::new();
    };
    items
        .into_iter()
        .filter_map(|item| serde_json::from_str(item.get()).ok())
        .collect()
}

fn assistant(activity: &mut Activity, message: &RawValue, time: Option<u64>) {
    let Ok(message) = serde_json::from_str::<Message>(message.get()) else {
        return;
    };
    activity.settle(&message.id);
    for block in blocks(message.content) {
        match block.kind.as_str() {
            "text" => {
                if let Some(statement) = block.text.and_then(|text| prose(&text, REQUEST)) {
                    activity.statement = Some(statement);
                }
            }
            "tool_use" => activity.open(&block.id, &message.id, call(&block, time)),
            _ => {}
        }
    }
    if message.stop_reason.as_deref() == Some("end_turn") {
        activity.enter(AgentState::Idle, time);
    } else {
        activity.enter(AgentState::Working, time);
    }
}

fn call(block: &Block, time: Option<u64>) -> AgentCall {
    let input: Value = block
        .input
        .filter(|raw| raw.get().len() <= MAX_INPUT)
        .and_then(|raw| serde_json::from_str(raw.get()).ok())
        .unwrap_or_default();
    let text = |name: &str| input.get(name).and_then(Value::as_str);
    AgentCall {
        tool: clean(&block.name, 80).unwrap_or_default(),
        purpose: [
            "description",
            "prompt",
            "file_path",
            "pattern",
            "query",
            "url",
            "skill",
        ]
        .into_iter()
        .find_map(|name| clean(text(name)?, PURPOSE)),
        command: text("command").and_then(|command| clean(command, COMMAND)),
        started_ms: time,
        background: false,
    }
}

fn user(activity: &mut Activity, record: &Record, time: Option<u64>) {
    let Some(Ok(message)) = record
        .message
        .map(|raw| serde_json::from_str::<Message>(raw.get()))
    else {
        return;
    };
    let results: Vec<String> = blocks(message.content)
        .into_iter()
        .filter(|block| block.kind == "tool_result")
        .filter_map(|block| block.tool_use_id)
        .collect();
    if results.is_empty() {
        if let Some(content) = message.content {
            notification(activity, content.get());
        }
        if !record.is_meta {
            activity.settle("");
            activity.enter(AgentState::Working, time);
        }
        return;
    }
    let task = record
        .tool_use_result
        .filter(|raw| {
            ["\"backgroundTaskId\"", "\"isAsync\""]
                .iter()
                .any(|name| raw.get().contains(name))
        })
        .and_then(|raw| serde_json::from_str::<ToolResult>(raw.get()).ok())
        .and_then(ToolResult::task);
    for id in results {
        match &task {
            Some(task) => activity.detach(&id, task),
            None => activity.close(&id),
        }
    }
}

/// Closes background tasks that ended. Interim notifications carry no status.
fn notification(activity: &mut Activity, text: &str) {
    for part in text.split("<task-notification>").skip(1) {
        let part = part.split("</task-notification>").next().unwrap_or(part);
        if let (Some(task), Some(_)) = (between(part, "task-id"), between(part, "status")) {
            activity.close_task(task);
        }
    }
}

fn between<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    let (_, rest) = text.split_once(&format!("<{tag}>"))?;
    Some(rest.split_once(&format!("</{tag}>"))?.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Folder;

    fn read(lines: &[&str]) -> Activity {
        let mut activity = Activity::default();
        for text in lines {
            line(&mut activity, text.as_bytes());
        }
        activity
    }

    const TESTS: &str = r#"{"type":"assistant","timestamp":"2026-01-01T10:00:00.000Z","message":{"id":"m1","stop_reason":"tool_use","content":[{"type":"text","text":"I run the tests now."},{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"pnpm test --run","description":"Run the shop tests"}}]}}"#;
    const LINT: &str = r#"{"type":"assistant","timestamp":"2026-01-01T10:00:01.000Z","message":{"id":"m1","stop_reason":"tool_use","content":[{"type":"tool_use","id":"t2","name":"Bash","input":{"command":"pnpm lint"}}]}}"#;

    fn commands(activity: &Activity) -> Vec<String> {
        activity
            .calls(None, false)
            .into_iter()
            .filter_map(|call| call.command)
            .collect()
    }

    #[test]
    fn a_call_without_a_result_is_in_progress() {
        let activity = read(&[
            r#"{"type":"ai-title","aiTitle":"Fix the checkout"}"#,
            r#"{"type":"last-prompt","lastPrompt":"Please fix\nthe checkout"}"#,
            TESTS,
            LINT,
        ]);
        assert_eq!(activity.title.as_deref(), Some("Fix the checkout"));
        assert_eq!(activity.request.as_deref(), Some("Please fix the checkout"));
        assert_eq!(activity.statement.as_deref(), Some("I run the tests now."));
        assert_eq!(activity.state, AgentState::Working);
        // Calls from the same message run side by side.
        assert_eq!(commands(&activity), ["pnpm test --run", "pnpm lint"]);
        let first = &activity.calls(None, false)[0];
        assert_eq!(first.purpose.as_deref(), Some("Run the shop tests"));
        assert_eq!(first.started_ms, Some(1_767_261_600_000));
    }

    #[test]
    fn records_name_the_branch_the_agent_is_on() {
        let on = |branch: &str| TESTS.replacen('{', &format!(r#"{{"gitBranch":"{branch}","#), 1);
        let first = on("task/7-checkout-rounding");
        assert_eq!(read(&[&first]).branch.as_deref(), Some("Checkout rounding"));
        assert_eq!(read(&[&first, &on("main")]).branch, None);
    }

    #[test]
    fn results_later_messages_and_restarts_close_calls() {
        let result = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"ok"}]}}"#;
        assert_eq!(commands(&read(&[TESTS, LINT, result])), ["pnpm lint"]);
        let next = r#"{"type":"assistant","timestamp":"2026-01-01T10:05:00Z","message":{"id":"m2","stop_reason":"end_turn","content":[{"type":"text","text":"Done."}]}}"#;
        let done = read(&[TESTS, LINT, next]);
        assert!(commands(&done).is_empty());
        assert_eq!(
            (done.state, done.since_ms),
            (AgentState::Idle, Some(1_767_261_900_000))
        );
        // The agent started after the call, so an earlier process made it.
        assert!(
            read(&[TESTS])
                .calls(Some(1_767_261_600_001), false)
                .is_empty()
        );
        assert!(read(&[TESTS]).calls(None, true).is_empty());
    }

    #[test]
    fn background_tasks_run_until_their_final_notification() {
        let detached = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"started"}]},"toolUseResult":{"backgroundTaskId":"b7"}}"#;
        let next =
            r#"{"type":"assistant","message":{"id":"m2","stop_reason":"end_turn","content":[]}}"#;
        let running = read(&[TESTS, detached, next]);
        assert!(running.calls(None, true)[0].background);
        let interim = r#"{"type":"queue-operation","content":"<task-notification><task-id>b7</task-id><event>50 %</event></task-notification>"}"#;
        assert_eq!(commands(&read(&[TESTS, detached, interim])).len(), 1);
        let text = "<task-notification><task-id>b7</task-id><status>completed</status></task-notification>";
        for ended in [
            format!(r#"{{"type":"queue-operation","content":"{text}"}}"#),
            format!(r#"{{"type":"user","message":{{"content":"{text}"}}}}"#),
            format!(
                r#"{{"type":"attachment","attachment":{{"type":"queued_command","prompt":"{text}"}}}}"#
            ),
        ] {
            assert!(
                commands(&read(&[TESTS, detached, &ended])).is_empty(),
                "{ended}"
            );
        }
    }

    #[test]
    fn a_subagent_in_the_background_runs_until_its_notification() {
        let call = r#"{"type":"assistant","message":{"id":"m1","content":[{"type":"tool_use","id":"t1","name":"Agent","input":{"description":"Review the shop"}}]}}"#;
        let launched = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1"}]},"toolUseResult":{"isAsync":true,"status":"async_launched","agentId":"a7"}}"#;
        let next =
            r#"{"type":"assistant","message":{"id":"m2","stop_reason":"end_turn","content":[]}}"#;
        let calls = |lines: &[&str]| read(lines).calls(None, true);
        let running = calls(&[call, launched, next]);
        assert_eq!(running[0].purpose.as_deref(), Some("Review the shop"));
        assert!(running[0].background);
        let ended = r#"{"type":"queue-operation","content":"<task-notification><task-id>a7</task-id><status>completed</status></task-notification>"}"#;
        assert!(calls(&[call, launched, next, ended]).is_empty());
        // The result of a subagent the agent waited for also names it.
        let waited = launched.replace("\"isAsync\":true,", "\"isAsync\":false,");
        assert!(calls(&[call, &waited]).is_empty());
    }

    #[test]
    fn copies_subagents_and_unknown_shapes_are_skipped() {
        let activity = read(&[
            &TESTS.replace(
                "\"type\":\"assistant\",",
                "\"type\":\"assistant\",\"isSidechain\":true,",
            ),
            &TESTS.replacen("\"type\":\"assistant\"", "\"type\":\"api-request-blob\"", 1),
            r#"{"type":"assistant","message":"moved elsewhere"}"#,
            r#"{"type":"assistant","message":{"id":"m","content":[{"type":"tool_use","input":7},3]}}"#,
            r#"{"type":"user","message":{"content":{"a":1}}}"#,
            r#"{"type":"user""#,
        ]);
        assert!(commands(&activity).is_empty());
        assert_eq!(activity.title, None);
    }

    #[test]
    fn a_process_entry_must_belong_to_this_process() {
        let folder = Folder::new("claude-entry");
        folder.write(
            "sessions/42.json",
            r#"{"pid":42,"sessionId":"s-1","procStart":"900","name":"Checkout","nameSource":"auto","status":"busy","statusUpdatedAt":5,"startedAt":3}"#,
        );
        let process = |start_time| AgentProcess {
            agent: "claude".to_string(),
            pid: 42,
            start_time,
            sessions: Vec::new(),
        };
        let entry = registered(folder.path(), &process(900)).unwrap();
        assert_eq!(
            entry,
            Registered {
                session: "s-1".to_string(),
                name: Some("Checkout".to_string()),
                state: AgentState::Working,
                since_ms: Some(5),
                started_ms: Some(3),
            }
        );
        assert_eq!(registered(folder.path(), &process(901)), None);
        folder.write(
            "sessions/42.json",
            r#"{"sessionId":"s-1","name":"shop-3f","nameSource":"derived"}"#,
        );
        let entry = registered(folder.path(), &process(900)).unwrap();
        assert_eq!((entry.name, entry.state), (None, AgentState::Unknown));
    }
}
