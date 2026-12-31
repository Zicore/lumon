//! What one session is working on, collected from the lines of its transcript.

use mon_plugin::protocol::{AgentCall, AgentState};

pub const TITLE: usize = 120;
pub const REQUEST: usize = 300;
pub const PURPOSE: usize = 160;
pub const COMMAND: usize = 400;
/// Open calls remembered per session. Results of the oldest are most likely missing.
const REMEMBERED: usize = 64;

#[derive(Debug, Default)]
pub struct Activity {
    pub title: Option<String>,
    /// What the Git branch says about the work, for sessions without a title.
    pub branch: Option<String>,
    pub request: Option<String>,
    pub statement: Option<String>,
    pub state: AgentState,
    pub since_ms: Option<u64>,
    calls: Vec<OpenCall>,
}

#[derive(Debug)]
struct OpenCall {
    id: String,
    /// Message containing the call. An agent can request several calls in one message.
    message: String,
    /// Background task that continues after the call returned.
    task: Option<String>,
    call: AgentCall,
}

impl Activity {
    pub fn enter(&mut self, state: AgentState, time: Option<u64>) {
        if self.state != state {
            self.state = state;
            self.since_ms = time;
        }
    }

    pub fn open(&mut self, id: &str, message: &str, call: AgentCall) {
        self.close(id);
        if self.calls.len() >= REMEMBERED {
            self.calls.remove(0);
        }
        self.calls.push(OpenCall {
            id: id.to_string(),
            message: message.to_string(),
            task: None,
            call,
        });
    }

    pub fn close(&mut self, id: &str) {
        self.calls.retain(|open| open.id != id);
    }

    /// The call returned, but its work goes on as a background task.
    pub fn detach(&mut self, id: &str, task: &str) {
        if let Some(open) = self.calls.iter_mut().find(|open| open.id == id) {
            open.task = Some(task.to_string());
            open.call.background = true;
        }
    }

    pub fn close_task(&mut self, task: &str) {
        self.calls.retain(|open| open.task.as_deref() != Some(task));
    }

    /// The agent writes its next message only after all earlier calls returned. This closes calls
    /// whose results were skipped.
    pub fn settle(&mut self, message: &str) {
        self.calls
            .retain(|open| open.task.is_some() || open.message == message);
    }

    /// Calls still in progress, oldest first, without those from before the agent `started`.
    pub fn calls(&self, started: Option<u64>, idle: bool) -> Vec<AgentCall> {
        self.calls
            .iter()
            .filter(|open| !idle || open.task.is_some())
            .filter(|open| match (open.call.started_ms, started) {
                (Some(call), Some(started)) => call >= started,
                _ => true,
            })
            .map(|open| open.call.clone())
            .collect()
    }
}
