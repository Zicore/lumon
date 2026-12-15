//! The hub runs in the remote extension on the host computer and accepts runner connections.
//!
//! Each connection has its own thread. The handshake identifies the device by its key. An unknown
//! device may send exactly one message of up to [`BEFORE_ADMISSION`] bytes to redeem an
//! invitation. An approved device sends a hello followed by updates. The hub assigns the source
//! from the device table. The runner cannot choose it.
//!
//! ADR 0005 §4 limits the hub to [`MAX_HANDSHAKES`] concurrent handshakes, one connection per
//! device and 1 MiB per message. The hub decodes one message at a time. Queued data is limited to
//! [`LINK_QUEUE`] per connection and [`TOTAL_QUEUE`] overall. On overflow, the hub drops the
//! update and requests a new baseline from the runner, leaving a gap in the data. Revocation
//! closes an active connection within one second.

use std::collections::HashMap;
use std::io;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mon_wire::convert::{
    Decoded, HistoryChunk, check_hello, decode_history, decode_update, footprint, history_footprint,
};
use mon_wire::messages::{
    Enroll, Enrolled, Hello, HistoryQuery, HubBody, HubMessage, Reason, Refused, Resync,
    RunnerBody, RunnerMessage, Welcome,
};
use prost::Message;

use crate::channel::{HANDSHAKE, HubChannel};
use crate::devices::{Device, Devices, MAX_DEVICES, Pending, Standing};
use crate::identity::{Identity, Pin};
use crate::invitation::{Invitation, Invitations, Token};

/// Maximum message size before device approval.
pub const BEFORE_ADMISSION: usize = 4096;
pub const MAX_HANDSHAKES: usize = 4;
const MAX_CONNECTIONS: usize = MAX_DEVICES + MAX_HANDSHAKES;
/// Treat the connection as dead after this long without a message.
const IDLE: Duration = Duration::from_secs(15);
/// Interval between revocation checks.
const CHECK: Duration = Duration::from_secs(1);
pub const LINK_QUEUE: usize = 4 * 1024 * 1024;
pub const TOTAL_QUEUE: usize = 32 * 1024 * 1024;
/// Extra space reserved for the final notice when dropping a history response. Allow at most one
/// notice per query. If it cannot fit, the query times out in the app.
pub const NOTE_RESERVE: usize = 4 * 1024;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

/// Events reported by the hub.
#[derive(Debug)]
pub enum Event {
    /// The list of approved or pending devices has changed.
    Devices,
    Connected {
        id: u32,
        /// Box the hello because it is much larger than other events.
        hello: Box<Hello>,
    },
    Update {
        id: u32,
        update: Decoded,
        /// Releases the reserved space on drop.
        queued: Queued,
    },
    Disconnected {
        id: u32,
        reason: String,
    },
    /// Part of a response to [`Hub::query_history`].
    History {
        id: u32,
        chunk: HistoryChunk,
        queued: Queued,
    },
}

/// Queue space reserved until the hub forwards the update.
#[derive(Debug)]
pub struct Queued {
    bytes: usize,
    link: Arc<AtomicUsize>,
    total: Arc<AtomicUsize>,
}

impl Drop for Queued {
    fn drop(&mut self) {
        self.link.fetch_sub(self.bytes, Ordering::Relaxed);
        self.total.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

/// Why the hub is closing a connection and whether to send the runner a refusal.
#[derive(Clone)]
struct Ending {
    reason: String,
    refuse: Option<Reason>,
}

struct Link {
    ending: Mutex<Option<Ending>>,
    queued: Arc<AtomicUsize>,
    closer: TcpStream,
    /// Messages for the connection thread to send to the runner at the next check.
    outbox: Mutex<Vec<HubMessage>>,
    /// The single active history request. Discard parts with other IDs.
    asked: Mutex<Option<u64>>,
}

impl Link {
    /// Stops publishing immediately and closes the connection on the next check, within
    /// [`CHECK`].
    fn close(&self, reason: &str, refuse: Option<Reason>) {
        let mut ending = self.ending.lock().unwrap_or_else(PoisonError::into_inner);
        if ending.is_none() {
            *ending = Some(Ending {
                reason: reason.to_string(),
                refuse,
            });
        }
    }

    fn ending(&self) -> Option<Ending> {
        self.ending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

struct Shared {
    config: Arc<rustls::ServerConfig>,
    pin: Pin,
    port: u16,
    devices: Mutex<Devices>,
    invitations: Invitations,
    links: Mutex<HashMap<u32, Arc<Link>>>,
    handshakes: AtomicUsize,
    connections: AtomicUsize,
    total: Arc<AtomicUsize>,
    decoding: Mutex<()>,
    events: Mutex<Sender<Event>>,
    stopped: AtomicBool,
}

impl Shared {
    fn send(&self, event: Event) {
        let _ = self
            .events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .send(event);
    }

    fn devices(&self) -> std::sync::MutexGuard<'_, Devices> {
        self.devices.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn links(&self) -> std::sync::MutexGuard<'_, HashMap<u32, Arc<Link>>> {
        self.links.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub struct Hub {
    shared: Arc<Shared>,
    address: SocketAddr,
}

/// Counts a connection or handshake for the lifetime of the guard.
struct Slot<'a>(&'a AtomicUsize);

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Hub {
    /// Opens the listener. Reports an occupied port or unavailable address immediately.
    pub fn start(
        listen: SocketAddr,
        identity: &Identity,
        devices: Devices,
        events: Sender<Event>,
    ) -> Result<Self, String> {
        let listener = TcpListener::bind(listen).map_err(|error| format!("{listen}: {error}"))?;
        let address = listener.local_addr().map_err(|error| error.to_string())?;
        let shared = Arc::new(Shared {
            config: crate::tls::hub_config(identity)?,
            pin: identity.pin(),
            port: address.port(),
            devices: Mutex::new(devices),
            invitations: Invitations::default(),
            links: Mutex::new(HashMap::new()),
            handshakes: AtomicUsize::new(0),
            connections: AtomicUsize::new(0),
            total: Arc::new(AtomicUsize::new(0)),
            decoding: Mutex::new(()),
            events: Mutex::new(events),
            stopped: AtomicBool::new(false),
        });
        let accepting = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("hub-accept".to_string())
            .spawn(move || accept(&accepting, &listener))
            .map_err(|error| error.to_string())?;
        Ok(Self { shared, address })
    }

    pub fn address(&self) -> SocketAddr {
        self.address
    }

    pub fn pin(&self) -> Pin {
        self.shared.pin
    }

    /// Creates an invitation valid for [`crate::invitation::VALIDITY`].
    pub fn invite(&self) -> Result<Invitation, String> {
        Ok(Invitation {
            port: self.shared.port,
            hub: self.shared.pin,
            token: self.shared.invitations.create(Instant::now())?,
        })
    }

    /// Cancels pending invitations.
    pub fn cancel_invitations(&self) {
        self.shared.invitations.clear();
    }

    /// Approves or rejects a pending device.
    pub fn confirm(&self, id: u32, accept: bool) -> Result<(), String> {
        let result = if accept {
            self.shared.devices().confirm(id, Instant::now(), now_ms())
        } else {
            self.shared.devices().reject(id);
            Ok(())
        };
        self.shared.send(Event::Devices);
        result
    }

    /// Revokes access and closes the device's connection. If saving fails, the device stays
    /// blocked for the rest of this run and the error remains visible.
    pub fn revoke(&self, id: u32) -> Result<(), String> {
        // Release the table lock before locking connections. The session takes these locks in
        // reverse order, holding the table lock briefly while it holds the connection lock.
        let result = self.shared.devices().revoke(id).map(|_| ());
        if let Some(link) = self.shared.links().get(&id) {
            link.close("access revoked", Some(Reason::NotAdmitted));
        }
        self.shared.send(Event::Devices);
        result
    }

    /// Queries a connected device's recording. Results arrive in parts as [`Event::History`].
    /// Returns an error if the device is offline.
    pub fn query_history(&self, id: u32, query: HistoryQuery) -> Result<(), String> {
        let links = self.shared.links();
        let link = links.get(&id).ok_or("not connected")?;
        *link.asked.lock().unwrap_or_else(PoisonError::into_inner) = Some(query.id);
        link.outbox
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(HubMessage {
                body: Some(HubBody::History(query)),
            });
        Ok(())
    }

    /// Disconnects one device, for example after a protocol violation. Other connections stay
    /// open.
    pub fn disconnect(&self, id: u32, reason: &str) {
        if let Some(link) = self.shared.links().get(&id) {
            link.close(reason, Some(Reason::Protocol));
        }
    }

    pub fn devices(&self) -> (Vec<Device>, Vec<Pending>) {
        let devices = self.shared.devices();
        (devices.admitted().to_vec(), devices.pending(Instant::now()))
    }

    pub fn connected(&self) -> Vec<u32> {
        let mut ids: Vec<u32> = self.shared.links().keys().copied().collect();
        ids.sort_unstable();
        ids
    }

    /// Queue space in use, for tests and display.
    pub fn queued_bytes(&self) -> usize {
        self.shared.total.load(Ordering::Relaxed)
    }
}

impl Drop for Hub {
    fn drop(&mut self) {
        let links = self.shared.links();
        self.shared.stopped.store(true, Ordering::Relaxed);
        for link in links.values() {
            link.close("hub ended", None);
            let _ = link.closer.shutdown(std::net::Shutdown::Both);
        }
        drop(links);
        // Wake the waiting listener.
        let mut wake = self.address;
        if wake.ip().is_unspecified() {
            wake.set_ip(if wake.is_ipv4() {
                std::net::Ipv4Addr::LOCALHOST.into()
            } else {
                std::net::Ipv6Addr::LOCALHOST.into()
            });
        }
        let _ = TcpStream::connect_timeout(&wake, Duration::from_millis(200));
    }
}

fn accept(shared: &Arc<Shared>, listener: &TcpListener) {
    for socket in listener.incoming() {
        if shared.stopped.load(Ordering::Relaxed) {
            return;
        }
        let Ok(socket) = socket else {
            // Pause briefly on resource exhaustion, such as a lack of free handles, to avoid a
            // busy loop.
            std::thread::sleep(Duration::from_millis(100));
            continue;
        };
        if shared.connections.load(Ordering::Relaxed) >= MAX_CONNECTIONS
            || shared.handshakes.load(Ordering::Relaxed) >= MAX_HANDSHAKES
        {
            continue;
        }
        shared.connections.fetch_add(1, Ordering::Relaxed);
        shared.handshakes.fetch_add(1, Ordering::Relaxed);
        let serving = Arc::clone(shared);
        let spawned = std::thread::Builder::new()
            .name("hub-link".to_string())
            .spawn(move || serve(&serving, socket));
        if spawned.is_err() {
            shared.connections.fetch_sub(1, Ordering::Relaxed);
            shared.handshakes.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

fn reply(channel: &mut HubChannel, body: HubBody) {
    let _ = channel.send(&HubMessage { body: Some(body) });
}

fn refuse(channel: &mut HubChannel, reason: Reason, text: &str) {
    reply(
        channel,
        HubBody::Refused(Refused {
            reason: reason as i32,
            text: text.to_string(),
        }),
    );
    channel.close();
}

fn serve(shared: &Arc<Shared>, socket: TcpStream) {
    let _connection = Slot(&shared.connections);
    let handshake = Slot(&shared.handshakes);
    let Ok((mut channel, pin)) = HubChannel::accept(socket, Arc::clone(&shared.config)) else {
        return;
    };
    let first = match channel.receive::<RunnerMessage>(BEFORE_ADMISSION, HANDSHAKE) {
        Ok(Some(message)) => message,
        _ => return,
    };
    drop(handshake);
    match first.body {
        Some(RunnerBody::Enroll(enroll)) => enroll_device(shared, &mut channel, pin, &enroll),
        Some(RunnerBody::Hello(hello)) => session(shared, channel, pin, hello),
        _ => refuse(
            &mut channel,
            Reason::Protocol,
            "expected an invitation or a hello",
        ),
    }
}

/// Redeeming an invitation creates a pairing request for the key authenticated in the handshake.
fn enroll_device(shared: &Shared, channel: &mut HubChannel, pin: Pin, enroll: &Enroll) {
    let Ok(token) = <[u8; 32]>::try_from(enroll.token.as_slice()) else {
        refuse(
            channel,
            Reason::Invitation,
            "invitation unknown, used or expired",
        );
        return;
    };
    let now = Instant::now();
    let admitted = shared.invitations.redeem(&Token(token), now, || {
        shared
            .devices()
            .add_pending(pin, &enroll.name, &enroll.os, now)
    });
    match admitted {
        Ok(Ok(_)) => {
            reply(channel, HubBody::Enrolled(Enrolled {}));
            channel.close();
            shared.send(Event::Devices);
        }
        Ok(Err(text)) => refuse(channel, Reason::Busy, &text),
        Err(_) => refuse(
            channel,
            Reason::Invitation,
            "invitation unknown, used or expired",
        ),
    }
}

fn session(shared: &Shared, mut channel: HubChannel, pin: Pin, hello: Hello) {
    if let Err(text) = check_hello(&hello) {
        refuse(&mut channel, Reason::Protocol, &text);
        return;
    }
    if hello.protocol != mon_wire::PROTOCOL {
        refuse(
            &mut channel,
            Reason::Protocol,
            &format!(
                "protocol {}, this computer speaks {}",
                hello.protocol,
                mon_wire::PROTOCOL
            ),
        );
        return;
    }
    let id = match shared.devices().standing(&pin, Instant::now(), now_ms()) {
        Standing::Admitted(id) => id,
        Standing::Pending => {
            refuse(&mut channel, Reason::Pending, "waiting for confirmation");
            return;
        }
        Standing::NotAdmitted => {
            refuse(
                &mut channel,
                Reason::NotAdmitted,
                "not admitted; pair again",
            );
            return;
        }
    };
    let Ok(closer) = channel.closer() else {
        return;
    };
    let link = Arc::new(Link {
        ending: Mutex::new(None),
        queued: Arc::new(AtomicUsize::new(0)),
        closer,
        outbox: Mutex::new(Vec::new()),
        asked: Mutex::new(None),
    });
    #[cfg(test)]
    tests::pause_before_registration();
    {
        // Recheck approval and register the connection under the same lock used for revocation,
        // hub shutdown and publishing. Either the check sees an earlier revocation or a later
        // revocation finds and closes this connection.
        let mut links = shared.links();
        let still = shared.devices().standing(&pin, Instant::now(), now_ms());
        if still != Standing::Admitted(id) || shared.stopped.load(Ordering::Relaxed) {
            drop(links);
            refuse(
                &mut channel,
                Reason::NotAdmitted,
                "not admitted; pair again",
            );
            return;
        }
        // Keep one connection per device. A new one replaces the old one, for example after a
        // network change. After this `Connected` event, the old connection can no longer publish.
        if let Some(old) = links.insert(id, Arc::clone(&link)) {
            old.close("replaced by a newer connection", None);
        }
        shared.send(Event::Connected {
            id,
            hello: Box::new(hello),
        });
    }
    shared.devices().seen(id, now_ms());
    reply(
        &mut channel,
        HubBody::Welcome(Welcome {
            protocol: mon_wire::PROTOCOL,
        }),
    );
    let reason = receive_updates(shared, &mut channel, &link, id);
    match link.ending().and_then(|ending| ending.refuse) {
        Some(why) => refuse(&mut channel, why, &reason),
        None => channel.close(),
    }
    let mut links = shared.links();
    if links
        .get(&id)
        .is_some_and(|known| Arc::ptr_eq(known, &link))
    {
        links.remove(&id);
        drop(links);
        shared.send(Event::Disconnected { id, reason });
    }
}

enum Incoming {
    Update(Decoded),
    History(HistoryChunk),
}

/// Forwards a history response part under the same budgets as updates. Ignore other query IDs. If
/// a part exceeds the budget, send a short final notice within [`NOTE_RESERVE`] if possible and
/// reject further parts for this query.
fn publish_history(shared: &Shared, link: &Link, id: u32, mut chunk: HistoryChunk) {
    let mut asked = link.asked.lock().unwrap_or_else(PoisonError::into_inner);
    if *asked != Some(chunk.id) {
        return;
    }
    let mut bytes = history_footprint(&chunk);
    let fits = |bytes: usize, reserve: usize| {
        link.queued.load(Ordering::Relaxed) + bytes <= LINK_QUEUE + reserve
            && shared.total.load(Ordering::Relaxed) + bytes <= TOTAL_QUEUE + reserve
    };
    if !fits(bytes, 0) {
        chunk = HistoryChunk {
            id: chunk.id,
            last: true,
            note: "answer dropped: the app is not keeping up".to_string(),
            ..HistoryChunk::default()
        };
        bytes = history_footprint(&chunk);
        if !fits(bytes, NOTE_RESERVE) {
            *asked = None;
            return;
        }
    }
    if chunk.last {
        *asked = None;
    }
    drop(asked);
    link.queued.fetch_add(bytes, Ordering::Relaxed);
    shared.total.fetch_add(bytes, Ordering::Relaxed);
    let queued = Queued {
        bytes,
        link: Arc::clone(&link.queued),
        total: Arc::clone(&shared.total),
    };
    let links = shared.links();
    let current = links
        .get(&id)
        .is_some_and(|known| std::ptr::eq(Arc::as_ptr(known), link));
    if current && link.ending().is_none() {
        shared.send(Event::History { id, chunk, queued });
    }
}

/// Reads updates until the connection ends and returns the reason.
fn receive_updates(shared: &Shared, channel: &mut HubChannel, link: &Link, id: u32) -> String {
    let mut quiet = Duration::ZERO;
    let mut expected = None::<u64>;
    let mut want_baseline = true;
    loop {
        if let Some(ending) = link.ending() {
            return ending.reason;
        }
        let outgoing =
            std::mem::take(&mut *link.outbox.lock().unwrap_or_else(PoisonError::into_inner));
        for message in outgoing {
            if let Err(error) = channel.send(&message) {
                return error.to_string();
            }
        }
        let body = match channel.receive_raw(mon_wire::MAX_MESSAGE, CHECK) {
            Ok(Some(body)) => body,
            Ok(None) => {
                quiet += CHECK;
                if quiet >= IDLE {
                    return format!("no data for {} s", IDLE.as_secs());
                }
                continue;
            }
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                return "connection ended".to_string();
            }
            Err(error) => return error.to_string(),
        };
        quiet = Duration::ZERO;
        // Decode one message at a time to limit peak memory.
        let decoded = {
            let _decoding = shared
                .decoding
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            // Count before allocating because empty list elements take little space on the wire.
            mon_wire::scan::check_runner_message(&body)
                .and_then(|()| {
                    RunnerMessage::decode(body.as_slice()).map_err(|error| error.to_string())
                })
                .and_then(|message| match message.body {
                    Some(RunnerBody::Update(update)) => decode_update(update).map(Incoming::Update),
                    Some(RunnerBody::History(part)) => decode_history(part).map(Incoming::History),
                    _ => Err("expected an update".to_string()),
                })
        };
        let update = match decoded {
            Ok(Incoming::Update(update)) => update,
            Ok(Incoming::History(chunk)) => {
                publish_history(shared, link, id, chunk);
                continue;
            }
            Err(text) => return format!("protocol: {text}"),
        };
        // After a gap, ignore updates until the next baseline.
        let in_order = expected.is_none_or(|seq| update.seq == seq);
        expected = Some(update.seq.wrapping_add(1));
        if !update.baseline && (want_baseline || !in_order) {
            if !want_baseline {
                want_baseline = true;
                reply(channel, HubBody::Resync(Resync {}));
            }
            continue;
        }
        let bytes = footprint(&update);
        if link.queued.load(Ordering::Relaxed) + bytes > LINK_QUEUE
            || shared.total.load(Ordering::Relaxed) + bytes > TOTAL_QUEUE
        {
            // If the app falls behind, drop the update, mark a gap and request a new baseline.
            want_baseline = true;
            reply(channel, HubBody::Resync(Resync {}));
            continue;
        }
        want_baseline = false;
        link.queued.fetch_add(bytes, Ordering::Relaxed);
        shared.total.fetch_add(bytes, Ordering::Relaxed);
        let queued = Queued {
            bytes,
            link: Arc::clone(&link.queued),
            total: Arc::clone(&shared.total),
        };
        // Only the device's current active connection can publish.
        let links = shared.links();
        let current = links
            .get(&id)
            .is_some_and(|known| std::ptr::eq(Arc::as_ptr(known), link));
        if !current || link.ending().is_some() {
            continue;
        }
        shared.send(Event::Update { id, update, queued });
        drop(links);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Barrier, mpsc::channel};

    use mon_wire::messages::Hello;

    use super::*;
    use crate::channel::RunnerChannel;

    /// Test hook that pauses a session just before registration until the test releases it.
    static PAUSE: Mutex<Option<Arc<Barrier>>> = Mutex::new(None);

    /// With the queue full, final notices stay within the reserve and unsolicited parts never
    /// enter the queue.
    #[test]
    fn history_overflow_stays_within_the_reserve_and_unasked_parts_are_dropped() {
        let (sender, events) = channel();
        let hub = Hub::start(
            "127.0.0.1:0".parse().unwrap(),
            &Identity::generate().unwrap(),
            Devices::in_memory(),
            sender,
        )
        .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let socket = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let _peer = listener.accept().unwrap();
        let link = Arc::new(Link {
            ending: Mutex::new(None),
            queued: Arc::new(AtomicUsize::new(LINK_QUEUE)),
            closer: socket,
            outbox: Mutex::new(Vec::new()),
            asked: Mutex::new(None),
        });
        hub.shared.total.store(LINK_QUEUE, Ordering::Relaxed);
        hub.shared.links().insert(1, Arc::clone(&link));
        let part = |id| HistoryChunk {
            id,
            boot_id: "b".repeat(4096),
            ..HistoryChunk::default()
        };
        // Unsolicited part.
        publish_history(&hub.shared, &link, 1, part(5));
        assert_eq!(link.queued.load(Ordering::Relaxed), LINK_QUEUE);
        let mut published = Vec::new();
        for id in 0..2048 {
            *link.asked.lock().unwrap() = Some(id);
            publish_history(&hub.shared, &link, 1, part(id));
            publish_history(&hub.shared, &link, 1, part(id));
            while let Ok(event) = events.try_recv() {
                if let Event::History { chunk, queued, .. } = event {
                    published.push(chunk);
                    // The app holds the data, keeping the queue full.
                    std::mem::forget(queued);
                }
            }
        }
        let queued = link.queued.load(Ordering::Relaxed);
        assert!(
            queued <= LINK_QUEUE + NOTE_RESERVE,
            "Endmeldungen ließen die volle Warteschlange auf {queued} Bytes wachsen"
        );
        assert!(!published.is_empty());
        assert!(
            published
                .iter()
                .all(|chunk| chunk.last && chunk.frames.is_empty())
        );
        // After a final notice, the hub accepts no further parts for this query.
        assert!(link.asked.lock().unwrap().is_none());
    }

    pub(super) fn pause_before_registration() {
        let barrier = PAUSE.lock().unwrap().clone();
        if let Some(barrier) = barrier {
            barrier.wait();
            barrier.wait();
        }
    }

    #[test]
    fn a_revocation_during_admission_is_seen_before_anything_is_published() {
        let device = Identity::generate().unwrap();
        let mut devices = Devices::in_memory();
        let now = Instant::now();
        let id = devices
            .add_pending(device.pin(), "server", "Linux", now)
            .unwrap();
        devices.confirm(id, now, now_ms()).unwrap();
        let (sender, events) = channel();
        let hub = Hub::start(
            "127.0.0.1:0".parse().unwrap(),
            &Identity::generate().unwrap(),
            devices,
            sender,
        )
        .unwrap();
        let barrier = Arc::new(Barrier::new(2));
        *PAUSE.lock().unwrap() = Some(Arc::clone(&barrier));
        let address = hub.address().to_string();
        let config = crate::tls::runner_config(hub.pin(), &device).unwrap();
        let runner = std::thread::spawn(move || {
            let mut channel = RunnerChannel::connect(&address, config).unwrap();
            channel
                .send(&RunnerMessage {
                    body: Some(RunnerBody::Hello(Hello {
                        protocol: mon_wire::PROTOCOL,
                        name: "server".to_string(),
                        ..Hello::default()
                    })),
                })
                .unwrap();
            channel
                .receive::<HubMessage>(4096, Duration::from_secs(5))
                .ok()
                .flatten()
        });
        // The session passed its first check and is waiting to register.
        barrier.wait();
        *PAUSE.lock().unwrap() = None;
        hub.revoke(id).unwrap();
        barrier.wait();
        let answer = runner.join().unwrap();
        assert!(
            matches!(
                answer,
                Some(HubMessage {
                    body: Some(HubBody::Refused(_))
                })
            ),
            "{answer:?}"
        );
        let published: Vec<Event> = events.try_iter().collect();
        assert!(
            published
                .iter()
                .all(|event| matches!(event, Event::Devices)),
            "{published:?}"
        );
        assert!(hub.connected().is_empty());
    }
}
