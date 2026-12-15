//! Linux runner data sources include `/proc` and PSI.
//!
//! The parsers, conversions and readers are platform independent so tests can run on Windows with
//! synthetic fixtures. Only system constants require a running Linux system. See ADR 0005 §5.

pub mod autostart;
#[cfg(target_os = "linux")]
pub mod cpu_detail;
pub mod gpu;
#[cfg(target_os = "linux")]
pub mod host;
pub mod procfs;
pub mod reader;
pub mod sensors;
pub mod snapshot;
