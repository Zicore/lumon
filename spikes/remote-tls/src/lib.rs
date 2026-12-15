//! Experiment for ADR 0005 section 3. Connect a runner to a hub over TCP.
//!
//! Both variants use TLS 1.3 with mutual authentication through `rustls` and `ring`.
//! They disable 0-RTT and session resumption.
//!
//! - In variant A, the hub runs a local CA that issues server and device certificates.
//! - In variant B, both peers use self-signed certificates. Custom verifiers check
//!   the SHA-256 pin of the public key and the handshake signature.
//!
//! Invitations use single-use, time-limited 256-bit tokens. The hub stores only
//! the hash. The runner verifies the hub before sending the token.
//!
//! Blocking `std::net` calls keep the focus on authentication.

pub mod bootstrap;
pub mod identity;
pub mod net;
pub mod variant_a;
pub mod variant_b;
pub mod wire;

use std::sync::Arc;

use rustls::crypto::CryptoProvider;

/// Both peers use `ring`, which builds on Windows (MSVC) and Linux without
/// additional tools such as CMake or NASM.
pub fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// Allow only TLS 1.3.
pub const VERSIONS: &[&rustls::SupportedProtocolVersion] = &[&rustls::version::TLS13];

/// Disable resumption and 0-RTT so every connection follows the same authentication and revocation path.
pub fn harden_server(config: &mut rustls::ServerConfig) {
    config.session_storage = Arc::new(rustls::server::NoServerSessionStorage {});
    config.send_tls13_tickets = 0;
    config.max_early_data_size = 0;
    config.ticketer = Arc::new(NoTickets);
}

pub fn harden_client(config: &mut rustls::ClientConfig) {
    config.resumption = rustls::client::Resumption::disabled();
    config.enable_early_data = false;
}

#[derive(Debug)]
struct NoTickets;

impl rustls::server::ProducesTickets for NoTickets {
    fn enabled(&self) -> bool {
        false
    }

    fn lifetime(&self) -> u32 {
        0
    }

    fn encrypt(&self, _: &[u8]) -> Option<Vec<u8>> {
        None
    }

    fn decrypt(&self, _: &[u8]) -> Option<Vec<u8>> {
        None
    }
}
