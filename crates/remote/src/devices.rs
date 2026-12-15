//! The hub's device table maps authorized keys to computers.
//!
//! Redeeming a token creates a pairing request. Data transfer requires approval on the
//! host computer. The hub stores approvals on disk across restarts.
//! After [`LAPSE`] without a connection, a device must pair again. Each authorized connection
//! renews the deadline. Device IDs are never reused, so a new device cannot inherit another
//! device's history.

use std::io;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::identity::Pin;

/// Maximum time an approved device can remain disconnected.
pub const LAPSE: Duration = Duration::from_secs(90 * 24 * 3600);
/// How long a pending device can wait for approval.
pub const PENDING: Duration = Duration::from_secs(10 * 60);
/// Maximum number of approved and pending devices combined.
pub const MAX_DEVICES: usize = 8;
const MAX_FIELD: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub id: u32,
    pub pin: Pin,
    pub name: String,
    pub os: String,
    pub added_ms: u64,
    pub seen_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pending {
    pub id: u32,
    pub pin: Pin,
    pub name: String,
    pub os: String,
    pub until: Instant,
}

/// Current authorization status of a device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Standing {
    Admitted(u32),
    Pending,
    /// Unknown, revoked or expired.
    NotAdmitted,
}

pub struct Devices {
    file: Option<PathBuf>,
    admitted: Vec<Device>,
    pending: Vec<Pending>,
    next_id: u32,
    /// Revoked in memory. Block access for this run and remove the entry on the next successful
    /// save.
    revoking: Vec<u32>,
}

/// Device names come from the device itself. Keep only visible characters on one line and
/// truncate the result.
fn field(text: &str) -> String {
    text.chars()
        .filter(|char| !char.is_control())
        .take(MAX_FIELD)
        .collect()
}

impl Devices {
    /// In-memory table for tests.
    pub fn in_memory() -> Self {
        Self {
            file: None,
            admitted: Vec::new(),
            pending: Vec::new(),
            next_id: 1,
            revoking: Vec::new(),
        }
    }

    /// Reads the table. A missing file means an empty table. Fail on unreadable files to avoid
    /// authorizing the wrong devices.
    pub fn load(file: PathBuf) -> io::Result<Self> {
        let mut devices = Self {
            file: Some(file.clone()),
            ..Self::in_memory()
        };
        let text = match std::fs::read_to_string(&file) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(devices),
            Err(error) => return Err(error),
        };
        let invalid = |line: &str| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{}: {line}", file.display()),
            )
        };
        for line in text.lines().filter(|line| !line.trim().is_empty()) {
            let fields: Vec<&str> = line.split('\t').collect();
            match fields.as_slice() {
                ["format", "1"] => {}
                ["next", next] => devices.next_id = next.parse().map_err(|_| invalid(line))?,
                ["device", id, pin, added, seen, name, os] => devices.admitted.push(Device {
                    id: id.parse().map_err(|_| invalid(line))?,
                    pin: Pin::parse_hex(pin).ok_or_else(|| invalid(line))?,
                    added_ms: added.parse().map_err(|_| invalid(line))?,
                    seen_ms: seen.parse().map_err(|_| invalid(line))?,
                    name: field(name),
                    os: field(os),
                }),
                _ => return Err(invalid(line)),
            }
        }
        let highest = devices.admitted.iter().map(|device| device.id).max();
        devices.next_id = devices.next_id.max(highest.map_or(1, |id| id + 1));
        Ok(devices)
    }

    /// Writes a table. Update in-memory state only after the write succeeds.
    fn save(&self, admitted: &[Device], next_id: u32) -> io::Result<()> {
        let Some(file) = &self.file else {
            return Ok(());
        };
        let mut text = format!("format\t1\nnext\t{next_id}\n");
        for device in admitted
            .iter()
            .filter(|device| !self.revoking.contains(&device.id))
        {
            text.push_str(&format!(
                "device\t{}\t{}\t{}\t{}\t{}\t{}\n",
                device.id,
                device.pin.to_hex(),
                device.added_ms,
                device.seen_ms,
                device.name,
                device.os
            ));
        }
        let temporary = file.with_extension("new");
        let _ = std::fs::remove_file(&temporary);
        crate::keystore::write_private(&temporary, text.as_bytes())?;
        std::fs::rename(&temporary, file)
    }

    fn lapsed(device: &Device, now_ms: u64) -> bool {
        now_ms.saturating_sub(device.seen_ms) > LAPSE.as_millis() as u64
    }

    /// Applies a saved table, completing all pending revocations.
    fn commit(&mut self, admitted: Vec<Device>, next_id: u32) -> io::Result<()> {
        self.save(&admitted, next_id)?;
        let revoked = std::mem::take(&mut self.revoking);
        self.admitted = admitted
            .into_iter()
            .filter(|device| !revoked.contains(&device.id))
            .collect();
        self.next_id = next_id;
        Ok(())
    }

    pub fn standing(&self, pin: &Pin, now: Instant, now_ms: u64) -> Standing {
        if let Some(device) = self.admitted.iter().find(|device| device.pin == *pin)
            && !self.revoking.contains(&device.id)
            && !Self::lapsed(device, now_ms)
        {
            return Standing::Admitted(device.id);
        }
        if self
            .pending
            .iter()
            .any(|pending| pending.pin == *pin && pending.until >= now)
        {
            return Standing::Pending;
        }
        Standing::NotAdmitted
    }

    /// Reserves a new ID for a pairing request, discarding expired requests and replacing any
    /// pending request for the same key. Only [`Self::confirm`] replaces an existing approval.
    pub fn add_pending(
        &mut self,
        pin: Pin,
        name: &str,
        os: &str,
        now: Instant,
    ) -> Result<u32, String> {
        let mut pending: Vec<Pending> = self
            .pending
            .iter()
            .filter(|known| known.until >= now && known.pin != pin)
            .cloned()
            .collect();
        let others = self
            .admitted
            .iter()
            .filter(|device| device.pin != pin && !self.revoking.contains(&device.id))
            .count();
        if others + pending.len() >= MAX_DEVICES {
            return Err(format!("at most {MAX_DEVICES} computers"));
        }
        // Save the next ID first. If saving fails, pending requests and revocations stay intact.
        let id = self.next_id;
        self.commit(self.admitted.clone(), id + 1)
            .map_err(|error| error.to_string())?;
        pending.push(Pending {
            id,
            pin,
            name: field(name),
            os: field(os),
            until: now + PENDING,
        });
        self.pending = pending;
        Ok(id)
    }

    /// Confirms a device on the host computer so it can send data. Persist the approval first. On
    /// failure, the device remains pending.
    pub fn confirm(&mut self, id: u32, now: Instant, now_ms: u64) -> Result<(), String> {
        let position = self
            .pending
            .iter()
            .position(|pending| pending.id == id && pending.until >= now)
            .ok_or("no such request, or it expired")?;
        let pending = &self.pending[position];
        let mut admitted = self.admitted.clone();
        admitted.retain(|device| device.pin != pending.pin);
        admitted.push(Device {
            id: pending.id,
            pin: pending.pin,
            name: pending.name.clone(),
            os: pending.os.clone(),
            added_ms: now_ms,
            seen_ms: now_ms,
        });
        self.commit(admitted, self.next_id)
            .map_err(|error| format!("could not save the computer: {error}"))?;
        self.pending.remove(position);
        Ok(())
    }

    pub fn reject(&mut self, id: u32) {
        self.pending.retain(|pending| pending.id != id);
    }

    /// Revokes access immediately. Report success only after saving the change. Until then, keep
    /// the device blocked for this run and retry the save on each attempt.
    pub fn revoke(&mut self, id: u32) -> Result<Option<Pin>, String> {
        let Some(device) = self.admitted.iter().find(|device| device.id == id).cloned() else {
            self.reject(id);
            return Ok(None);
        };
        if !self.revoking.contains(&id) {
            self.revoking.push(id);
        }
        self.commit(self.admitted.clone(), self.next_id)
            .map_err(|error| {
                format!(
                    "access is blocked until this program ends, but could not be saved: {error}"
                )
            })?;
        Ok(Some(device.pin))
    }

    /// An authorized connection renews the deadline.
    pub fn seen(&mut self, id: u32, now_ms: u64) {
        let mut admitted = self.admitted.clone();
        if let Some(device) = admitted.iter_mut().find(|device| device.id == id) {
            device.seen_ms = now_ms;
            let _ = self.commit(admitted, self.next_id);
        }
    }

    pub fn is_admitted(&self, id: u32) -> bool {
        self.admitted
            .iter()
            .any(|device| device.id == id && !self.revoking.contains(&id))
    }

    /// Approved devices excluding blocked entries.
    pub fn admitted(&self) -> Vec<Device> {
        self.admitted
            .iter()
            .filter(|device| !self.revoking.contains(&device.id))
            .cloned()
            .collect()
    }

    pub fn pending(&self, now: Instant) -> Vec<Pending> {
        self.pending
            .iter()
            .filter(|pending| pending.until >= now)
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_device_is_admitted_only_after_confirmation_and_stays_revoked() {
        let dir = std::env::temp_dir().join(format!("mon-devices-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("devices.txt");
        let now = Instant::now();
        let day_ms = 24 * 3600 * 1000;
        let mut devices = Devices::load(file.clone()).unwrap();
        let pin = Pin([1; 32]);
        assert_eq!(devices.standing(&pin, now, 0), Standing::NotAdmitted);
        let id = devices
            .add_pending(pin, "server\tname\n", "Ubuntu", now)
            .unwrap();
        assert_eq!(devices.standing(&pin, now, 0), Standing::Pending);
        assert_eq!(
            devices.pending(now)[0].name,
            "servername",
            "keine Steuerzeichen"
        );
        devices.confirm(id, now, day_ms).unwrap();
        assert_eq!(devices.standing(&pin, now, day_ms), Standing::Admitted(id));

        // Approval and the device ID survive a restart.
        let mut devices = Devices::load(file.clone()).unwrap();
        assert_eq!(devices.standing(&pin, now, day_ms), Standing::Admitted(id));
        // Inactivity beyond the deadline expires approval. A connection renews it.
        let later = day_ms + LAPSE.as_millis() as u64 + 1;
        assert_eq!(devices.standing(&pin, now, later), Standing::NotAdmitted);
        devices.seen(id, later - 1000);
        assert_eq!(devices.standing(&pin, now, later), Standing::Admitted(id));

        assert_eq!(devices.revoke(id).unwrap(), Some(pin));
        assert_eq!(devices.standing(&pin, now, day_ms), Standing::NotAdmitted);
        let mut devices = Devices::load(file.clone()).unwrap();
        assert_eq!(devices.standing(&pin, now, day_ms), Standing::NotAdmitted);
        // Pairing again assigns a new ID.
        let again = devices.add_pending(pin, "server", "Ubuntu", now).unwrap();
        assert!(again > id);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_revocation_that_cannot_be_saved_stays_in_force_and_is_never_reported_done() {
        let dir = std::env::temp_dir().join(format!("mon-devices-fail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("devices.txt");
        let now = Instant::now();
        let pin = Pin([7; 32]);
        let mut devices = Devices::load(file.clone()).unwrap();
        let id = devices.add_pending(pin, "server", "Linux", now).unwrap();
        devices.confirm(id, now, 1000).unwrap();
        // A directory at the new file's path forces the save to fail.
        std::fs::create_dir(file.with_extension("new")).unwrap();
        assert!(devices.revoke(id).is_err());
        assert_eq!(
            devices.standing(&pin, now, 1000),
            Standing::NotAdmitted,
            "gesperrt"
        );
        assert!(devices.revoke(id).is_err(), "kein Erfolg ohne Speichern");
        assert!(devices.admitted().is_empty());
        assert_eq!(
            Devices::load(file.clone())
                .unwrap()
                .standing(&pin, now, 1000),
            Standing::Admitted(id),
            "noch gespeichert, und so gemeldet"
        );
        // The next successful save completes the revocation, even if another change triggers it.
        std::fs::remove_dir(file.with_extension("new")).unwrap();
        let other = Pin([8; 32]);
        let second = devices.add_pending(other, "nas", "UGOS", now).unwrap();
        assert_eq!(
            Devices::load(file.clone())
                .unwrap()
                .standing(&pin, now, 1000),
            Standing::NotAdmitted
        );
        assert_eq!(devices.revoke(id).unwrap(), None, "schon erledigt");
        // A failed save cannot grant access.
        std::fs::create_dir(file.with_extension("new")).unwrap();
        assert!(devices.confirm(second, now, 1000).is_err());
        assert_eq!(devices.standing(&other, now, 1000), Standing::Pending);
        std::fs::remove_dir(file.with_extension("new")).unwrap();
        devices.confirm(second, now, 1000).unwrap();
        assert_eq!(
            Devices::load(file.clone())
                .unwrap()
                .standing(&other, now, 1000),
            Standing::Admitted(second)
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_failed_new_pairing_of_a_revoked_key_keeps_the_revocation() {
        let dir = std::env::temp_dir().join(format!("mon-devices-repair-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("devices.txt");
        let now = Instant::now();
        let pin = Pin([5; 32]);
        let mut devices = Devices::load(file.clone()).unwrap();
        let id = devices.add_pending(pin, "server", "Linux", now).unwrap();
        devices.confirm(id, now, 1000).unwrap();
        std::fs::create_dir(file.with_extension("new")).unwrap();
        assert!(devices.revoke(id).is_err());
        // A failed save during a new invitation leaves the table unchanged.
        assert!(devices.add_pending(pin, "server", "Linux", now).is_err());
        assert!(devices.pending(now).is_empty());
        assert_eq!(devices.standing(&pin, now, 1000), Standing::NotAdmitted);
        assert!(devices.revoke(id).is_err(), "der Widerruf steht noch aus");
        std::fs::remove_dir(file.with_extension("new")).unwrap();
        assert_eq!(devices.revoke(id).unwrap(), Some(pin));
        assert_eq!(
            Devices::load(file.clone())
                .unwrap()
                .standing(&pin, now, 1000),
            Standing::NotAdmitted
        );
        // A successful invitation replaces the old entry only after confirmation.
        let again = devices.add_pending(pin, "server", "Linux", now).unwrap();
        assert_eq!(devices.standing(&pin, now, 1000), Standing::Pending);
        devices.confirm(again, now, 1000).unwrap();
        assert_eq!(
            Devices::load(file.clone())
                .unwrap()
                .standing(&pin, now, 1000),
            Standing::Admitted(again)
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn requests_expire_are_limited_and_a_broken_table_is_an_error() {
        let now = Instant::now();
        let mut devices = Devices::in_memory();
        let id = devices.add_pending(Pin([2; 32]), "a", "b", now).unwrap();
        assert!(
            devices
                .confirm(id, now + PENDING + Duration::from_secs(1), 0)
                .is_err()
        );
        assert_eq!(
            devices.standing(&Pin([2; 32]), now + PENDING + Duration::from_secs(1), 0),
            Standing::NotAdmitted
        );
        // A pending device counts toward the limit until its deadline passes.
        for index in 0..MAX_DEVICES as u8 - 1 {
            devices
                .add_pending(Pin([10 + index; 32]), "x", "y", now)
                .unwrap();
        }
        assert!(devices.add_pending(Pin([99; 32]), "x", "y", now).is_err());

        let file = std::env::temp_dir().join(format!("mon-devices-bad-{}.txt", std::process::id()));
        std::fs::write(&file, "format\t1\ndevice\tbroken\n").unwrap();
        assert!(Devices::load(file.clone()).is_err());
        std::fs::remove_file(file).unwrap();
    }
}
