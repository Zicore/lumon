//! Codex: `sessions/YYYY/MM/DD/rollout-<time>-<thread>.jsonl` is the transcript of a thread and
//! `session_index.jsonl` holds the thread names.
//!
//! Both formats are internal. Unknown records and missing fields are skipped.

use std::path::{Path, PathBuf};

use mon_plugin::protocol::{AgentCall, AgentState};
use serde::Deserialize;
use serde_json::Value;
use serde_json::value::RawValue;

use crate::activity::{Activity, COMMAND, PURPOSE, REQUEST, TITLE};
use crate::text::{clean, parse_time, prose, topic};

/// Larger payloads contain outputs and images.
const MAX_PAYLOAD: usize = 256 * 1024;

/// All transcripts with their thread IDs.
pub fn transcripts(home: &Path) -> Vec<(String, PathBuf)> {
    fn walk(folder: &Path, depth: usize, found: &mut Vec<(String, PathBuf)>) {
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            let path = entry.path();
            if depth > 0 {
                if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    walk(&path, depth - 1, found);
                }
            } else if let Some(thread) = thread_of(&path) {
                found.push((thread, path));
            }
        }
    }
    let mut found = Vec::new();
    walk(&home.join("sessions"), 3, &mut found);
    found
}

/// The thread ID is the UUID at the end of the file name.
fn thread_of(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let stem = name.strip_prefix("rollout-")?.strip_suffix(".jsonl")?;
    let id = stem.get(stem.len().checked_sub(36)?..)?;
    id.chars()
        .all(|character| character.is_ascii_hexdigit() || character == '-')
        .then(|| id.to_string())
}

/// Applies one line of the thread index and returns the thread and its name.
pub fn name(line: &[u8]) -> Option<(String, String)> {
    let entry: Value = serde_json::from_slice(line).ok()?;
    let text = |name: &str| entry.get(name).and_then(Value::as_str);
    Some((text("id")?.to_string(), clean(text("thread_name")?, TITLE)?))
}

#[derive(Deserialize)]
struct Record<'a> {
    timestamp: Option<String>,
    #[serde(rename = "type")]
    kind: String,
    #[serde(borrow)]
    payload: Option<&'a RawValue>,
}

/// Applies one transcript line.
pub fn line(activity: &mut Activity, line: &[u8]) {
    let Ok(text) = std::str::from_utf8(line) else {
        return;
    };
    const USED: [&str; 10] = [
        "\"session_meta\"",
        "\"task_started\"",
        "\"task_complete\"",
        "\"turn_aborted\"",
        "\"user_message\"",
        "\"agent_message\"",
        "\"UserMessage\"",
        "\"AgentMessage\"",
        "\"function_call",
        "\"custom_tool_call",
    ];
    if !USED.iter().any(|used| text.contains(used)) {
        return;
    }
    let Ok(record) = serde_json::from_str::<Record>(text) else {
        return;
    };
    let Some(payload) = record.payload else {
        return;
    };
    let time = record.timestamp.as_deref().and_then(parse_time);
    if payload.get().len() > MAX_PAYLOAD {
        // Only the call ID of a large output matters.
        if let Ok(output) = serde_json::from_str::<Output>(payload.get())
            && output.kind.ends_with("_call_output")
        {
            activity.close(&output.call_id);
        }
        return;
    }
    let Ok(payload) = serde_json::from_str::<Value>(payload.get()) else {
        return;
    };
    match record.kind.as_str() {
        "event_msg" => event(activity, &payload, time),
        "response_item" => item(activity, &payload, time),
        "session_meta" => {
            activity.branch = payload
                .pointer("/git/branch")
                .and_then(Value::as_str)
                .and_then(topic);
        }
        _ => {}
    }
}

#[derive(Deserialize)]
struct Output {
    #[serde(rename = "type")]
    kind: String,
    call_id: String,
}

fn event(activity: &mut Activity, payload: &Value, time: Option<u64>) {
    let text = |name: &str| payload.get(name).and_then(Value::as_str);
    match text("type") {
        Some("task_started") => {
            activity.settle("");
            activity.enter(AgentState::Working, time);
        }
        Some("task_complete" | "turn_aborted") => {
            activity.settle("");
            activity.enter(AgentState::Idle, time);
        }
        Some("user_message") => request(activity, text("message")),
        Some("agent_message") => statement(activity, text("message")),
        Some("item_completed") => {
            let Some(item) = payload.get("item") else {
                return;
            };
            let first = item
                .get("content")
                .and_then(Value::as_array)
                .and_then(|parts| {
                    parts
                        .iter()
                        .find_map(|part| part.get("text").and_then(Value::as_str))
                });
            match item.get("type").and_then(Value::as_str) {
                Some("UserMessage") => request(activity, first),
                Some("AgentMessage") => statement(activity, first),
                _ => {}
            }
        }
        _ => {}
    }
}

fn request(activity: &mut Activity, text: Option<&str>) {
    if let Some(text) = text.and_then(|text| prose(text, REQUEST)) {
        activity.request = Some(text);
    }
}

fn statement(activity: &mut Activity, text: Option<&str>) {
    if let Some(text) = text.and_then(|text| prose(text, REQUEST)) {
        activity.statement = Some(text);
    }
}

fn item(activity: &mut Activity, payload: &Value, time: Option<u64>) {
    let text = |name: &str| payload.get(name).and_then(Value::as_str);
    let (Some(kind), Some(id)) = (text("type"), text("call_id")) else {
        return;
    };
    match kind {
        "function_call" => {
            let arguments: Value = text("arguments")
                .and_then(|text| serde_json::from_str(text).ok())
                .unwrap_or_default();
            let command = ["command", "cmd"]
                .iter()
                .find_map(|name| command_text(arguments.get(name)?));
            let purpose = ["justification", "description", "query", "url"]
                .iter()
                .find_map(|name| arguments.get(name)?.as_str());
            activity.open(
                id,
                id,
                call(text("name"), purpose, command.as_deref(), time),
            );
        }
        "custom_tool_call" => {
            let command = text("input").and_then(command_in_script);
            activity.open(id, id, call(text("name"), None, command.as_deref(), time));
        }
        "function_call_output" | "custom_tool_call_output" => activity.close(id),
        _ => {}
    }
}

fn call(
    tool: Option<&str>,
    purpose: Option<&str>,
    command: Option<&str>,
    time: Option<u64>,
) -> AgentCall {
    AgentCall {
        tool: tool.and_then(|tool| clean(tool, 80)).unwrap_or_default(),
        purpose: purpose.and_then(|text| clean(text, PURPOSE)),
        command: command.and_then(|text| clean(text, COMMAND)),
        started_ms: time,
        background: false,
    }
}

/// A command is either a text or a list of arguments. In a list, a shell comes first and its
/// script last.
fn command_text(value: &Value) -> Option<String> {
    if let Some(text) = value.as_str() {
        return Some(text.to_string());
    }
    let words: Vec<&str> = value.as_array()?.iter().filter_map(Value::as_str).collect();
    match words.as_slice() {
        [_, flag, script] if ["-lc", "-c", "-Command"].contains(flag) => Some(script.to_string()),
        [] => None,
        words => Some(words.join(" ")),
    }
}

/// Newer versions run commands from a short script such as
/// `tools.exec_command({"cmd":"cargo test"})`. The first `cmd` names the command.
fn command_in_script(script: &str) -> Option<String> {
    script.match_indices("cmd").find_map(|(at, _)| {
        let rest = script[at + 3..]
            .trim_start_matches(['"', '\''])
            .trim_start();
        let value = rest.strip_prefix(':')?.trim_start();
        match value.chars().next()? {
            '"' => serde_json::Deserializer::from_str(value)
                .into_iter::<String>()
                .next()?
                .ok(),
            quote @ ('\'' | '`') => value[1..].split(quote).next().map(str::to_string),
            _ => None,
        }
    })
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

    const STARTED: &str = r#"{"timestamp":"2026-01-01T10:00:00Z","type":"event_msg","payload":{"type":"task_started"}}"#;
    const EXEC: &str = r#"{"timestamp":"2026-01-01T10:00:05Z","type":"response_item","payload":{"type":"custom_tool_call","call_id":"c1","name":"exec","input":"const r = await tools.exec_command({\"cmd\":\"cargo test -p \\\"shop\\\"\",\"workdir\":\"/work\"});"}}"#;

    #[test]
    fn a_turn_shows_its_request_and_open_call() {
        let activity = read(&[
            STARTED,
            r#"{"type":"event_msg","payload":{"type":"item_completed","item":{"type":"UserMessage","content":[{"type":"text","text":"Speed up the search"}]}}}"#,
            r#"{"type":"event_msg","payload":{"type":"agent_message","message":"Measuring first."}}"#,
            EXEC,
        ]);
        assert_eq!(activity.request.as_deref(), Some("Speed up the search"));
        assert_eq!(activity.statement.as_deref(), Some("Measuring first."));
        assert_eq!(
            (activity.state, activity.since_ms),
            (AgentState::Working, Some(1_767_261_600_000))
        );
        let calls = activity.calls(None, false);
        assert_eq!(calls[0].command.as_deref(), Some("cargo test -p \"shop\""));
        assert_eq!(calls[0].tool, "exec");
    }

    #[test]
    fn a_thread_begins_with_its_branch() {
        let meta =
            r#"{"type":"session_meta","payload":{"id":"t","git":{"branch":"fix/slow-search"}}}"#;
        assert_eq!(
            read(&[meta, STARTED]).branch.as_deref(),
            Some("Slow search")
        );
    }

    #[test]
    fn outputs_and_the_end_of_a_turn_close_calls() {
        let output = r#"{"type":"response_item","payload":{"type":"custom_tool_call_output","call_id":"c1","output":"ok"}}"#;
        assert!(read(&[STARTED, EXEC, output]).calls(None, false).is_empty());
        let large = output.replace("\"ok\"", &format!("\"{}\"", "x".repeat(MAX_PAYLOAD)));
        assert!(read(&[STARTED, EXEC, &large]).calls(None, false).is_empty());
        for end in ["task_complete", "turn_aborted"] {
            let end = STARTED.replace("task_started", end);
            let activity = read(&[STARTED, EXEC, &end]);
            assert_eq!(activity.state, AgentState::Idle);
            assert!(activity.calls(None, false).is_empty());
        }
    }

    #[test]
    fn commands_are_found_in_all_known_forms() {
        let call = |arguments: &str| {
            let payload = serde_json::json!({
                "type": "response_item",
                "payload": {"type": "function_call", "call_id": "c", "name": "shell", "arguments": arguments},
            });
            read(&[&payload.to_string()]).calls(None, false)[0]
                .command
                .clone()
        };
        assert_eq!(
            call(r#"{"command":["bash","-lc","make all"]}"#).as_deref(),
            Some("make all")
        );
        assert_eq!(
            call(r#"{"command":["git","status"]}"#).as_deref(),
            Some("git status")
        );
        assert_eq!(call(r#"{"cmd":"ls"}"#).as_deref(), Some("ls"));
        assert_eq!(call("not json"), None);
        assert_eq!(
            command_in_script("run({cmd: 'npm test'})").as_deref(),
            Some("npm test")
        );
        assert_eq!(command_in_script("cmdlet(1); cmd"), None);
    }

    #[test]
    fn transcripts_and_names_are_found_by_thread() {
        let folder = Folder::new("codex-files");
        let thread = "0190aaaa-bbbb-7ccc-8ddd-eeeeffff0000";
        let path = folder.write(
            &format!("sessions/2026/01/01/rollout-2026-01-01T10-00-00-{thread}.jsonl"),
            "",
        );
        folder.write("sessions/2026/01/01/notes.txt", "");
        folder.write("sessions/2026/01/01/rollout-ä.jsonl", "");
        assert_eq!(transcripts(folder.path()), [(thread.to_string(), path)]);
        assert_eq!(
            name(br#"{"id":"t","thread_name":"Search","updated_at":"x"}"#),
            Some(("t".to_string(), "Search".to_string()))
        );
        assert_eq!(name(b"{}"), None);
    }
}
