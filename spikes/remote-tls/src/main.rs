//! Measure key generation, both handshakes and single-connection throughput on localhost.
//! Run `cargo test -p spike-remote-tls` for the security tests.

use std::sync::Arc;
use std::time::Instant;

use spike_remote_tls::identity::Identity;
use spike_remote_tls::net::{connect, receive, send, serve_once};
use spike_remote_tls::{variant_a, variant_b};

const HANDSHAKES: u32 = 50;

fn main() {
    let begin = Instant::now();
    let hub = Arc::new(Identity::self_signed(&["localhost"]));
    let device = Identity::self_signed(&["runner"]);
    println!("Two key pairs and certificates: {:?}", begin.elapsed());

    let clients = Arc::new(variant_b::PinnedClients::new(&spike_remote_tls::provider()));
    clients.allow(device.pin());
    let client = variant_b::runner_config(hub.pin(), Some(&device));
    let begin = Instant::now();
    for _ in 0..HANDSHAKES {
        let (address, server) = serve_once(variant_b::hub_config(&hub, clients.clone()), receive);
        let mut stream = connect(address, "localhost", client.clone()).expect("connection");
        send(&mut stream, b"x").expect("send");
        server.join().unwrap().expect("Hub");
    }
    println!(
        "Variant B: {:?} per full mTLS handshake",
        begin.elapsed() / HANDSHAKES
    );

    let authority = variant_a::Authority::new();
    let server_identity = Arc::new(authority.issue_server(&["localhost"]));
    let (key, csr) = variant_a::device_request();
    let cert = authority
        .issue_device(&csr, "source-7", 7)
        .expect("device certificate");
    let devices = Arc::new(variant_a::DeviceCheck::new(&authority));
    let client = variant_a::runner_config(authority.root(), Some((cert, &key)));
    let begin = Instant::now();
    for _ in 0..HANDSHAKES {
        let (address, server) = serve_once(
            variant_a::hub_config(&server_identity, devices.clone()),
            receive,
        );
        let mut stream = connect(address, "localhost", client.clone()).expect("connection");
        send(&mut stream, b"x").expect("send");
        server.join().unwrap().expect("Hub");
    }
    println!(
        "Variant A: {:?} per full mTLS handshake",
        begin.elapsed() / HANDSHAKES
    );

    // Send 1,000 messages over one connection. Each 16 KiB message approximates a sample of 500 processes.
    let message = vec![7u8; 16 * 1024];
    let (address, server) = serve_once(variant_b::hub_config(&hub, clients.clone()), |stream| {
        let mut total = 0usize;
        for _ in 0..1000 {
            total += receive(stream)?.len();
        }
        Ok(total)
    });
    let client = variant_b::runner_config(hub.pin(), Some(&device));
    let mut stream = connect(address, "localhost", client).expect("connection");
    let begin = Instant::now();
    for _ in 0..1000 {
        send(&mut stream, &message).expect("send");
    }
    let (_, total) = server.join().unwrap().expect("Hub");
    let elapsed = begin.elapsed();
    println!(
        "Throughput: {} MiB in {elapsed:?} ({:.0} MiB/s)",
        total / (1024 * 1024),
        total as f64 / (1024.0 * 1024.0) / elapsed.as_secs_f64()
    );
}
