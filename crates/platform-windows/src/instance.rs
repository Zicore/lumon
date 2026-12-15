//! Coordination between the app and the background process, including startup at logon.

use std::path::Path;
use std::time::{Duration, Instant};

use mon_model::ProcKey;

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, GetLastError, HANDLE,
    WAIT_OBJECT_0,
};
use windows_sys::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateMutexW, OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE, SetEvent,
    WaitForSingleObject,
};

const LOCK_NAME: &str = "Local\\monitor-app-recorder";
const APP_LOCK_NAME: &str = "Local\\monitor-app-window";
const DAEMON_LOCK_NAME: &str = "Local\\monitor-app-background";
const FLUSH_EVENT_NAME: &str = "Local\\monitor-app-flush";
const STOP_EVENT_NAME: &str = "Local\\monitor-app-background-stop";
const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const RUN_VALUE: &str = "monitor-app-recorder";

/// Window title used by the app and the background process to find each other.
pub const WINDOW_TITLE: &str = "Lumon";
/// Keyboard shortcut as displayed in the UI.
pub const HOTKEY_TEXT: &str = "Ctrl+Alt+Shift+M";
const HOTKEY_RETRY_MS: u32 = 30_000;
const LOCK_RETRY: Duration = Duration::from_millis(100);

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

/// The holder of this object writes the recording. The kernel releases it even after a crash.
pub struct RecorderLock(HANDLE);

// The handle is used only for closing.
unsafe impl Send for RecorderLock {}

impl RecorderLock {
    pub fn try_acquire() -> Option<Self> {
        Self::acquire_named(LOCK_NAME)
    }

    /// Ensures a single background process even while it waits.
    pub fn try_acquire_background() -> Option<Self> {
        Self::acquire_named(DAEMON_LOCK_NAME)
    }

    /// Waits for the previous holder to release the lock.
    pub fn wait_for(interval: Duration) -> Self {
        loop {
            if let Some(lock) = Self::try_acquire() {
                return lock;
            }
            std::thread::sleep(interval);
        }
    }

    fn acquire_named(name: &str) -> Option<Self> {
        let name = wide(name);
        let handle = unsafe { CreateMutexW(std::ptr::null(), 1, name.as_ptr()) };
        if handle.is_null() {
            return None;
        }
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            unsafe { CloseHandle(handle) };
            return None;
        }
        Some(Self(handle))
    }
}

impl Drop for RecorderLock {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

/// Flush requests for the recording process. When the app opens, the most recent seconds may
/// still be buffered in the other process.
pub struct FlushRequests(HANDLE);

// The handle is valid across the process and the event is thread-safe.
unsafe impl Send for FlushRequests {}

impl FlushRequests {
    pub fn listen() -> Option<Self> {
        Self::listen_named(FLUSH_EVENT_NAME)
    }

    fn listen_named(name: &str) -> Option<Self> {
        let name = wide(name);
        let handle = unsafe { CreateEventW(std::ptr::null(), 0, 0, name.as_ptr()) };
        (!handle.is_null()).then_some(Self(handle))
    }

    /// Whether a flush was requested since the last call.
    pub fn take(&self) -> bool {
        unsafe { WaitForSingleObject(self.0, 0) == WAIT_OBJECT_0 }
    }
}

impl Drop for FlushRequests {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

/// Asks the writer to flush its buffer to disk.
pub fn request_flush() {
    request_flush_named(FLUSH_EVENT_NAME);
}

/// Shutdown request for the background process when disabling background recording or restarting
/// after an update.
pub struct StopRequests(HANDLE);

// The handle is valid across the process and the event is thread-safe.
unsafe impl Send for StopRequests {}

impl StopRequests {
    pub fn listen() -> Option<Self> {
        Self::listen_named(STOP_EVENT_NAME)
    }

    fn listen_named(name: &str) -> Option<Self> {
        let name = wide(name);
        let handle = unsafe { CreateEventW(std::ptr::null(), 0, 0, name.as_ptr()) };
        (!handle.is_null()).then_some(Self(handle))
    }

    /// Waits up to the specified duration and returns whether a request arrived.
    pub fn wait(&self, timeout: Duration) -> bool {
        let millis = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX - 1);
        unsafe { WaitForSingleObject(self.0, millis) == WAIT_OBJECT_0 }
    }
}

impl Drop for StopRequests {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

/// Asks the background process to exit and finish its recording cleanly.
pub fn request_background_stop() {
    // As with flush requests, open or create the event, signal it and release the handle.
    request_flush_named(STOP_EVENT_NAME);
}

/// Whether a background process is running in this session.
pub fn background_running() -> bool {
    named_lock_exists(DAEMON_LOCK_NAME)
}

fn named_lock_exists(name: &str) -> bool {
    let name = wide(name);
    let handle = unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, 0, name.as_ptr()) };
    if handle.is_null() {
        return false;
    }
    unsafe { CloseHandle(handle) };
    true
}

fn request_flush_named(name: &str) {
    let name = wide(name);
    unsafe {
        let handle = CreateEventW(std::ptr::null(), 0, 0, name.as_ptr());
        if !handle.is_null() {
            SetEvent(handle);
            CloseHandle(handle);
        }
    }
}

/// Ensures a single app instance. If the lock is unavailable, bring the existing window to the
/// foreground.
pub struct AppLock {
    _held: RecorderLock,
}

impl AppLock {
    pub fn try_acquire() -> Option<Self> {
        Self::acquire(APP_LOCK_NAME, Duration::ZERO)
    }

    /// Allow time for the old window to close when relaunching as administrator.
    pub fn acquire_waiting(timeout: Duration) -> Option<Self> {
        Self::acquire(APP_LOCK_NAME, timeout)
    }

    fn acquire(name: &str, timeout: Duration) -> Option<Self> {
        let begin = Instant::now();
        loop {
            if let Some(held) = RecorderLock::acquire_named(name) {
                return Some(Self { _held: held });
            }
            if begin.elapsed() >= timeout {
                return None;
            }
            std::thread::sleep(LOCK_RETRY);
        }
    }
}

/// Brings the window with this title to the foreground and returns whether it existed.
pub fn focus_existing_window(title: &str) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        FindWindowW, IsIconic, SW_RESTORE, SetForegroundWindow, ShowWindow,
    };
    let title = wide(title);
    let window = unsafe { FindWindowW(std::ptr::null(), title.as_ptr()) };
    if window.is_null() {
        return false;
    }
    unsafe {
        if IsIconic(window) != 0 {
            ShowWindow(window, SW_RESTORE);
        }
        SetForegroundWindow(window);
    }
    true
}

/// Process that owns the window with this title.
pub fn window_process(title: &str) -> Option<u32> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowW, GetWindowThreadProcessId};
    let title = wide(title);
    let window = unsafe { FindWindowW(std::ptr::null(), title.as_ptr()) };
    if window.is_null() {
        return None;
    }
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(window, &mut pid) };
    (pid != 0).then_some(pid)
}

/// Sends the equivalent of a close button click to windows with this title owned by the specified
/// process. The process then exits on its own.
///
/// Check both PID and start time. Hold the process handle until all requests have been sent to
/// prevent PID reuse. If another process already owns the PID, even another Lumon instance, it
/// receives no request.
pub fn close_windows_of(key: ProcKey, title: &str) -> Result<(), String> {
    use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowTextW, GetWindowThreadProcessId, PostMessageW, WM_CLOSE,
    };

    struct Search {
        pid: u32,
        title: Vec<u16>,
        found: bool,
        error: u32,
    }

    unsafe extern "system" fn visit(window: HWND, data: LPARAM) -> i32 {
        let search = unsafe { &mut *(data as *mut Search) };
        let mut owner = 0;
        unsafe { GetWindowThreadProcessId(window, &mut owner) };
        if owner != search.pid {
            return 1;
        }
        let mut text = [0u16; 64];
        let length = unsafe { GetWindowTextW(window, text.as_mut_ptr(), text.len() as i32) };
        if text[..length.max(0) as usize] != search.title[..] {
            return 1;
        }
        search.found = true;
        if unsafe { PostMessageW(window, WM_CLOSE, 0, 0) } == 0 {
            search.error = unsafe { GetLastError() };
        }
        1
    }

    let _held = crate::actions::Target::open(key, 0)?;
    let mut search = Search {
        pid: key.pid,
        title: title.encode_utf16().collect(),
        found: false,
        error: 0,
    };
    unsafe { EnumWindows(Some(visit), (&raw mut search) as LPARAM) };
    match (search.found, search.error) {
        (false, _) => Err("The running Lumon has no window to close".to_string()),
        (true, 0) => Ok(()),
        // An elevated window rejects requests from a process without elevation.
        (true, ERROR_ACCESS_DENIED) => Err(
            "The running Lumon has administrator rights and cannot be closed from here".to_string(),
        ),
        (true, error) => Err(format!("Windows error {error}")),
    }
}

/// Listens for a global keyboard shortcut on a dedicated thread and reports each press.
///
/// Only one process can register the shortcut. If the app or the background process already holds
/// it, retry later to take over when that process exits. Returns the thread ID.
pub fn watch_hotkey(on_press: impl Fn() + Send + 'static) -> u32 {
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, SetTimer, WM_HOTKEY, WM_TIMER,
    };

    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let register = || unsafe {
            RegisterHotKey(
                std::ptr::null_mut(),
                1,
                MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_NOREPEAT,
                u32::from(b'M'),
            ) != 0
        };
        let mut message: MSG = unsafe { std::mem::zeroed() };
        // Create the message queue before another thread tries to post to it.
        unsafe { PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_NOREMOVE) };
        let _ = sender.send(unsafe { GetCurrentThreadId() });

        let mut held = register();
        if !held {
            unsafe { SetTimer(std::ptr::null_mut(), 0, HOTKEY_RETRY_MS, None) };
        }
        while unsafe { GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) } > 0 {
            if message.message == WM_HOTKEY {
                on_press();
            } else if message.message == WM_TIMER && !held {
                held = register();
            }
        }
    });
    receiver.recv().unwrap_or(0)
}

/// Whether the program starts at logon for the current user.
pub fn autostart_enabled() -> bool {
    let key = wide(RUN_KEY);
    let value = wide(RUN_VALUE);
    let mut size = 0u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut size,
        )
    };
    status == ERROR_SUCCESS
}

pub fn enable_autostart(executable: &Path) -> Result<(), String> {
    let key = wide(RUN_KEY);
    let value = wide(RUN_VALUE);
    let command = wide(&format!("\"{}\"", executable.display()));
    let status = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            value.as_ptr(),
            REG_SZ,
            command.as_ptr().cast(),
            (command.len() * 2) as u32,
        )
    };
    if status == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(format!("Registry error {status}"))
    }
}

pub fn disable_autostart() -> Result<(), String> {
    let key = wide(RUN_KEY);
    let value = wide(RUN_VALUE);
    let status = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), value.as_ptr()) };
    if status == ERROR_SUCCESS || status == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        Err(format!("Registry error {status}"))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AppLock, FlushRequests, RecorderLock, StopRequests, named_lock_exists, request_flush_named,
        watch_hotkey,
    };

    #[test]
    fn a_stop_request_reaches_the_listener_once() {
        let name = format!("Local\\monitor-app-test-stop-{}", std::process::id());
        let listener = StopRequests::listen_named(&name).unwrap();
        assert!(!listener.wait(Duration::ZERO));
        request_flush_named(&name);
        assert!(listener.wait(Duration::from_secs(1)));
        assert!(!listener.wait(Duration::ZERO));
    }

    #[test]
    fn a_held_lock_is_visible_and_gone_after_release() {
        let name = format!("Local\\monitor-app-test-running-{}", std::process::id());
        assert!(!named_lock_exists(&name));
        let held = RecorderLock::acquire_named(&name).unwrap();
        assert!(named_lock_exists(&name));
        drop(held);
        assert!(!named_lock_exists(&name));
    }
    use std::time::{Duration, Instant};

    #[test]
    fn waiting_gets_the_lock_when_the_old_holder_leaves() {
        let name = format!("Local\\monitor-app-test-wait-{}", std::process::id());
        let old = RecorderLock::acquire_named(&name).expect("alter Halter");
        assert!(AppLock::acquire(&name, Duration::ZERO).is_none());
        let waiter = {
            let name = name.clone();
            std::thread::spawn(move || {
                let begin = Instant::now();
                let held = AppLock::acquire(&name, Duration::from_secs(20)).is_some();
                (held, begin.elapsed())
            })
        };
        std::thread::sleep(Duration::from_millis(300));
        drop(old);
        let (held, waited) = waiter.join().expect("Thread");
        assert!(held, "der neue Prozess darf nicht aufgeben");
        assert!(waited >= Duration::from_millis(250), "{waited:?}");
    }

    #[test]
    fn flush_request_arrives_once() {
        let name = format!("Local\\monitor-app-test-flush-{}", std::process::id());
        let requests = FlushRequests::listen_named(&name).expect("Ereignis");
        assert!(!requests.take());
        request_flush_named(&name);
        assert!(requests.take());
        assert!(!requests.take(), "wird nur einmal gemeldet");
    }

    #[test]
    fn waiting_gives_up_after_the_timeout() {
        let name = format!("Local\\monitor-app-test-giveup-{}", std::process::id());
        let _old = RecorderLock::acquire_named(&name).expect("alter Halter");
        assert!(AppLock::acquire(&name, Duration::from_millis(200)).is_none());
    }

    #[test]
    fn hotkey_message_reports_a_press() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_HOTKEY, WM_QUIT};

        let (sender, receiver) = std::sync::mpsc::channel();
        let thread = watch_hotkey(move || {
            let _ = sender.send(());
        });
        assert_ne!(thread, 0);
        assert_ne!(unsafe { PostThreadMessageW(thread, WM_HOTKEY, 1, 0) }, 0);
        receiver
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("Druck wurde gemeldet");
        unsafe { PostThreadMessageW(thread, WM_QUIT, 0, 0) };
    }

    /// Only windows owned by the specified process receive the request. Each closes via its own
    /// message loop.
    #[test]
    fn closing_asks_only_the_windows_of_that_process() {
        use super::{close_windows_of, wide, window_process};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DispatchMessageW, GetMessageW, IsWindow, MSG, TranslateMessage,
        };

        let title = format!("monitor-app-test-close-{}", std::process::id());
        let (created, ready) = std::sync::mpsc::channel();
        let (closed, gone) = std::sync::mpsc::channel();
        let window_title = title.clone();
        std::thread::spawn(move || {
            let class = wide("STATIC");
            let caption = wide(&window_title);
            let window = unsafe {
                CreateWindowExW(
                    0,
                    class.as_ptr(),
                    caption.as_ptr(),
                    0,
                    0,
                    0,
                    0,
                    0,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                )
            };
            let _ = created.send(!window.is_null());
            let mut message: MSG = unsafe { std::mem::zeroed() };
            while unsafe { IsWindow(window) } != 0
                && unsafe { GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) } > 0
            {
                unsafe {
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
            let _ = closed.send(());
        });
        assert!(ready.recv().unwrap(), "Testfenster");
        let pid = std::process::id();
        let me = mon_model::ProcKey {
            pid,
            start_time: crate::procinfo::start_time(pid).unwrap(),
        };
        assert_eq!(window_process(&title), Some(pid));
        let other = mon_model::ProcKey {
            pid: u32::MAX,
            ..me
        };
        assert!(close_windows_of(other, &title).is_err(), "fremder Prozess");
        // The same PID with a different start time indicates PID reuse.
        let reused = mon_model::ProcKey {
            start_time: me.start_time + 1,
            ..me
        };
        assert_eq!(
            close_windows_of(reused, &title),
            Err("Process no longer running".to_string())
        );
        assert!(close_windows_of(me, "monitor-app-test-other").is_err());
        assert!(
            gone.recv_timeout(Duration::from_millis(300)).is_err(),
            "nichts geschlossen"
        );
        close_windows_of(me, &title).unwrap();
        gone.recv_timeout(Duration::from_secs(5))
            .expect("Fenster geschlossen");
        assert_eq!(window_process(&title), None);
    }

    #[test]
    fn only_one_holder_at_a_time_and_released_on_drop() {
        let name = format!("Local\\monitor-app-test-{}", std::process::id());
        let first = RecorderLock::acquire_named(&name).expect("erster Halter");
        assert!(
            RecorderLock::acquire_named(&name).is_none(),
            "zweiter Halter"
        );
        drop(first);
        assert!(
            RecorderLock::acquire_named(&name).is_some(),
            "nach Freigabe"
        );
    }
}
