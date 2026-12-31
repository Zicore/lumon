//! Collects raw samples, tracks process identities, builds process trees and identifies agents.

pub mod activity;
pub mod catalog;
#[cfg(windows)]
pub mod collector;
pub mod linux;
mod origins;
pub mod redact;
pub mod tree;

use std::path::PathBuf;

/// Current level of capture coverage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Polling only. Short-lived processes may go undetected.
    Basic,
    /// Includes kernel events.
    Full,
    /// Running with elevated privileges, but the session failed to start.
    FullFailed(String),
}

/// Directory for the current user's recordings, settings and intermediate data.
#[cfg(windows)]
pub fn data_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("monitor-app")
}

/// Directory for the current user's recordings, settings and intermediate data under
/// `$XDG_DATA_HOME` or, by default, `~/.local/share`.
#[cfg(not(windows))]
pub fn data_dir() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local").join("share"))
        })
        .unwrap_or_else(std::env::temp_dir)
        .join("monitor-app")
}
