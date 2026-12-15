//! Test invitations, normal operation, revocation and expected failures over real
//! TCP connections on localhost.

use std::sync::Arc;
use std::time::Instant;

use spike_remote_tls::bootstrap::{Invitations, Token};
use spike_remote_tls::identity::{Identity, Pin};
use spike_remote_tls::net::{Served, connect, receive, send, serve_once};
use spike_remote_tls::{variant_a, variant_b};

const NAME: &str = "localhost";

/// In TLS 1.3 the client may learn of certificate rejection only after the handshake,
/// when it receives the first server alert. The connection must fail by the first
/// exchange of application data.
fn refused(connected: std::io::Result<spike_remote_tls::net::ClientStream>) -> bool {
    match connected {
        Err(_) => true,
        Ok(mut stream) => send(&mut stream, b"snapshot")
            .and_then(|()| receive(&mut stream))
            .is_err(),
    }
}

/// Simulate an untrusted client that pairs a certificate with an arbitrary key
/// without the usual rustls consistency check.
#[derive(Debug)]
struct Forged(Arc<rustls::sign::CertifiedKey>);

impl rustls::client::ResolvesClientCert for Forged {
    fn resolve(
        &self,
        _: &[&[u8]],
        _: &[rustls::SignatureScheme],
    ) -> Option<Arc<rustls::sign::CertifiedKey>> {
        Some(self.0.clone())
    }

    fn has_certs(&self) -> bool {
        true
    }
}

fn token_bytes(token: &Token) -> Vec<u8> {
    token.0.to_vec()
}

fn token_from(bytes: &[u8]) -> Option<Token> {
    Some(Token(bytes.get(..32)?.try_into().ok()?))
}

// Variant B — public key pins

struct HubB {
    identity: Arc<Identity>,
    devices: Arc<variant_b::PinnedClients>,
    invitations: Arc<Invitations>,
}

impl HubB {
    fn new() -> Self {
        Self {
            identity: Arc::new(Identity::self_signed(&[NAME])),
            devices: Arc::new(variant_b::PinnedClients::new(&spike_remote_tls::provider())),
            invitations: Arc::new(Invitations::default()),
        }
    }

    /// Redeem an invitation with a token and device pin. The hub returns the assigned source.
    fn serve_bootstrap(&self) -> (std::net::SocketAddr, Served<bool>) {
        let devices = self.devices.clone();
        let invitations = self.invitations.clone();
        serve_once(
            variant_b::hub_bootstrap_config(&self.identity),
            move |stream| {
                let request = receive(stream)?;
                let (Some(token), Ok(pin)) = (
                    token_from(&request),
                    <[u8; 32]>::try_from(&request[32.min(request.len())..]),
                ) else {
                    return Ok(false);
                };
                let admitted = invitations
                    .redeem(&token, Instant::now(), || devices.allow(Pin(pin)))
                    .is_ok();
                send(stream, if admitted { b"source-7" } else { b"refused" })?;
                Ok(admitted)
            },
        )
    }

    fn serve(&self) -> (std::net::SocketAddr, Served<Vec<u8>>) {
        serve_once(
            variant_b::hub_config(&self.identity, self.devices.clone()),
            receive,
        )
    }
}

fn redeem_b(
    hub: &HubB,
    hub_pin: Pin,
    token: &Token,
    device: &Identity,
) -> std::io::Result<Vec<u8>> {
    let (address, server) = hub.serve_bootstrap();
    let result =
        connect(address, NAME, variant_b::runner_config(hub_pin, None)).and_then(|mut stream| {
            let mut request = token_bytes(token);
            request.extend_from_slice(&device.pin().0);
            send(&mut stream, &request)?;
            receive(&mut stream)
        });
    let _ = server.join();
    result
}

#[test]
fn b_invitation_then_mutual_tls_identifies_the_device() {
    let hub = HubB::new();
    let token = hub.invitations.create(Instant::now());
    let device = Identity::self_signed(&["runner"]);
    assert_eq!(
        redeem_b(&hub, hub.identity.pin(), &token, &device).unwrap(),
        b"source-7"
    );

    let (address, server) = hub.serve();
    let mut stream = connect(
        address,
        NAME,
        variant_b::runner_config(hub.identity.pin(), Some(&device)),
    )
    .unwrap();
    send(&mut stream, b"snapshot").unwrap();
    let (seen, message) = server.join().unwrap().unwrap();
    assert_eq!(
        seen,
        Some(device.pin()),
        "the hub recognizes the device by its key"
    );
    assert_eq!(message, b"snapshot");
    assert_eq!(
        stream.conn.handshake_kind(),
        Some(rustls::HandshakeKind::Full)
    );
}

#[test]
fn b_a_wrong_hub_never_sees_the_token() {
    let hub = HubB::new();
    let impostor = HubB::new();
    let token = hub.invitations.create(Instant::now());
    let device = Identity::self_signed(&["runner"]);
    // The runner expects the real hub pin but reaches a different hub.
    let (address, server) = impostor.serve_bootstrap();
    let connected = connect(
        address,
        NAME,
        variant_b::runner_config(hub.identity.pin(), None),
    );
    assert!(connected.is_err(), "the handshake must fail before sending");
    assert!(
        server.join().unwrap().is_err(),
        "the wrong hub must receive nothing"
    );
    // The token should still work at the real hub.
    assert_eq!(
        redeem_b(&hub, hub.identity.pin(), &token, &device).unwrap(),
        b"source-7"
    );
}

#[test]
fn b_tokens_are_single_use_and_unknown_devices_are_refused() {
    let hub = HubB::new();
    let token = hub.invitations.create(Instant::now());
    let first = Identity::self_signed(&["runner"]);
    let second = Identity::self_signed(&["runner"]);
    assert_eq!(
        redeem_b(&hub, hub.identity.pin(), &token, &first).unwrap(),
        b"source-7"
    );
    assert_eq!(
        redeem_b(&hub, hub.identity.pin(), &token, &second).unwrap(),
        b"refused"
    );

    // Reject a device that never received an invitation.
    let (address, server) = hub.serve();
    let connected = connect(
        address,
        NAME,
        variant_b::runner_config(hub.identity.pin(), Some(&second)),
    );
    assert!(refused(connected));
    assert!(server.join().unwrap().is_err());
}

#[test]
fn b_the_pin_alone_is_not_enough_without_the_key() {
    let hub = HubB::new();
    let token = hub.invitations.create(Instant::now());
    let device = Identity::self_signed(&["runner"]);
    redeem_b(&hub, hub.identity.pin(), &token, &device).unwrap();
    // A copy of the certificate with a different private key must fail signature verification.
    let provider = spike_remote_tls::provider();
    let other = Identity::self_signed(&["runner"]);
    let signing = provider
        .key_provider
        .load_private_key(other.private_key())
        .unwrap();
    let forged = rustls::sign::CertifiedKey::new(vec![device.cert.clone()], signing);
    let mut config = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(spike_remote_tls::VERSIONS)
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(variant_b::PinnedServer::new(
            hub.identity.pin(),
            &provider,
        )))
        .with_client_cert_resolver(Arc::new(Forged(Arc::new(forged))));
    spike_remote_tls::harden_client(&mut config);
    let (address, server) = hub.serve();
    assert!(refused(connect(address, NAME, Arc::new(config))));
    let error = server.join().unwrap().unwrap_err().to_string();
    assert!(
        error.contains("BadSignature"),
        "pin matched but signature verification failed: {error}"
    );
}

#[test]
fn b_revocation_takes_effect_on_the_next_connection() {
    let hub = HubB::new();
    let token = hub.invitations.create(Instant::now());
    let device = Identity::self_signed(&["runner"]);
    redeem_b(&hub, hub.identity.pin(), &token, &device).unwrap();
    hub.devices.revoke(&device.pin());
    let (address, server) = hub.serve();
    assert!(refused(connect(
        address,
        NAME,
        variant_b::runner_config(hub.identity.pin(), Some(&device))
    )));
    assert!(server.join().unwrap().is_err());
}

#[test]
fn b_every_connection_is_a_full_handshake() {
    let hub = HubB::new();
    let token = hub.invitations.create(Instant::now());
    let device = Identity::self_signed(&["runner"]);
    redeem_b(&hub, hub.identity.pin(), &token, &device).unwrap();
    // Reuse the client configuration. With resumption disabled, both handshakes must be full.
    let config = variant_b::runner_config(hub.identity.pin(), Some(&device));
    for _ in 0..2 {
        let (address, server) = hub.serve();
        let mut stream = connect(address, NAME, config.clone()).unwrap();
        send(&mut stream, b"x").unwrap();
        server.join().unwrap().unwrap();
        assert_eq!(
            stream.conn.handshake_kind(),
            Some(rustls::HandshakeKind::Full)
        );
    }
}

// Variant A — local CA

struct HubA {
    authority: Arc<variant_a::Authority>,
    server: Arc<Identity>,
    devices: Arc<variant_a::DeviceCheck>,
    invitations: Arc<Invitations>,
}

impl HubA {
    fn new() -> Self {
        let authority = variant_a::Authority::new();
        let server = authority.issue_server(&[NAME]);
        let devices = variant_a::DeviceCheck::new(&authority);
        Self {
            authority: Arc::new(authority),
            server: Arc::new(server),
            devices: Arc::new(devices),
            invitations: Arc::new(Invitations::default()),
        }
    }

    /// Redeem an invitation with the token and signing request. The hub returns a device certificate.
    fn serve_bootstrap(&self, days: i64) -> (std::net::SocketAddr, Served<()>) {
        let authority = self.authority.clone();
        let invitations = self.invitations.clone();
        serve_once(
            variant_a::hub_bootstrap_config(&self.server),
            move |stream| {
                let request = receive(stream)?;
                let issued = token_from(&request).and_then(|token| {
                    invitations
                        .redeem(&token, Instant::now(), || {
                            authority.issue_device(&request[32..], "source-7", days)
                        })
                        .ok()?
                        .ok()
                });
                send(
                    stream,
                    issued.as_ref().map_or(&b""[..], |cert| cert.as_ref()),
                )
            },
        )
    }

    fn serve(&self) -> (std::net::SocketAddr, Served<Vec<u8>>) {
        serve_once(
            variant_a::hub_config(&self.server, self.devices.clone()),
            receive,
        )
    }
}

fn enroll_a(hub: &HubA, days: i64) -> (rcgen::KeyPair, rustls::pki_types::CertificateDer<'static>) {
    let token = hub.invitations.create(Instant::now());
    let (key, csr) = variant_a::device_request();
    let (address, server) = hub.serve_bootstrap(days);
    let mut stream = connect(
        address,
        NAME,
        variant_a::runner_config(hub.authority.root(), None),
    )
    .unwrap();
    let mut request = token_bytes(&token);
    request.extend_from_slice(&csr);
    send(&mut stream, &request).unwrap();
    let cert = receive(&mut stream).unwrap();
    server.join().unwrap().unwrap();
    assert!(!cert.is_empty(), "certificate issued");
    (key, cert.into())
}

#[test]
fn a_invitation_issues_a_device_certificate_for_mutual_tls() {
    let hub = HubA::new();
    let (key, cert) = enroll_a(&hub, 7);
    let (address, server) = hub.serve();
    let mut stream = connect(
        address,
        NAME,
        variant_a::runner_config(hub.authority.root(), Some((cert.clone(), &key))),
    )
    .unwrap();
    send(&mut stream, b"snapshot").unwrap();
    let (seen, message) = server.join().unwrap().unwrap();
    assert_eq!(seen, Pin::of_cert(&cert));
    assert_eq!(message, b"snapshot");
}

#[test]
fn a_wrong_authority_or_name_is_refused_before_anything_is_sent() {
    let hub = HubA::new();
    let other = variant_a::Authority::new();
    let (address, server) = hub.serve_bootstrap(7);
    assert!(connect(address, NAME, variant_a::runner_config(other.root(), None)).is_err());
    assert!(server.join().unwrap().is_err());
    // The CA is correct, but the certificate does not cover this name.
    let (address, server) = hub.serve_bootstrap(7);
    assert!(
        connect(
            address,
            "hub.example",
            variant_a::runner_config(hub.authority.root(), None)
        )
        .is_err()
    );
    assert!(server.join().unwrap().is_err());
}

#[test]
fn a_revoked_or_expired_device_is_refused() {
    let hub = HubA::new();
    let (key, cert) = enroll_a(&hub, 7);
    hub.devices.revoke(Pin::of_cert(&cert).unwrap());
    let (address, server) = hub.serve();
    assert!(refused(connect(
        address,
        NAME,
        variant_a::runner_config(hub.authority.root(), Some((cert, &key)))
    )));
    let error = server.join().unwrap().unwrap_err().to_string();
    assert!(error.contains("Revoked"), "{error}");

    // Use a certificate that expired yesterday so the test need not wait for time to pass.
    let (key, cert) = enroll_a(&hub, -1);
    let (address, server) = hub.serve();
    assert!(refused(connect(
        address,
        NAME,
        variant_a::runner_config(hub.authority.root(), Some((cert, &key)))
    )));
    let error = server.join().unwrap().unwrap_err().to_string();
    assert!(error.contains("expired"), "{error}");
}

#[test]
fn a_bad_request_uses_up_its_token_but_spoils_no_other_invitation() {
    let hub = HubA::new();
    let spoiled = hub.invitations.create(Instant::now());
    let (address, server) = hub.serve_bootstrap(7);
    let mut stream = connect(
        address,
        NAME,
        variant_a::runner_config(hub.authority.root(), None),
    )
    .unwrap();
    let mut request = token_bytes(&spoiled);
    request.extend_from_slice(b"bad csr");
    send(&mut stream, &request).unwrap();
    assert!(
        receive(&mut stream).unwrap().is_empty(),
        "no certificate issued"
    );
    server.join().unwrap().unwrap();
    // A different invitation should still work.
    let (key, cert) = enroll_a(&hub, 7);
    let (address, server) = hub.serve();
    let mut stream = connect(
        address,
        NAME,
        variant_a::runner_config(hub.authority.root(), Some((cert, &key))),
    )
    .unwrap();
    send(&mut stream, b"snapshot").unwrap();
    assert_eq!(server.join().unwrap().unwrap().1, b"snapshot");
}
