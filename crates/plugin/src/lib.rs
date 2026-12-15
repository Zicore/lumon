//! Out-of-process extensions (ADR 0005 §1).
//!
//! - [`manifest`] checks extension metadata and requested capabilities before launch.
//! - [`package`] identifies the only packages that can run with this release.
//! - [`protocol`] defines size-limited messages over the extension's standard input and output.
//!   Only the child inherits the pipes, so no local endpoint is exposed.
//! - [`host`] manages the extension in a Windows Job Object or a Linux process group with a
//!   seccomp filter so it exits with the app. It verifies the handshake, checks heartbeats and
//!   limits restarts.
//!
//! Separate processes isolate failures. They provide no security sandbox against programs with
//! the same privileges.

pub mod manifest;
pub mod package;
pub mod protocol;

#[cfg(any(windows, target_os = "linux"))]
pub mod host;
