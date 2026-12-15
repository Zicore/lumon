//! Blocking TLS connections over TCP with bounded message sizes.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use rustls::pki_types::ServerName;
use rustls::{ClientConnection, ServerConfig, ServerConnection, StreamOwned};

use crate::identity::Pin;

/// Maximum message size (ADR 0005, section 4).
pub const MAX_MESSAGE: usize = 1024 * 1024;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

pub type ServerStream = StreamOwned<ServerConnection, TcpStream>;
pub type ClientStream = StreamOwned<ClientConnection, TcpStream>;
/// The device pin and handler result for an accepted connection.
pub type Served<T> = JoinHandle<io::Result<(Option<Pin>, T)>>;

fn tls_error(error: rustls::Error) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, error)
}

/// Accept one connection. Return the handler result and, if the device authenticated,
/// its public key pin.
pub fn serve_once<T: Send + 'static>(
    config: Arc<ServerConfig>,
    handler: impl FnOnce(&mut ServerStream) -> io::Result<T> + Send + 'static,
) -> (SocketAddr, Served<T>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("Port");
    let address = listener.local_addr().expect("address");
    let thread = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept()?;
        socket.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
        // Send small messages immediately so delayed ACKs do not stall the handshake.
        socket.set_nodelay(true)?;
        let mut connection = ServerConnection::new(config).map_err(tls_error)?;
        while connection.is_handshaking() {
            connection.complete_io(&mut socket)?;
        }
        let device = connection
            .peer_certificates()
            .and_then(|chain| chain.first())
            .and_then(Pin::of_cert);
        let mut stream = StreamOwned::new(connection, socket);
        let result = handler(&mut stream)?;
        stream.conn.send_close_notify();
        let _ = stream.flush();
        Ok((device, result))
    });
    (address, thread)
}

/// Connect and complete the handshake before sending application data.
pub fn connect(
    address: SocketAddr,
    name: &str,
    config: Arc<rustls::ClientConfig>,
) -> io::Result<ClientStream> {
    let mut socket = TcpStream::connect(address)?;
    socket.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    socket.set_nodelay(true)?;
    let name = ServerName::try_from(name.to_string())
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
    let mut connection = ClientConnection::new(config, name).map_err(tls_error)?;
    while connection.is_handshaking() {
        connection.complete_io(&mut socket)?;
    }
    Ok(StreamOwned::new(connection, socket))
}

pub fn send(stream: &mut impl Write, message: &[u8]) -> io::Result<()> {
    if message.len() > MAX_MESSAGE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "message too large",
        ));
    }
    stream.write_all(&(message.len() as u32).to_le_bytes())?;
    stream.write_all(message)?;
    stream.flush()
}

/// Read one message. Reject invalid lengths before allocating memory for the payload.
pub fn receive(stream: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut prefix = [0u8; 4];
    stream.read_exact(&mut prefix)?;
    let length = u32::from_le_bytes(prefix) as usize;
    if length > MAX_MESSAGE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid message length",
        ));
    }
    let mut message = vec![0u8; length];
    stream.read_exact(&mut message)?;
    Ok(message)
}
