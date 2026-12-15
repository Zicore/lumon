//! Identifies what blocks an unresponsive thread by inspecting its wait chain directly.

use std::sync::{Mutex, PoisonError};

use windows_sys::Win32::System::Diagnostics::Debug::{
    CloseThreadWaitChainSession, GetThreadWaitChain, OpenThreadWaitChainSession,
    WAITCHAIN_NODE_INFO, WCT_MAX_NODE_COUNT, WCT_OUT_OF_PROC_FLAG, WctThreadType,
};

/// Two concurrent sessions in one process crash `advapi32` on a write to address 0x14. See the
/// regression test below.
static SESSION: Mutex<()> = Mutex::new(());

/// Process at the end of the wait chain, if different from the waiting process.
pub fn blocking_process(thread_id: u32, own_pid: u32) -> Option<u32> {
    let _exclusive = SESSION.lock().unwrap_or_else(PoisonError::into_inner);
    let session = unsafe { OpenThreadWaitChainSession(0, None) };
    if session.is_null() {
        return None;
    }
    let mut nodes: [WAITCHAIN_NODE_INFO; WCT_MAX_NODE_COUNT as usize] =
        unsafe { std::mem::zeroed() };
    let mut count = WCT_MAX_NODE_COUNT;
    let mut cycle = 0;
    let ok = unsafe {
        GetThreadWaitChain(
            session,
            0,
            WCT_OUT_OF_PROC_FLAG,
            thread_id,
            &mut count,
            nodes.as_mut_ptr(),
            &mut cycle,
        )
    };
    unsafe { CloseThreadWaitChainSession(session) };
    if ok == 0 {
        return None;
    }
    nodes[..count as usize]
        .iter()
        .rev()
        .filter(|node| node.ObjectType == WctThreadType)
        .map(|node| unsafe { node.Anonymous.ThreadObject.ProcessId })
        .find(|pid| *pid != own_pid && *pid != 0)
}

#[cfg(test)]
mod tests {
    use super::blocking_process;
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;
    use std::time::Duration;
    use windows_sys::Win32::System::Threading::{
        GetCurrentThreadId, INFINITE, WaitForSingleObject,
    };

    #[test]
    fn finds_the_process_a_thread_is_waiting_for() {
        let mut child = std::process::Command::new("cmd")
            .args(["/c", "ping -n 10 127.0.0.1 >NUL"])
            .creation_flags(0x0800_0000)
            .spawn()
            .expect("Kind");
        let child_pid = child.id();
        let handle = child.as_raw_handle() as usize;
        let (sender, receiver) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn(move || {
            sender
                .send(unsafe { GetCurrentThreadId() })
                .expect("senden");
            unsafe { WaitForSingleObject(handle as *mut core::ffi::c_void, INFINITE) };
        });
        let thread_id = receiver.recv().expect("Thread-ID");
        std::thread::sleep(Duration::from_millis(300));

        let blocker = blocking_process(thread_id, std::process::id());
        let _ = child.kill();
        let _ = child.wait();
        let _ = waiter.join();
        assert_eq!(blocker, Some(child_pid));
    }

    #[test]
    fn stays_stable_when_used_from_many_threads() {
        // Serialize sessions to prevent the Windows API from crashing.
        let own = std::process::id();
        let threads: Vec<_> = (0..8)
            .map(|_| {
                std::thread::spawn(move || {
                    for _ in 0..30 {
                        let _ = blocking_process(unsafe { GetCurrentThreadId() }, own);
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().expect("Thread");
        }
    }

    #[test]
    fn unknown_thread_gives_no_answer() {
        assert_eq!(blocking_process(0, 1), None);
    }
}
