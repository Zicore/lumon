//! Capture stream messages use `length (u32, LE) | postcard` framing.
//!
//! Only processes running the same build on the same host can share this stream. Readers reject
//! incompatible greetings to avoid misinterpreting data. Network traffic uses a separate protocol
//! (ADR 0005, R7).

use mon_model::{Frame, ProcKey, ProcMeta, ProcUsage};
use serde::{Deserialize, Serialize};

/// Increment for every change to the message format.
pub const PROTOCOL: u16 = 2;
/// Maximum message size. The baseline with the diagnostic window fits well within this limit.
pub const MAX_MESSAGE: usize = 32 * 1024 * 1024;

/// Build ID. `cargo xtask build` uses the commit and adds a timestamp for uncommitted changes.
/// Direct Cargo builds and tests use `dev-<version>` and are never distributed.
pub fn build_id() -> &'static str {
    match option_env!("MON_BUILD_ID") {
        Some(id) => id,
        None => concat!("dev-", env!("CARGO_PKG_VERSION")),
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum CaptureMode {
    Basic,
    Full,
    FullFailed(String),
}

/// Collector status sent with the baseline and every tick.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Status {
    pub mode: Option<CaptureMode>,
    pub elevated: bool,
    pub error: Option<String>,
    pub recorder_error: Option<String>,
    pub tick_ms: f32,
}

/// First message. Its layout stays stable across versions so readers can detect incompatibilities.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub protocol: u16,
    pub build: String,
    /// Unique to each capture run. A new stream resets all reader state.
    pub stream: u64,
    pub pid: u32,
    pub session: u32,
}

impl Hello {
    pub fn compatible(&self) -> bool {
        self.protocol == PROTOCOL && self.build == build_id()
    }
}

/// A reader's initial baseline or a subsequent tick.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Update {
    /// The baseline gives the current sequence number. Each tick advances it, even without a frame.
    pub seq: u64,
    /// Process metadata the reader hasn't received yet.
    pub metas: Vec<ProcMeta>,
    /// A baseline carries the current diagnostic window, which may be empty. A sampling tick
    /// carries one frame. A status-only tick carries none and retains the last live list and usage.
    pub frames: Vec<Frame>,
    pub live: Vec<ProcKey>,
    /// Latest usage for all live processes, including inactive ones.
    pub usage: Vec<(ProcKey, ProcUsage)>,
    pub status: Status,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Message {
    Hello(Hello),
    Baseline(Update),
    Tick(Update),
}

/// Length-prefixed message.
pub fn encode(message: &Message) -> Vec<u8> {
    let body = postcard::to_allocvec(message).unwrap_or_default();
    let mut bytes = Vec::with_capacity(body.len() + 4);
    bytes.extend_from_slice(&(body.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&body);
    bytes
}

/// Message length from the prefix, if valid.
pub fn body_length(prefix: [u8; 4]) -> Option<usize> {
    let length = u32::from_le_bytes(prefix) as usize;
    (length <= MAX_MESSAGE).then_some(length)
}

pub fn decode(body: &[u8]) -> Option<Message> {
    postcard::from_bytes(body).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Update {
        let key = ProcKey {
            pid: 42,
            start_time: 7,
        };
        Update {
            seq: 3,
            metas: vec![ProcMeta {
                key,
                parent: None,
                parent_pid: 1,
                name: "demo.exe".to_string(),
                session: 1,
                command: Some("demo.exe --flag".to_string()),
                directory: None,
                inherited: Default::default(),
            }],
            frames: vec![Frame {
                time_ms: 1_000,
                interval_s: 1.0,
                usage: vec![(
                    key,
                    ProcUsage {
                        cpu_percent: 12.345,
                        private_working_set: 123_456_789,
                        ..ProcUsage::default()
                    },
                )],
                ..Frame::default()
            }],
            live: vec![key],
            usage: vec![(key, ProcUsage::default())],
            status: Status {
                mode: Some(CaptureMode::FullFailed("denied".to_string())),
                elevated: true,
                error: None,
                recorder_error: Some("disk full".to_string()),
                tick_ms: 4.5,
            },
        }
    }

    #[test]
    fn messages_round_trip_without_loss() {
        for message in [
            Message::Hello(Hello {
                protocol: PROTOCOL,
                build: build_id().to_string(),
                stream: 99,
                pid: 4,
                session: 1,
            }),
            Message::Baseline(sample()),
            Message::Tick(sample()),
        ] {
            let bytes = encode(&message);
            let length = body_length(bytes[..4].try_into().unwrap()).unwrap();
            assert_eq!(length, bytes.len() - 4);
            assert_eq!(decode(&bytes[4..]), Some(message));
        }
    }

    #[test]
    fn oversized_and_garbled_messages_are_rejected() {
        assert_eq!(body_length(((MAX_MESSAGE + 1) as u32).to_le_bytes()), None);
        assert_eq!(decode(&[0xFF, 0xFF, 0xFF, 0xFF, 0xFF]), None);
        let bytes = encode(&Message::Tick(sample()));
        assert_eq!(decode(&bytes[4..bytes.len() / 2]), None);
    }

    #[test]
    fn another_build_is_not_compatible() {
        let mut hello = Hello {
            protocol: PROTOCOL,
            build: build_id().to_string(),
            stream: 1,
            pid: 1,
            session: 1,
        };
        assert!(hello.compatible());
        hello.build.push_str("-other");
        assert!(!hello.compatible());
        hello.build = build_id().to_string();
        hello.protocol += 1;
        assert!(!hello.compatible());
    }
}
