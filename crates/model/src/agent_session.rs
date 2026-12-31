//! Agent sessions recognized from the environment a process inherited.
//!
//! The same environment holds credentials. [`Inherited::from_environment`] keeps nothing but the
//! session ID, and only if the value looks like one.

/// Environment variables coding agents set for the programs they start, with the agent's name.
const VARIABLES: [(&str, &str); 2] = [
    ("CLAUDE_CODE_SESSION_ID", "claude"),
    ("CODEX_THREAD_ID", "codex"),
];
/// Session IDs are UUIDs today. Allow other short identifiers but no arbitrary text.
const ID_LENGTH: std::ops::RangeInclusive<usize> = 8..=64;
/// MSYS and Cygwin programs pass their children the real environment privately. Windows then sees
/// about five variables such as `PATH` and `SYSTEMROOT`, whereas even services have dozens.
const PARTIAL_VARIABLES: usize = 8;

/// One session of a coding agent.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AgentSession {
    /// Agent name such as `claude`.
    pub agent: String,
    pub id: String,
}

impl AgentSession {
    /// Name for a session whose agent process is unknown, e.g. `claude · 1a2b3c4d`.
    pub fn label(&self) -> String {
        let short: String = self.id.chars().take(8).collect();
        format!("{} · {short}", self.agent)
    }
}

/// What a process's environment says about the agent that started it, directly or through other
/// programs. An agent carries only the session it was itself started from, not its own.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Inherited {
    /// At most one session per agent. An agent started by another agent passes on both.
    pub sessions: Vec<AgentSession>,
    /// The visible environment is incomplete, so a missing session proves nothing.
    pub partial: bool,
}

impl Inherited {
    /// Reads an environment block of NUL-separated `NAME=value` entries in UTF-16 or bytes.
    pub fn from_environment<T: Copy + Into<u32>>(block: &[T]) -> Self {
        let mut sessions = Vec::new();
        let mut variables = 0;
        for entry in block.split(|unit| (*unit).into() == 0) {
            if entry.is_empty() {
                continue;
            }
            variables += 1;
            for (name, agent) in VARIABLES {
                if let Some(id) = value_of(entry, name).and_then(session_id) {
                    sessions.push(AgentSession {
                        agent: agent.to_string(),
                        id,
                    });
                }
            }
        }
        Self {
            partial: sessions.is_empty() && (1..PARTIAL_VARIABLES).contains(&variables),
            sessions,
        }
    }
}

fn value_of<'a, T: Copy + Into<u32>>(entry: &'a [T], name: &str) -> Option<&'a [T]> {
    let (head, rest) = entry.split_at_checked(name.len())?;
    let (separator, value) = rest.split_first()?;
    let matches = head
        .iter()
        .zip(name.bytes())
        .all(|(unit, byte)| (*unit).into() == u32::from(byte));
    (matches && (*separator).into() == u32::from(b'=')).then_some(value)
}

fn session_id<T: Copy + Into<u32>>(value: &[T]) -> Option<String> {
    if !ID_LENGTH.contains(&value.len()) {
        return None;
    }
    value
        .iter()
        .map(|unit| {
            char::from_u32((*unit).into())
                .filter(|character| character.is_ascii_alphanumeric() || "-_".contains(*character))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "11111111-2222-4333-8444-555555555555";

    #[test]
    fn keeps_the_session_and_nothing_else_from_the_environment() {
        let text = format!(
            "PATH=/bin\0CLAUDE_CODE_MESSAGING_TOKEN=secret-value\0CLAUDE_CODE_SESSION_ID={ID}\0\
             CLAUDE_CODE_SESSION_ID_OLD=another-value\0CODEX_THREAD_ID=thread_42\0\0"
        );
        let expected = Inherited {
            sessions: vec![
                AgentSession {
                    agent: "claude".to_string(),
                    id: ID.to_string(),
                },
                AgentSession {
                    agent: "codex".to_string(),
                    id: "thread_42".to_string(),
                },
            ],
            partial: false,
        };
        assert_eq!(Inherited::from_environment(text.as_bytes()), expected);
        let wide: Vec<u16> = text.encode_utf16().collect();
        assert_eq!(Inherited::from_environment(&wide), expected);
        assert_eq!(expected.sessions[0].label(), "claude · 11111111");
    }

    #[test]
    fn refuses_values_that_are_not_session_ids() {
        for value in [
            "",
            "short",
            "with space inside",
            "a=b;c=d;e",
            &"x".repeat(65),
        ] {
            let text = format!("CLAUDE_CODE_SESSION_ID={value}\0");
            assert!(
                Inherited::from_environment(text.as_bytes())
                    .sessions
                    .is_empty(),
                "{value}"
            );
        }
    }

    #[test]
    fn a_nearly_empty_environment_is_incomplete() {
        assert!(Inherited::from_environment(b"PATH=/bin\0TERM=x\0").partial);
        let full: String = (0..20).map(|index| format!("NAME{index}=x\0")).collect();
        assert!(!Inherited::from_environment(full.as_bytes()).partial);
        // An unreadable or empty block says nothing at all.
        assert!(!Inherited::from_environment::<u8>(&[]).partial);
    }
}
