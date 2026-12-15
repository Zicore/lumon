//! Capture stream over a named pipe.
//!
//! The owner maintains the diagnostic window. Under the same lock used for ticks, each new reader
//! gets a greeting and a baseline at sequence N. Subsequent ticks start at N + 1. Slow readers are
//! disconnected and must reconnect for a fresh baseline.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use mon_model::{Frame, ProcKey, ProcMeta, ProcUsage};
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_IO_PENDING, ERROR_PIPE_BUSY,
    ERROR_PIPE_CONNECTED, GENERIC_READ, GetLastError, HANDLE, WAIT_OBJECT_0,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, OPEN_EXISTING,
    PIPE_ACCESS_OUTBOUND, ReadFile, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT, WriteFile,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeServerProcessId, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT, PeekNamedPipe,
};
use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

use crate::Names;
use crate::win::{OwnedHandle, UserOnly, process_user, session_of, wide};
use crate::wire::{self, Hello, Message, Status, Update};

/// Number of frames in a new reader's baseline, enough for diagnostics.
pub const BASELINE_FRAMES: usize = 140;
/// Maximum queued messages per reader before disconnection.
const CLIENT_QUEUE: usize = 16;
const PIPE_BUFFER: u32 = 1 << 20;
/// Maximum amount read per [`Follower::poll`] call. The rest waits for the next call.
const READ_PER_POLL: usize = 4 << 20;
/// How often to prune metadata for exited processes outside the window.
const PRUNE_EVERY: u64 = 60;
/// How often pending pipe operations check for cancellation.
const CHECK_MS: u32 = 100;

struct Client {
    sender: SyncSender<Arc<Vec<u8>>>,
    /// Set on disconnect to cancel a blocked write.
    closed: Arc<AtomicBool>,
}

#[derive(Default)]
struct Window {
    seq: u64,
    metas: HashMap<ProcKey, ProcMeta>,
    frames: VecDeque<Frame>,
    live: Vec<ProcKey>,
    usage: Vec<(ProcKey, ProcUsage)>,
    status: Status,
    clients: Vec<Client>,
}

impl Window {
    fn baseline(&self) -> Message {
        Message::Baseline(Update {
            seq: self.seq,
            metas: self.metas.values().cloned().collect(),
            frames: self.frames.iter().cloned().collect(),
            live: self.live.clone(),
            usage: self.usage.clone(),
            status: self.status.clone(),
        })
    }

    /// Keep metadata for live processes, those in the window and their ancestors.
    fn prune(&mut self) {
        let mut keep: HashSet<ProcKey> = self.live.iter().copied().collect();
        for frame in &self.frames {
            keep.extend(frame.usage.iter().map(|(key, _)| *key));
            keep.extend(frame.churn.iter().filter_map(|group| group.parent));
        }
        let mut pending: Vec<ProcKey> = keep.iter().copied().collect();
        while let Some(key) = pending.pop() {
            if let Some(parent) = self.metas.get(&key).and_then(|meta| meta.parent)
                && keep.insert(parent)
            {
                pending.push(parent);
            }
        }
        self.metas.retain(|key, _| keep.contains(key));
    }
}

struct State {
    hello: Arc<Vec<u8>>,
    stop: AtomicBool,
    window: Mutex<Window>,
}

/// Publishes captured data. Only the capture owner starts a publisher.
pub struct Publisher {
    state: Arc<State>,
    listener: Option<JoinHandle<()>>,
}

impl Publisher {
    /// Claims the pipe name. Fails if another publisher owns it to prevent a second instance.
    pub fn start(names: &Names, stream: u64) -> io::Result<Self> {
        Self::start_as(names, stream, wire::build_id())
    }

    /// Like [`Publisher::start`] with a custom build ID for testing readers against other versions.
    #[doc(hidden)]
    pub fn start_as(names: &Names, stream: u64, build: &str) -> io::Result<Self> {
        let security = UserOnly::new()?;
        let name = wide(&names.pipe);
        let first = create_instance(&name, &security, true)?;
        let pid = std::process::id();
        let hello = Message::Hello(Hello {
            protocol: wire::PROTOCOL,
            build: build.to_string(),
            stream,
            pid,
            session: session_of(pid),
        });
        let state = Arc::new(State {
            hello: Arc::new(wire::encode(&hello)),
            stop: AtomicBool::new(false),
            window: Mutex::new(Window::default()),
        });
        let listener = {
            let state = Arc::clone(&state);
            std::thread::Builder::new()
                .name("capture-pipe".to_string())
                .spawn(move || listen(&state, name, security, first))?
        };
        Ok(Self {
            state,
            listener: Some(listener),
        })
    }

    /// Publishes one tick. `metas` contains new process metadata since the previous tick.
    pub fn publish(
        &self,
        metas: Vec<ProcMeta>,
        frame: Frame,
        live: Vec<ProcKey>,
        usage: Vec<(ProcKey, ProcUsage)>,
        status: Status,
    ) {
        let Ok(mut window) = self.state.window.lock() else {
            return;
        };
        window.seq += 1;
        for meta in &metas {
            window.metas.insert(meta.key, meta.clone());
        }
        window.frames.push_back(frame.clone());
        while window.frames.len() > BASELINE_FRAMES {
            window.frames.pop_front();
        }
        window.live.clone_from(&live);
        window.usage.clone_from(&usage);
        window.status = status.clone();
        if window.seq.is_multiple_of(PRUNE_EVERY) {
            window.prune();
        }
        if window.clients.is_empty() {
            return;
        }
        let bytes = Arc::new(wire::encode(&Message::Tick(Update {
            seq: window.seq,
            metas,
            frames: vec![frame],
            live,
            usage,
            status,
        })));
        window.clients.retain(|client| {
            match client.sender.try_send(Arc::clone(&bytes)) {
                Ok(()) => true,
                // Disconnect slow or absent readers to cancel any blocked writes.
                Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                    client.closed.store(true, Ordering::SeqCst);
                    false
                }
            }
        });
    }

    /// Publishes status without a new frame, e.g. after a failed tick. Connected readers see the
    /// error immediately and new readers receive it with the baseline.
    pub fn publish_status(&self, status: Status) {
        let Ok(mut window) = self.state.window.lock() else {
            return;
        };
        window.seq += 1;
        window.status = status.clone();
        if window.clients.is_empty() {
            return;
        }
        let bytes = Arc::new(wire::encode(&Message::Tick(Update {
            seq: window.seq,
            metas: Vec::new(),
            frames: Vec::new(),
            live: window.live.clone(),
            usage: window.usage.clone(),
            status,
        })));
        window.clients.retain(|client| {
            if client.sender.try_send(Arc::clone(&bytes)).is_ok() {
                true
            } else {
                client.closed.store(true, Ordering::SeqCst);
                false
            }
        });
    }

    /// Connected readers.
    pub fn clients(&self) -> usize {
        self.state
            .window
            .lock()
            .map_or(0, |window| window.clients.len())
    }
}

impl Drop for Publisher {
    fn drop(&mut self) {
        self.state.stop.store(true, Ordering::SeqCst);
        if let Ok(mut window) = self.state.window.lock() {
            for client in window.clients.drain(..) {
                client.closed.store(true, Ordering::SeqCst);
            }
        }
        if let Some(listener) = self.listener.take() {
            let _ = listener.join();
        }
    }
}

fn create_instance(name: &[u16], security: &UserOnly, first: bool) -> io::Result<OwnedHandle> {
    let mut mode = PIPE_ACCESS_OUTBOUND | FILE_FLAG_OVERLAPPED;
    if first {
        mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
    }
    OwnedHandle::new(unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            mode,
            PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            PIPE_BUFFER,
            0,
            0,
            &security.attributes,
        )
    })
}

fn listen(state: &Arc<State>, name: Vec<u16>, security: UserOnly, first: OwnedHandle) {
    let mut next = Some(first);
    while !state.stop.load(Ordering::SeqCst) {
        let Some(instance) = next.take() else {
            match create_instance(&name, &security, false) {
                Ok(instance) => next = Some(instance),
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(200)),
            }
            continue;
        };
        let connected = Pending::new().and_then(|mut pending| {
            let started = unsafe { ConnectNamedPipe(instance.0, &mut pending.overlapped) } != 0;
            if !started && unsafe { GetLastError() } == ERROR_PIPE_CONNECTED {
                return Ok(0);
            }
            pending.finish(instance.0, started, &state.stop)
        });
        if state.stop.load(Ordering::SeqCst) {
            break;
        }
        if connected.is_err() {
            continue;
        }
        let closed = Arc::new(AtomicBool::new(false));
        let (sender, receiver) = sync_channel(CLIENT_QUEUE);
        if let Ok(mut window) = state.window.lock() {
            let baseline = Arc::new(wire::encode(&window.baseline()));
            let _ = sender.try_send(Arc::clone(&state.hello));
            let _ = sender.try_send(baseline);
            window.clients.push(Client {
                sender,
                closed: Arc::clone(&closed),
            });
        }
        let _ = std::thread::Builder::new()
            .name("capture-pipe-client".to_string())
            .spawn(move || write_all(&instance, &receiver, &closed));
    }
}

/// Waits for an overlapped pipe operation to complete or for cancellation so a stalled reader
/// cannot block a thread indefinitely.
struct Pending {
    overlapped: OVERLAPPED,
    event: OwnedHandle,
}

impl Pending {
    fn new() -> io::Result<Self> {
        let event =
            OwnedHandle::new(unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) })?;
        let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
        overlapped.hEvent = event.0;
        Ok(Self { overlapped, event })
    }

    /// `started` indicates that the operation completed immediately.
    fn finish(&mut self, handle: HANDLE, started: bool, cancel: &AtomicBool) -> io::Result<u32> {
        if !started && unsafe { GetLastError() } != ERROR_IO_PENDING {
            return Err(io::Error::last_os_error());
        }
        while unsafe { WaitForSingleObject(self.event.0, CHECK_MS) } != WAIT_OBJECT_0 {
            if cancel.load(Ordering::SeqCst) {
                let mut done = 0u32;
                unsafe {
                    CancelIoEx(handle, &self.overlapped);
                    GetOverlappedResult(handle, &self.overlapped, &mut done, 1);
                }
                return Err(io::Error::from(io::ErrorKind::Interrupted));
            }
        }
        let mut done = 0u32;
        if unsafe { GetOverlappedResult(handle, &self.overlapped, &mut done, 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(done)
    }
}

fn write_all(pipe: &OwnedHandle, receiver: &Receiver<Arc<Vec<u8>>>, closed: &AtomicBool) {
    while let Ok(bytes) = receiver.recv() {
        let mut offset = 0;
        while offset < bytes.len() {
            if closed.load(Ordering::SeqCst) {
                return;
            }
            let chunk = &bytes[offset..];
            let written = Pending::new().and_then(|mut pending| {
                let started = unsafe {
                    WriteFile(
                        pipe.0,
                        chunk.as_ptr(),
                        chunk.len().min(u32::MAX as usize) as u32,
                        std::ptr::null_mut(),
                        &mut pending.overlapped,
                    )
                } != 0;
                pending.finish(pipe.0, started, closed)
            });
            match written {
                Ok(written) if written > 0 => offset += written as usize,
                _ => return,
            }
        }
    }
}

/// Reason the connection failed.
#[derive(Debug)]
pub enum ConnectError {
    /// No active publisher.
    NoPublisher,
    /// The collector runs under a different user account.
    OtherUser,
    Io(io::Error),
}

/// Reads the capture stream without blocking.
pub struct Follower {
    pipe: OwnedHandle,
    buffer: Vec<u8>,
}

impl Follower {
    pub fn connect(names: &Names) -> Result<Self, ConnectError> {
        let name = wide(&names.pipe);
        // Allow identification only to prevent the collector from impersonating this process.
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_READ,
                0,
                std::ptr::null(),
                OPEN_EXISTING,
                SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                std::ptr::null_mut(),
            )
        };
        let pipe = match OwnedHandle::new(handle) {
            Ok(pipe) => pipe,
            Err(error) => {
                return Err(match unsafe { GetLastError() } {
                    ERROR_FILE_NOT_FOUND | ERROR_PIPE_BUSY => ConnectError::NoPublisher,
                    ERROR_ACCESS_DENIED => ConnectError::OtherUser,
                    _ => ConnectError::Io(error),
                });
            }
        };
        // Another user could have claimed the name to supply false readings.
        let mut server = 0u32;
        if unsafe { GetNamedPipeServerProcessId(pipe.0, &mut server) } == 0 {
            return Err(ConnectError::Io(io::Error::last_os_error()));
        }
        let own = process_user(None).map_err(ConnectError::Io)?;
        match process_user(Some(server)) {
            Ok(user) if user == own => {}
            _ => return Err(ConnectError::OtherUser),
        }
        Ok(Self {
            pipe,
            buffer: Vec::new(),
        })
    }

    /// Returns all complete messages. An error means the connection has ended or is unusable.
    pub fn poll(&mut self) -> io::Result<Vec<Message>> {
        let mut messages = Vec::new();
        let mut read_total = 0usize;
        while read_total < READ_PER_POLL {
            // Parse as data arrives so an invalid length closes the connection before the buffer
            // grows.
            messages.extend(take_messages(&mut self.buffer)?);
            let mut available = 0u32;
            let ok = unsafe {
                PeekNamedPipe(
                    self.pipe.0,
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null_mut(),
                    &mut available,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            if available == 0 {
                break;
            }
            let start = self.buffer.len();
            let take = (available.min(PIPE_BUFFER) as usize).min(READ_PER_POLL - read_total);
            self.buffer.resize(start + take, 0);
            let mut read = 0u32;
            let ok = unsafe {
                ReadFile(
                    self.pipe.0,
                    self.buffer[start..].as_mut_ptr(),
                    take as u32,
                    &mut read,
                    std::ptr::null_mut(),
                )
            };
            self.buffer.truncate(start + read as usize);
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            read_total += read as usize;
        }
        messages.extend(take_messages(&mut self.buffer)?);
        Ok(messages)
    }
}

/// Removes all complete messages from the front of the buffer.
fn take_messages(buffer: &mut Vec<u8>) -> io::Result<Vec<Message>> {
    let mut messages = Vec::new();
    while buffer.len() >= 4 {
        let prefix: [u8; 4] = buffer[..4].try_into().unwrap_or_default();
        let Some(length) = wire::body_length(prefix) else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "message too large",
            ));
        };
        if buffer.len() < 4 + length {
            break;
        }
        let message = wire::decode(&buffer[4..4 + length])
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "garbled message"))?;
        buffer.drain(..4 + length);
        messages.push(message);
    }
    Ok(messages)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn key(pid: u32) -> ProcKey {
        ProcKey { pid, start_time: 1 }
    }

    fn meta(pid: u32) -> ProcMeta {
        ProcMeta {
            key: key(pid),
            parent: None,
            parent_pid: 0,
            name: format!("p{pid}.exe"),
            session: 1,
            command: None,
            directory: None,
        }
    }

    fn frame(time_ms: u64, pid: u32) -> Frame {
        Frame {
            time_ms,
            interval_s: 1.0,
            usage: vec![(key(pid), ProcUsage::default())],
            ..Frame::default()
        }
    }

    fn tick(publisher: &Publisher, time_ms: u64, pid: u32) {
        publisher.publish(
            vec![meta(pid)],
            frame(time_ms, pid),
            vec![key(pid)],
            vec![(key(pid), ProcUsage::default())],
            Status::default(),
        );
    }

    /// Waits for `count` messages.
    fn receive(follower: &mut Follower, count: usize) -> Vec<Message> {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut messages = Vec::new();
        while messages.len() < count && Instant::now() < deadline {
            messages.extend(follower.poll().expect("Strom läuft"));
            std::thread::sleep(Duration::from_millis(10));
        }
        messages
    }

    fn wait_for_clients(publisher: &Publisher, count: usize) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while publisher.clients() != count && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(publisher.clients(), count);
    }

    #[test]
    fn a_follower_gets_hello_baseline_and_then_every_tick_once() {
        let names = Names::for_test("pipe-stream");
        let publisher = Publisher::start(&names, 7).unwrap();
        tick(&publisher, 1_000, 10);
        tick(&publisher, 2_000, 11);
        let mut follower = Follower::connect(&names).unwrap();
        wait_for_clients(&publisher, 1);
        tick(&publisher, 3_000, 12);
        let messages = receive(&mut follower, 3);
        let [
            Message::Hello(hello),
            Message::Baseline(baseline),
            Message::Tick(next),
        ] = messages.as_slice()
        else {
            panic!("unerwartete Folge: {messages:?}");
        };
        assert!(hello.compatible());
        assert_eq!(hello.stream, 7);
        assert_eq!(hello.pid, std::process::id());
        assert_eq!(baseline.seq, 2);
        assert_eq!(baseline.frames.len(), 2);
        assert_eq!(baseline.metas.len(), 2);
        assert_eq!(
            next.seq, 3,
            "genau der nächste Takt, ohne Lücke und ohne Doppel"
        );
        assert_eq!(next.frames[0].time_ms, 3_000);
    }

    #[test]
    fn a_second_publisher_cannot_take_the_name() {
        let names = Names::for_test("pipe-name");
        let _first = Publisher::start(&names, 1).unwrap();
        assert!(Publisher::start(&names, 2).is_err());
    }

    #[test]
    fn without_publisher_there_is_nothing_to_follow() {
        let names = Names::for_test("pipe-none");
        assert!(matches!(
            Follower::connect(&names),
            Err(ConnectError::NoPublisher)
        ));
    }

    #[test]
    fn a_follower_notices_when_the_publisher_ends() {
        let names = Names::for_test("pipe-end");
        let publisher = Publisher::start(&names, 1).unwrap();
        let mut follower = Follower::connect(&names).unwrap();
        wait_for_clients(&publisher, 1);
        receive(&mut follower, 2);
        drop(publisher);
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut ended = false;
        while !ended && Instant::now() < deadline {
            ended = follower.poll().is_err();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(ended);
    }

    #[test]
    fn a_slow_follower_is_disconnected_without_blocking_the_publisher() {
        let names = Names::for_test("pipe-slow");
        let publisher = Publisher::start(&names, 1).unwrap();
        let mut follower = Follower::connect(&names).unwrap();
        wait_for_clients(&publisher, 1);
        // Large unread ticks fill the pipe buffer and the queue.
        let started = Instant::now();
        for second in 0..200u64 {
            let usage: Vec<(ProcKey, ProcUsage)> = (0..5_000)
                .map(|pid| (key(pid), ProcUsage::default()))
                .collect();
            publisher.publish(
                Vec::new(),
                frame(second * 1000, 1),
                Vec::new(),
                usage,
                Status::default(),
            );
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "Veröffentlichen blockiert"
        );
        assert_eq!(publisher.clients(), 0, "der langsame Leser ist getrennt");
        // The disconnected reader must reconnect to get a new baseline.
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut ended = false;
        while !ended && Instant::now() < deadline {
            ended = follower.poll().is_err();
        }
        assert!(ended);
    }

    #[test]
    fn an_oversized_length_ends_the_connection_before_the_body_arrives() {
        let names = Names::for_test("pipe-oversized");
        let publisher = Publisher::start(&names, 1).unwrap();
        let mut follower = Follower::connect(&names).unwrap();
        wait_for_clients(&publisher, 1);
        receive(&mut follower, 2);
        // The pipe contains only the prefix of an oversized message.
        follower
            .buffer
            .extend_from_slice(&((wire::MAX_MESSAGE + 1) as u32).to_le_bytes());
        assert!(follower.poll().is_err());
        assert!(follower.buffer.len() <= 4);
    }

    #[test]
    fn a_status_without_frame_reaches_followers() {
        let names = Names::for_test("pipe-status");
        let publisher = Publisher::start(&names, 1).unwrap();
        tick(&publisher, 1_000, 10);
        let mut follower = Follower::connect(&names).unwrap();
        wait_for_clients(&publisher, 1);
        publisher.publish_status(Status {
            error: Some("broken".to_string()),
            ..Status::default()
        });
        let messages = receive(&mut follower, 3);
        let Some(Message::Tick(update)) = messages.last() else {
            panic!("{messages:?}");
        };
        assert!(update.frames.is_empty());
        assert_eq!(update.seq, 2);
        assert_eq!(update.status.error.as_deref(), Some("broken"));
        assert_eq!(update.live, vec![key(10)], "lebende Prozesse bleiben");
    }

    #[test]
    fn oversized_or_garbled_input_ends_the_connection() {
        let mut oversized = ((wire::MAX_MESSAGE + 1) as u32).to_le_bytes().to_vec();
        assert!(take_messages(&mut oversized).is_err());
        let mut garbled = vec![3, 0, 0, 0, 0xFF, 0xFF, 0xFF];
        assert!(take_messages(&mut garbled).is_err());
        // A partial message must wait for the remaining bytes.
        let whole = wire::encode(&Message::Tick(Update::default()));
        let mut half = whole[..whole.len() - 1].to_vec();
        assert!(take_messages(&mut half).unwrap().is_empty());
        half.push(*whole.last().unwrap());
        assert_eq!(take_messages(&mut half).unwrap().len(), 1);
        assert!(half.is_empty());
    }
}
