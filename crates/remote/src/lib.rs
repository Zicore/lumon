//! Remote computers (ADR 0005 §3 and §4).
//!
//! - [`identity`] and [`keystore`] manage local keys, pins and protected storage.
//! - [`tls`] provides TLS 1.3 with mutual authentication via pinned keys and disables session
//!   resumption.
//! - [`channel`] enforces message size limits and I/O deadlines.
//! - [`invitation`] and [`devices`] handle invitations, pending devices, approval, revocation and
//!   expiry.
//! - [`hub`] accepts connections in the remote extension on the host computer.
//! - [`uplink`] connects the runner to the hub.
//!
//! The transport uses blocking `std::net` calls and one thread per connection for up to eight
//! computers. TLS authenticates the device. It cannot verify the accuracy of its readings.

pub mod channel;
pub mod devices;
pub mod hub;
pub mod identity;
pub mod invitation;
pub mod keystore;
pub mod tls;
pub mod uplink;
