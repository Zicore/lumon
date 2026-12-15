//! Shares capture between processes on the same Windows host.
//!
//! Only the process holding `owner::CaptureOwnership` collects samples. It publishes each tick
//! over a named pipe via `pipe::Publisher`. The app and other readers subscribe via
//! `pipe::Follower`. See ADR 0005, R1.

pub mod wire;

#[cfg(windows)]
pub mod owner;
#[cfg(windows)]
pub mod pipe;
#[cfg(windows)]
mod win;

/// Session in which the process runs.
#[cfg(windows)]
pub fn session_of(pid: u32) -> u32 {
    win::session_of(pid)
}

/// Kernel object names. Tests use separate names to avoid collisions with live capture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Names {
    /// Only the mutex owner may capture. The mutex is machine-wide because ETW session names are
    /// too.
    pub capture: String,
    /// Event requesting that the owner relinquish capture.
    pub handover: String,
    pub pipe: String,
}

impl Names {
    pub fn production() -> Self {
        Self {
            capture: r"Global\monitor-app-capture".to_string(),
            handover: r"Global\monitor-app-capture-handover".to_string(),
            pipe: r"\\.\pipe\monitor-app-capture".to_string(),
        }
    }

    /// Names for cross-process tests, e.g. between builds. Unlike [`Names::for_test`], these omit
    /// the PID so both processes can find each other.
    pub fn tagged(tag: &str) -> Self {
        Self {
            capture: format!(r"Local\monitor-app-check-{tag}-capture"),
            handover: format!(r"Local\monitor-app-check-{tag}-handover"),
            pipe: format!(r"\\.\pipe\monitor-app-check-{tag}"),
        }
    }

    pub fn for_test(tag: &str) -> Self {
        let unique = format!("{tag}-{}", std::process::id());
        Self {
            capture: format!(r"Local\monitor-app-test-{unique}-capture"),
            handover: format!(r"Local\monitor-app-test-{unique}-handover"),
            pipe: format!(r"\\.\pipe\monitor-app-test-{unique}"),
        }
    }
}
