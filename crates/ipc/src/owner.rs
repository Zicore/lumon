//! Capture ownership on this host.
//!
//! Only the mutex owner may start a collector. The kernel releases the mutex if the owner exits or
//! crashes. A broken stream, a version mismatch or a slow reader cannot establish that ownership
//! has ended.

use std::io;
use std::marker::PhantomData;

use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, GetLastError, WAIT_ABANDONED, WAIT_OBJECT_0,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateMutexW, ReleaseMutex, SetEvent, WaitForSingleObject,
};

use crate::Names;
use crate::win::{OwnedHandle, UserOnly, wide};

/// Outcome of an attempt to acquire capture ownership.
pub enum Acquire {
    Owned(CaptureOwnership),
    /// Another process owns capture.
    Taken,
    /// Another user owns the mutex. This process cannot read that user's capture.
    Denied,
}

/// Grants capture rights. The acquiring thread owns the mutex, so the guard stays on that thread
/// and releases the mutex there.
pub struct CaptureOwnership {
    handle: OwnedHandle,
    _thread: PhantomData<*const ()>,
}

impl CaptureOwnership {
    pub fn try_acquire(names: &Names) -> io::Result<Acquire> {
        let security = UserOnly::new()?;
        let name = wide(&names.capture);
        let handle = unsafe { CreateMutexW(&security.attributes, 0, name.as_ptr()) };
        if handle.is_null() {
            return match unsafe { GetLastError() } {
                ERROR_ACCESS_DENIED => Ok(Acquire::Denied),
                _ => Err(io::Error::last_os_error()),
            };
        }
        let handle = OwnedHandle(handle);
        match unsafe { WaitForSingleObject(handle.0, 0) } {
            // Acquiring an abandoned mutex also grants ownership. The previous owner is gone.
            WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(Acquire::Owned(Self {
                handle,
                _thread: PhantomData,
            })),
            _ => Ok(Acquire::Taken),
        }
    }
}

impl Drop for CaptureOwnership {
    fn drop(&mut self) {
        unsafe { ReleaseMutex(self.handle.0) };
    }
}

/// Requests to relinquish capture, e.g. from an elevated app or a different version.
pub struct Handover {
    event: OwnedHandle,
}

impl Handover {
    pub fn open(names: &Names) -> io::Result<Self> {
        let security = UserOnly::new()?;
        let name = wide(&names.handover);
        // An auto-reset event lets the owner observe each signal only once.
        let event = unsafe { CreateEventW(&security.attributes, 0, 0, name.as_ptr()) };
        Ok(Self {
            event: OwnedHandle::new(event)?,
        })
    }

    /// Asks the current owner to relinquish capture.
    pub fn request(&self) {
        unsafe { SetEvent(self.event.0) };
    }

    /// Checks for a pending request and consumes it.
    pub fn requested(&self) -> bool {
        unsafe { WaitForSingleObject(self.event.0, 0) == WAIT_OBJECT_0 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_of_two_candidates_captures() {
        let names = Names::for_test("owner-two");
        let Acquire::Owned(first) = CaptureOwnership::try_acquire(&names).unwrap() else {
            panic!("der erste bekommt die Erfassung");
        };
        // Another thread simulates a second process trying to start capture.
        let names_second = names.clone();
        let second = std::thread::spawn(move || {
            matches!(
                CaptureOwnership::try_acquire(&names_second).unwrap(),
                Acquire::Taken
            )
        })
        .join()
        .unwrap();
        assert!(second, "zweiter Kandidat erfasst nicht");
        drop(first);
        let names_third = names.clone();
        let third = std::thread::spawn(move || {
            matches!(
                CaptureOwnership::try_acquire(&names_third).unwrap(),
                Acquire::Owned(_)
            )
        })
        .join()
        .unwrap();
        assert!(third, "nach der Abgabe übernimmt der nächste");
    }

    #[test]
    fn an_ended_owner_frees_the_capture() {
        let names = Names::for_test("owner-ended");
        let names_owner = names.clone();
        // Exiting the thread without releasing the mutex simulates a collector crash.
        std::thread::spawn(move || {
            let owned = CaptureOwnership::try_acquire(&names_owner).unwrap();
            std::mem::forget(owned);
        })
        .join()
        .unwrap();
        assert!(matches!(
            CaptureOwnership::try_acquire(&names).unwrap(),
            Acquire::Owned(_)
        ));
    }

    #[test]
    fn a_handover_request_is_seen_once() {
        let names = Names::for_test("handover");
        let owner = Handover::open(&names).unwrap();
        let requester = Handover::open(&names).unwrap();
        assert!(!owner.requested());
        requester.request();
        assert!(owner.requested());
        assert!(!owner.requested());
    }
}
