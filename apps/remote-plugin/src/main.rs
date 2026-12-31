//! Remote extension providing the hub for paired runners.
//!
//! Reads app requests from stdin and reports machines, snapshots and connection status on stdout.
//! The extension stores these files in `MON_PLUGIN_DATA`.
//!
//! - `hub.key` holds the hub key bound to the user account.
//! - `devices.txt` lists authorized devices.
//! - `remote.txt` sets `listen=address:port` (default `0.0.0.0:47811`).
//!
//! The device table maps each runner to a source. The device number doubles as the source ID and is
//! never reused.

use std::collections::HashSet;
use std::io::BufReader;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mon_plugin::protocol::{
    self, CONTRACT_MAJOR, CONTRACT_MINOR, FromPlugin, HistoryAnswer, Minute, RemoteDevice,
    RemoteRequest, RemoteState, SourceDescription, ToPlugin,
};
use mon_remote::devices::Devices;
use mon_remote::hub::{Event, Hub};
use mon_remote::identity::Identity;
use mon_wire::convert::HistoryChunk;
use mon_wire::messages::{HistoryKind, HistoryQuery};

const DEFAULT_LISTEN: &str = "0.0.0.0:47811";

enum Input {
    Host(ToPlugin),
    HostGone,
    Hub(Event),
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

/// Maps each distinct boot ID string to a unique number for the app.
fn boot_number(boot_id: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in boot_id.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// Reads the listen address from `remote.txt`, creating the file with the default if missing.
fn listen_address(dir: &Path) -> Result<SocketAddr, String> {
    let file = dir.join("remote.txt");
    let text = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(_) => {
            let text = format!(
                "# Address and port for runners. Change and turn the extension off and on.\nlisten={DEFAULT_LISTEN}\n"
            );
            let _ = std::fs::write(&file, &text);
            text
        }
    };
    let value = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("listen="))
        .unwrap_or(DEFAULT_LISTEN)
        .trim();
    value.parse().map_err(|_| {
        format!(
            "{}: listen={value} is not an address with port",
            file.display()
        )
    })
}

struct Remote {
    hub: Option<Hub>,
    error: Option<String>,
    invitation: Option<(String, Instant, u64)>,
    connected: HashSet<u32>,
}

impl Remote {
    fn start(dir: &Path, events: Sender<Event>) -> Self {
        let mut remote = Self {
            hub: None,
            error: None,
            invitation: None,
            connected: HashSet::new(),
        };
        let started = listen_address(dir).and_then(|listen| {
            let identity = Identity::load_or_create(&dir.join("hub.key"))?;
            let devices = Devices::load(dir.join("devices.txt"))
                .map_err(|error| format!("devices: {error}"))?;
            Hub::start(listen, &identity, devices, events)
        });
        match started {
            Ok(hub) => remote.hub = Some(hub),
            Err(error) => remote.error = Some(error),
        }
        remote
    }

    fn state(&mut self) -> RemoteState {
        if self
            .invitation
            .as_ref()
            .is_some_and(|(_, until, _)| Instant::now() > *until)
        {
            self.invitation = None;
        }
        let Some(hub) = &self.hub else {
            return RemoteState {
                error: self.error.clone(),
                ..RemoteState::default()
            };
        };
        let (admitted, pending) = hub.devices();
        let mut devices: Vec<RemoteDevice> = admitted
            .iter()
            .map(|device| RemoteDevice {
                id: device.id,
                name: device.name.clone(),
                os: device.os.clone(),
                key: device.pin.short(),
                pending: false,
                connected: self.connected.contains(&device.id),
                seen_ms: device.seen_ms,
            })
            .collect();
        devices.extend(pending.iter().map(|pending| RemoteDevice {
            id: pending.id,
            name: pending.name.clone(),
            os: pending.os.clone(),
            key: pending.pin.short(),
            pending: true,
            connected: false,
            seen_ms: 0,
        }));
        RemoteState {
            listening: Some(hub.address().to_string()),
            error: self.error.clone(),
            invitation: self.invitation.as_ref().map(|(text, _, _)| text.clone()),
            invitation_until_ms: self.invitation.as_ref().map_or(0, |(_, _, until)| *until),
            devices,
        }
    }

    fn handle(&mut self, request: RemoteRequest) {
        let Some(hub) = &self.hub else {
            return;
        };
        let result = match request {
            RemoteRequest::Invite => hub.invite().map(|invitation| {
                let validity = mon_remote::invitation::VALIDITY;
                self.invitation = Some((
                    invitation.to_text(),
                    Instant::now() + validity,
                    now_ms() + validity.as_millis() as u64,
                ));
            }),
            RemoteRequest::CancelInvitations => {
                hub.cancel_invitations();
                self.invitation = None;
                Ok(())
            }
            RemoteRequest::Confirm { device, accept } => hub.confirm(device, accept),
            RemoteRequest::Revoke { device } => hub.revoke(device),
            // The `history` handler replies separately from status updates.
            RemoteRequest::History { .. } => Ok(()),
        };
        self.error = result.err();
    }

    /// Forwards a history query to the runner. If disconnected, replies immediately with the
    /// reason.
    fn history(
        &self,
        device: u32,
        id: u64,
        from_ms: u64,
        to_ms: u64,
        overview: bool,
    ) -> Option<HistoryAnswer> {
        let query = HistoryQuery {
            id,
            from_ms,
            to_ms,
            kind: if overview {
                HistoryKind::Overview as i32
            } else {
                HistoryKind::Period as i32
            },
        };
        let result = match &self.hub {
            Some(hub) => hub.query_history(device, query),
            None => Err("not accepting computers".to_string()),
        };
        result.err().map(|note| HistoryAnswer {
            source: device,
            id,
            last: true,
            note,
            ..HistoryAnswer::default()
        })
    }
}

/// Encodes a history chunk for the app, halving it until each piece fits in a message. Only the
/// final piece carries `last` and the note.
fn pieces(answer: HistoryAnswer) -> Result<Vec<Vec<u8>>, String> {
    let message = FromPlugin::History(answer);
    protocol::check(&message)?;
    if let Ok(framed) = protocol::encode(&message) {
        return Ok(vec![framed]);
    }
    let FromPlugin::History(answer) = message else {
        return Err("not a history answer".to_string());
    };
    let (first, rest) = halve(answer).ok_or("a single entry is larger than a message")?;
    let mut framed = pieces(first)?;
    framed.extend(pieces(rest)?);
    Ok(framed)
}

/// Splits a chunk's ticks, process metadata or minute summaries in two. Returns `None` for a single
/// entry.
fn halve(mut answer: HistoryAnswer) -> Option<(HistoryAnswer, HistoryAnswer)> {
    let mut rest = HistoryAnswer {
        source: answer.source,
        id: answer.id,
        boot: answer.boot,
        last: answer.last,
        note: std::mem::take(&mut answer.note),
        ..HistoryAnswer::default()
    };
    answer.last = false;
    let entries = answer.frames.len() + answer.metas.len() + answer.minutes.len();
    if entries < 2 {
        return None;
    }
    if answer.frames.len() > 1 {
        rest.frames = answer.frames.split_off(answer.frames.len() / 2);
    } else if answer.metas.len() > 1 {
        rest.metas = answer.metas.split_off(answer.metas.len() / 2);
    } else if answer.minutes.len() > 1 {
        rest.minutes = answer.minutes.split_off(answer.minutes.len() / 2);
    } else if !answer.frames.is_empty() {
        rest.frames = std::mem::take(&mut answer.frames);
    } else {
        rest.metas = std::mem::take(&mut answer.metas);
    }
    Some((answer, rest))
}

/// Part of a history response to the app.
fn history_answer(device: u32, chunk: HistoryChunk) -> HistoryAnswer {
    HistoryAnswer {
        source: device,
        id: chunk.id,
        boot: if chunk.boot_id.is_empty() {
            0
        } else {
            boot_number(&chunk.boot_id)
        },
        frames: chunk.frames,
        metas: chunk.metas,
        minutes: chunk
            .buckets
            .into_iter()
            .map(|bucket| Minute {
                time_ms: bucket.time_ms,
                cpu_percent: bucket.cpu_percent,
                memory_percent: bucket.memory_percent,
            })
            .collect(),
        last: chunk.last,
        note: chunk.note,
    }
}

/// Only this thread writes to the app over stdout.
struct Output(std::io::StdoutLock<'static>);

impl Output {
    fn write(&mut self, framed: &[u8]) -> bool {
        std::io::Write::write_all(&mut self.0, framed)
            .and_then(|()| std::io::Write::flush(&mut self.0))
            .is_ok()
    }

    fn send(&mut self, message: &FromPlugin) -> bool {
        protocol::encode(message).is_ok_and(|framed| self.write(&framed))
    }
}

fn main() {
    let (inputs, received) = channel();
    let from_host = inputs.clone();
    std::thread::spawn(move || {
        let mut input = BufReader::new(std::io::stdin());
        while let Ok(message) = protocol::read::<ToPlugin>(&mut input) {
            if from_host.send(Input::Host(message)).is_err() {
                return;
            }
        }
        let _ = from_host.send(Input::HostGone);
    });
    let mut output = Output(std::io::stdout().lock());

    match received.recv() {
        Ok(Input::Host(ToPlugin::Hello { major, .. })) if major == CONTRACT_MAJOR => {}
        _ => return,
    }
    output.send(&FromPlugin::Hello {
        major: CONTRACT_MAJOR,
        minor: CONTRACT_MINOR,
        id: "remote".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
    });

    let dir = std::env::var_os(protocol::DATA_DIR)
        .map(PathBuf::from)
        .unwrap_or_default();
    let (events, hub_events) = channel();
    let forward = inputs.clone();
    std::thread::spawn(move || {
        for event in hub_events {
            if forward.send(Input::Hub(event)).is_err() {
                return;
            }
        }
    });
    let mut remote = if dir.as_os_str().is_empty() {
        Remote {
            hub: None,
            error: Some("no data folder from the app".to_string()),
            invitation: None,
            connected: HashSet::new(),
        }
    } else {
        Remote::start(&dir, events)
    };
    if !output.send(&FromPlugin::Remote(remote.state())) {
        return;
    }
    let mut invitation_shown = remote.invitation.is_some();
    loop {
        let input = match received.recv_timeout(Duration::from_secs(1)) {
            Ok(input) => input,
            Err(RecvTimeoutError::Timeout) => {
                // Clear expired invitations even if no more events arrive.
                if invitation_shown && remote.state().invitation.is_none() {
                    invitation_shown = false;
                    output.send(&FromPlugin::Remote(remote.state()));
                }
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let sent = match input {
            Input::HostGone | Input::Host(ToPlugin::Shutdown) => return,
            // The host sends lists of agents only to extensions that ask for them.
            Input::Host(ToPlugin::Hello { .. } | ToPlugin::Agents(_)) => true,
            Input::Host(ToPlugin::Health { id }) => output.send(&FromPlugin::Health { id }),
            Input::Host(ToPlugin::Remote(RemoteRequest::History {
                device,
                id,
                from_ms,
                to_ms,
                overview,
            })) => match remote.history(device, id, from_ms, to_ms, overview) {
                Some(answer) => output.send(&FromPlugin::History(answer)),
                None => true,
            },
            Input::Host(ToPlugin::Remote(request)) => {
                remote.handle(request);
                output.send(&FromPlugin::Remote(remote.state()))
            }
            Input::Hub(Event::Devices) => output.send(&FromPlugin::Remote(remote.state())),
            Input::Hub(Event::Connected { id, hello }) => {
                let hello = *hello;
                remote.connected.insert(id);
                output.send(&FromPlugin::Source(SourceDescription {
                    index: id,
                    name: hello.name,
                    os: hello.os,
                    boot: boot_number(&hello.boot_id),
                    capabilities: hello.capabilities,
                    platform: hello.platform,
                    cpu_name: hello.cpu_name.filter(|name| !name.trim().is_empty()),
                    // Older runners report only one GPU.
                    gpu_names: if hello.gpu_names.is_empty() {
                        hello
                            .gpu_name
                            .filter(|name| !name.trim().is_empty())
                            .into_iter()
                            .collect()
                    } else {
                        hello.gpu_names
                    },
                })) && output.send(&FromPlugin::Remote(remote.state()))
            }
            Input::Hub(Event::Update { id, update, queued }) => {
                let message = FromPlugin::Update {
                    source: id,
                    baseline: update.baseline,
                    update: mon_ipc::wire::Update {
                        seq: update.seq,
                        metas: update.metas,
                        frames: update.frames,
                        live: update.live,
                        usage: update.usage,
                        status: mon_ipc::wire::Status::default(),
                    },
                };
                // Validate the full app protocol here so invalid data disconnects only the
                // offending runner.
                let framed = protocol::check(&message)
                    .map_err(|error| error.to_string())
                    .and_then(|()| protocol::encode(&message).map_err(|error| error.to_string()));
                let sent = match framed {
                    Ok(framed) => output.write(&framed),
                    Err(reason) => {
                        if let Some(hub) = &remote.hub {
                            hub.disconnect(id, &format!("invalid data: {reason}"));
                        }
                        true
                    }
                };
                // Only now is the queue slot free.
                drop(queued);
                sent
            }
            Input::Hub(Event::Disconnected { id, reason }) => {
                remote.connected.remove(&id);
                output.send(&FromPlugin::Offline { source: id, reason })
                    && output.send(&FromPlugin::Remote(remote.state()))
            }
            Input::Hub(Event::History { id, chunk, queued }) => {
                let query = chunk.id;
                // End the query with an explanation if a chunk violates the app protocol.
                let sent = match pieces(history_answer(id, chunk)) {
                    Ok(pieces) => pieces.iter().all(|framed| output.write(framed)),
                    Err(reason) => output.send(&FromPlugin::History(HistoryAnswer {
                        source: id,
                        id: query,
                        last: true,
                        note: format!("part not accepted: {reason}"),
                        ..HistoryAnswer::default()
                    })),
                };
                drop(queued);
                sent
            }
        };
        invitation_shown = remote.invitation.is_some();
        if !sent {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_listen_address_has_a_default_file_and_is_checked() {
        let dir = std::env::temp_dir().join(format!("mon-remote-plugin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(
            listen_address(&dir).unwrap(),
            DEFAULT_LISTEN.parse().unwrap()
        );
        assert!(dir.join("remote.txt").exists());
        std::fs::write(dir.join("remote.txt"), "listen=192.168.1.5:5000\n").unwrap();
        assert_eq!(
            listen_address(&dir).unwrap(),
            "192.168.1.5:5000".parse().unwrap()
        );
        std::fs::write(dir.join("remote.txt"), "listen=nonsense\n").unwrap();
        assert!(listen_address(&dir).is_err());
        assert_ne!(boot_number("a"), boot_number("b"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The app receives oversized chunks in full across multiple messages.
    #[test]
    fn a_part_larger_than_a_message_arrives_in_pieces() {
        let frame = |time_ms| mon_model::Frame {
            time_ms,
            usage: (0..2000)
                .map(|pid| {
                    (
                        mon_model::ProcKey { pid, start_time: 0 },
                        mon_model::ProcUsage::default(),
                    )
                })
                .collect(),
            ..mon_model::Frame::default()
        };
        let answer = HistoryAnswer {
            source: 2,
            id: 5,
            boot: 9,
            frames: (0..40).map(frame).collect(),
            minutes: vec![Minute::default(); 3],
            last: true,
            note: "answer cut at 8 MiB".to_string(),
            ..HistoryAnswer::default()
        };
        assert!(protocol::encode(&FromPlugin::History(answer.clone())).is_err());
        let framed = pieces(answer).unwrap();
        assert!(framed.len() > 1);
        let decoded: Vec<HistoryAnswer> = framed
            .iter()
            .map(
                |bytes| match protocol::read(&mut bytes.as_slice()).unwrap() {
                    FromPlugin::History(piece) => piece,
                    other => panic!("{other:?}"),
                },
            )
            .collect();
        let (last, rest) = decoded.split_last().unwrap();
        assert!(last.last && last.note == "answer cut at 8 MiB");
        assert!(
            rest.iter()
                .all(|piece| !piece.last && piece.note.is_empty())
        );
        assert!(decoded.iter().all(|piece| piece.id == 5 && piece.boot == 9));
        let times: Vec<u64> = decoded
            .iter()
            .flat_map(|piece| piece.frames.iter().map(|frame| frame.time_ms))
            .collect();
        assert_eq!(times, (0..40).collect::<Vec<_>>());
        assert_eq!(
            decoded
                .iter()
                .map(|piece| piece.minutes.len())
                .sum::<usize>(),
            3
        );
    }
}
