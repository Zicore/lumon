//! Length-prefixed Protobuf messages over TLS with a fixed deadline per operation.
//!
//! The channel drives TLS I/O directly. Both `complete_io` and `StreamOwned` keep reading
//! incomplete records and reset the socket timeout with each read. A peer sending a byte every
//! few hundred milliseconds could keep a connection open indefinitely. Here each socket call gets
//! only the time remaining until the operation's absolute deadline.
//!
//! Buffer reads to preserve partial messages across timeouts. An invalid length closes the
//! connection before any payload allocation.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::ops::DerefMut;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustls::{ClientConnection, ConnectionCommon, ServerConnection, SideData};

/// Time limit for connection setup and the handshake.
pub const HANDSHAKE: Duration = Duration::from_secs(5);
/// A write that stalls this long closes the connection.
pub const WRITE: Duration = Duration::from_secs(10);

pub struct Channel<C> {
    connection: C,
    /// Use one handle for all I/O because Windows applies timeouts per handle.
    socket: TcpStream,
    /// Second handle for closing the connection from another thread.
    closer: TcpStream,
    inbox: Vec<u8>,
}

pub type HubChannel = Channel<ServerConnection>;
pub type RunnerChannel = Channel<ClientConnection>;

fn tls_error(error: rustls::Error) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, error)
}

fn timed_out(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, what.to_string())
}

/// Time remaining, rounded up to at least one millisecond, or `None` after the deadline.
fn remaining(deadline: Instant) -> Option<Duration> {
    let left = deadline.saturating_duration_since(Instant::now());
    (!left.is_zero()).then(|| left.max(Duration::from_millis(1)))
}

fn is_timeout(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

/// Writes all pending TLS output by the deadline.
fn flush<D: SideData>(
    connection: &mut ConnectionCommon<D>,
    socket: &mut TcpStream,
    deadline: Instant,
) -> io::Result<()> {
    while connection.wants_write() {
        let left = remaining(deadline).ok_or_else(|| timed_out("write"))?;
        socket.set_write_timeout(Some(left))?;
        match connection.write_tls(socket) {
            Ok(_) => {}
            Err(error) if is_timeout(&error) => return Err(timed_out("write")),
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Reads from the socket at most once using the remaining time. Returns `Ok(false)` on timeout.
fn read_once<D: SideData>(
    connection: &mut ConnectionCommon<D>,
    socket: &mut TcpStream,
    deadline: Instant,
) -> io::Result<bool> {
    let Some(left) = remaining(deadline) else {
        return Ok(false);
    };
    socket.set_read_timeout(Some(left))?;
    match connection.read_tls(socket) {
        Ok(0) => Err(io::Error::new(io::ErrorKind::UnexpectedEof, "closed")),
        Ok(_) => {
            let processed = connection.process_new_packets();
            // Send any pending TLS alert as well.
            let _ = flush(connection, socket, deadline);
            processed.map_err(tls_error)?;
            Ok(true)
        }
        Err(error) if is_timeout(&error) => Ok(false),
        Err(error) => Err(error),
    }
}

/// Enforce the handshake deadline regardless of the peer's send rate.
fn handshake<D: SideData>(
    connection: &mut ConnectionCommon<D>,
    socket: &mut TcpStream,
) -> io::Result<()> {
    let deadline = Instant::now() + HANDSHAKE;
    while connection.is_handshaking() {
        flush(connection, socket, deadline)?;
        if !connection.is_handshaking() {
            break;
        }
        if connection.wants_read() && !read_once(connection, socket, deadline)? {
            return Err(timed_out("handshake"));
        }
    }
    flush(connection, socket, deadline)
}

fn prepare(socket: &TcpStream) -> io::Result<()> {
    // Send small messages immediately so handshake flights avoid waiting for delayed
    // acknowledgments.
    socket.set_nodelay(true)
}

impl HubChannel {
    /// Performs the device handshake and returns the channel and the pin of the authenticated
    /// key.
    pub fn accept(
        mut socket: TcpStream,
        config: Arc<rustls::ServerConfig>,
    ) -> io::Result<(Self, crate::identity::Pin)> {
        prepare(&socket)?;
        let mut connection = ServerConnection::new(config).map_err(tls_error)?;
        handshake(&mut connection, &mut socket)?;
        let pin = connection
            .peer_certificates()
            .and_then(|chain| chain.first())
            .and_then(crate::identity::Pin::of_cert)
            .ok_or_else(|| io::Error::new(io::ErrorKind::PermissionDenied, "no device key"))?;
        let closer = socket.try_clone()?;
        Ok((
            Self {
                connection,
                socket,
                closer,
                inbox: Vec::new(),
            },
            pin,
        ))
    }
}

impl RunnerChannel {
    /// Connects and completes the handshake before sending application data. A hub with the wrong
    /// key receives no application data.
    pub fn connect(address: &str, config: Arc<rustls::ClientConfig>) -> io::Result<Self> {
        let targets: Vec<SocketAddr> = address.to_socket_addrs()?.collect();
        let mut last = io::Error::new(io::ErrorKind::NotFound, "no address");
        let mut socket = None;
        for target in targets {
            match TcpStream::connect_timeout(&target, HANDSHAKE) {
                Ok(connected) => {
                    socket = Some(connected);
                    break;
                }
                Err(error) => last = error,
            }
        }
        let mut socket = socket.ok_or(last)?;
        prepare(&socket)?;
        let mut connection =
            ClientConnection::new(config, crate::tls::server_name()).map_err(tls_error)?;
        handshake(&mut connection, &mut socket)?;
        let closer = socket.try_clone()?;
        Ok(Self {
            connection,
            socket,
            closer,
            inbox: Vec::new(),
        })
    }
}

impl<C, D> Channel<C>
where
    C: DerefMut<Target = ConnectionCommon<D>>,
    D: SideData,
{
    pub fn send(&mut self, message: &impl prost::Message) -> io::Result<()> {
        let bytes = mon_wire::encode(message).map_err(io::Error::other)?;
        self.send_raw(&bytes)
    }

    /// Sends a message already framed by [`mon_wire::encode`] within [`WRITE`].
    pub fn send_raw(&mut self, framed: &[u8]) -> io::Result<()> {
        let deadline = Instant::now() + WRITE;
        // TLS accepts limited amounts of data at a time. Write and flush in chunks.
        let mut rest = framed;
        while !rest.is_empty() {
            let written = self.connection.writer().write(rest)?;
            flush(&mut self.connection, &mut self.socket, deadline)?;
            if written == 0 && !self.connection.wants_write() {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "TLS accepts no data",
                ));
            }
            rest = &rest[written..];
        }
        Ok(())
    }

    /// Waits up to `wait` for a complete message of at most `limit` bytes. Returns `None` if no
    /// complete message arrives in time.
    pub fn receive<M: prost::Message + Default>(
        &mut self,
        limit: usize,
        wait: Duration,
    ) -> io::Result<Option<M>> {
        let Some(body) = self.receive_raw(limit, wait)? else {
            return Ok(None);
        };
        M::decode(body.as_slice())
            .map(Some)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
    }

    /// Like [`Channel::receive`] but leaves decoding to the caller, which controls when to
    /// allocate memory.
    pub fn receive_raw(&mut self, limit: usize, wait: Duration) -> io::Result<Option<Vec<u8>>> {
        let deadline = Instant::now() + wait;
        let mut buffer = [0u8; 16 * 1024];
        loop {
            // Drain decrypted data first to preserve any final message, such as a refusal, before
            // the connection closes.
            let mut closed = false;
            loop {
                match self.connection.reader().read(&mut buffer) {
                    Ok(0) => {
                        closed = true;
                        break;
                    }
                    Ok(read) => self.inbox.extend_from_slice(&buffer[..read]),
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                    Err(error) => return Err(error),
                }
                if self.inbox.len() > 4 + limit.min(mon_wire::MAX_MESSAGE) + buffer.len() {
                    break;
                }
            }
            if self.inbox.len() >= 4 {
                let prefix = self.inbox[..4].try_into().expect("vier Bytes");
                let length = mon_wire::body_length(prefix, limit)
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "length"))?;
                if self.inbox.len() >= 4 + length {
                    let body = self.inbox[4..4 + length].to_vec();
                    self.inbox.drain(..4 + length);
                    return Ok(Some(body));
                }
            }
            if closed {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "closed"));
            }
            if !read_once(&mut self.connection, &mut self.socket, deadline)? {
                return Ok(None);
            }
        }
    }

    /// Closes the connection immediately, including from another thread via [`Channel::closer`].
    pub fn close(&mut self) {
        self.connection.send_close_notify();
        let _ = flush(
            &mut self.connection,
            &mut self.socket,
            Instant::now() + Duration::from_millis(200),
        );
        let _ = self.closer.shutdown(std::net::Shutdown::Both);
    }

    /// Handle another thread can use to close the connection.
    pub fn closer(&self) -> io::Result<TcpStream> {
        self.closer.try_clone()
    }

    pub fn peer(&self) -> Option<SocketAddr> {
        self.closer.peer_addr().ok()
    }
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;

    use mon_wire::messages::{HubBody, HubMessage, Resync};

    use super::*;
    use crate::identity::Identity;

    /// Hub and runner endpoints of a real TLS connection on localhost.
    fn pair() -> (HubChannel, RunnerChannel) {
        let hub = Identity::generate().unwrap();
        let device = Identity::generate().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let config = crate::tls::hub_config(&hub).unwrap();
        let accepted = std::thread::spawn(move || {
            let (socket, _) = listener.accept().unwrap();
            HubChannel::accept(socket, config).unwrap().0
        });
        let runner = RunnerChannel::connect(
            &address,
            crate::tls::runner_config(hub.pin(), &device).unwrap(),
        )
        .unwrap();
        (accepted.join().unwrap(), runner)
    }

    #[test]
    fn a_message_split_across_waits_arrives_whole_and_a_wrong_length_ends_the_channel() {
        let (mut hub, mut runner) = pair();
        let message = HubMessage {
            body: Some(HubBody::Resync(Resync {})),
        };
        let bytes = mon_wire::encode(&message).unwrap();
        hub.send_raw(&bytes[..3]).unwrap();
        assert_eq!(
            runner
                .receive::<HubMessage>(1024, Duration::from_millis(50))
                .unwrap(),
            None
        );
        hub.send_raw(&bytes[3..]).unwrap();
        assert_eq!(
            runner
                .receive::<HubMessage>(1024, Duration::from_secs(1))
                .unwrap(),
            Some(message)
        );
        // Reject a length above the reader's limit before the payload arrives.
        hub.send_raw(&5000u32.to_le_bytes()).unwrap();
        let error = runner
            .receive::<HubMessage>(1024, Duration::from_secs(1))
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        hub.close();
        let (mut hub, mut runner) = pair();
        runner.close();
        assert!(
            hub.receive::<HubMessage>(1024, Duration::from_secs(1))
                .is_err()
        );
    }

    #[test]
    fn the_handshake_deadline_holds_against_a_dripping_sender() {
        let hub = Identity::generate().unwrap();
        let config = crate::tls::hub_config(&hub).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (socket, _) = listener.accept().unwrap();
        let started = Instant::now();
        let worker = std::thread::spawn(move || HubChannel::accept(socket, config).is_err());
        // Start a TLS record and send one byte every 300 ms past the deadline.
        client.write_all(&[22, 3, 1, 0x40, 0]).unwrap();
        while !worker.is_finished() && started.elapsed() < HANDSHAKE * 2 {
            let _ = client.write_all(&[0]);
            std::thread::sleep(Duration::from_millis(300));
        }
        assert!(
            worker.is_finished(),
            "noch offen nach {:?}",
            started.elapsed()
        );
        assert!(worker.join().unwrap());
        assert!(started.elapsed() < HANDSHAKE + Duration::from_secs(1));
    }

    #[test]
    fn a_message_dripping_in_does_not_extend_the_wait() {
        let (mut hub, mut runner) = pair();
        let message = HubMessage {
            body: Some(HubBody::Resync(Resync {})),
        };
        let bytes = mon_wire::encode(&message).unwrap();
        // Send individual bytes in separate TLS records within the timeout without ever
        // completing a message.
        let dripping = std::thread::spawn(move || {
            for byte in &bytes[..bytes.len() - 1] {
                let _ = hub.send_raw(std::slice::from_ref(byte));
                std::thread::sleep(Duration::from_millis(100));
            }
            hub
        });
        let started = Instant::now();
        assert_eq!(
            runner
                .receive::<HubMessage>(1024, Duration::from_millis(250))
                .unwrap(),
            None
        );
        assert!(
            started.elapsed() < Duration::from_millis(400),
            "{:?}",
            started.elapsed()
        );
        drop(dripping.join().unwrap());
    }
}
