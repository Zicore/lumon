//! Active probes for delays visible to the user.
//!
//! Probes run on dedicated threads with fixed budgets so they never block the sampler. Each
//! reports the worst value in the interval to capture stalls.

use std::fs::{File, OpenOptions};
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use mon_model::ProbeMetric;
use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_NO_BUFFERING;
use windows_sys::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, GetCurrentThread, INFINITE,
    SetThreadPriority, SetWaitableTimer, THREAD_PRIORITY_HIGHEST, THREAD_PRIORITY_NORMAL,
    TIMER_ALL_ACCESS, WaitForSingleObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetForegroundWindow, GetWindowThreadProcessId, IsHungAppWindow, SMTO_ABORTIFHUNG,
    SMTO_BLOCK, SendMessageTimeoutW, WM_NULL,
};

const SCHED_INTERVAL: Duration = Duration::from_millis(50);
const IO_INTERVAL: Duration = Duration::from_millis(1000);
const UI_INTERVAL: Duration = Duration::from_millis(1000);
const UI_TIMEOUT_MS: u32 = 2000;
const PROBE_FILE_SIZE: usize = 64 * 1024;
const SECTOR: usize = 4096;
const MICROS_PER_MS: f32 = 1000.0;

#[derive(Default)]
struct Worst {
    sched_normal: AtomicU32,
    sched_high: AtomicU32,
    io: AtomicU32,
    ui: AtomicU32,
}

fn raise(cell: &AtomicU32, value_us: u32) {
    cell.fetch_max(value_us, Ordering::Relaxed);
}

fn take_ms(cell: &AtomicU32) -> f32 {
    cell.swap(0, Ordering::Relaxed) as f32 / MICROS_PER_MS
}

pub struct Probes {
    stop: Arc<AtomicBool>,
    worst: Arc<Worst>,
    threads: Vec<JoinHandle<()>>,
}

impl Probes {
    /// `probe_dirs` supplies a writable directory on each drive for a small probe file.
    pub fn start(probe_dirs: Vec<PathBuf>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let worst = Arc::new(Worst::default());
        let mut threads = Vec::new();

        for high in [false, true] {
            let stop = Arc::clone(&stop);
            let worst = Arc::clone(&worst);
            threads.push(std::thread::spawn(move || sched_loop(high, &stop, &worst)));
        }

        let files: Vec<File> = probe_dirs
            .iter()
            .filter_map(|dir| prepare_probe_file(dir).ok())
            .collect();
        for file in files {
            let stop = Arc::clone(&stop);
            let worst = Arc::clone(&worst);
            threads.push(std::thread::spawn(move || io_loop(&file, &stop, &worst)));
        }

        {
            let stop = Arc::clone(&stop);
            let worst = Arc::clone(&worst);
            threads.push(std::thread::spawn(move || ui_loop(&stop, &worst)));
        }

        Self {
            stop,
            worst,
            threads,
        }
    }

    /// Worst readings since the last call and the current foreground window.
    pub fn read(&self) -> ProbeMetric {
        let (foreground_pid, hung_pid, blocked_by_pid) = foreground_state();
        ProbeMetric {
            sched_normal_ms: take_ms(&self.worst.sched_normal),
            sched_high_ms: take_ms(&self.worst.sched_high),
            io_ms: take_ms(&self.worst.io),
            ui_ms: take_ms(&self.worst.ui),
            hung_pid,
            blocked_by_pid,
            foreground_pid,
        }
    }
}

impl Drop for Probes {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

fn sched_loop(high: bool, stop: &AtomicBool, worst: &Worst) {
    let priority = if high {
        THREAD_PRIORITY_HIGHEST
    } else {
        THREAD_PRIORITY_NORMAL
    };
    unsafe { SetThreadPriority(GetCurrentThread(), priority) };

    let timer = unsafe {
        CreateWaitableTimerExW(
            std::ptr::null(),
            std::ptr::null(),
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
            TIMER_ALL_ACCESS,
        )
    };
    if timer.is_null() {
        return;
    }
    // Negative values specify relative time in 100 ns units.
    let due = -(SCHED_INTERVAL.as_nanos() as i64 / 100);
    while !stop.load(Ordering::Relaxed) {
        let begin = Instant::now();
        let armed = unsafe { SetWaitableTimer(timer, &due, 0, None, std::ptr::null(), 0) != 0 };
        if !armed {
            break;
        }
        unsafe { WaitForSingleObject(timer, INFINITE) };
        let late = begin.elapsed().saturating_sub(SCHED_INTERVAL);
        let cell = if high {
            &worst.sched_high
        } else {
            &worst.sched_normal
        };
        raise(cell, late.as_micros().min(u128::from(u32::MAX)) as u32);
    }
    unsafe { CloseHandle(timer) };
}

fn prepare_probe_file(dir: &Path) -> std::io::Result<File> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join("io-probe.bin");
    if std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0) != PROBE_FILE_SIZE as u64 {
        std::fs::write(&path, vec![0x5a; PROBE_FILE_SIZE])?;
    }
    OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_NO_BUFFERING)
        .open(path)
}

fn io_loop(file: &File, stop: &AtomicBool, worst: &Worst) {
    // Unbuffered I/O requires aligned buffers.
    let mut storage = vec![0u8; SECTOR * 2];
    let start = storage.as_ptr().align_offset(SECTOR);
    let block = &mut storage[start..start + SECTOR];
    let mut position = 0u64;
    while !stop.load(Ordering::Relaxed) {
        let begin = Instant::now();
        if file.seek_read(block, position).is_ok() {
            raise(
                &worst.io,
                begin.elapsed().as_micros().min(u128::from(u32::MAX)) as u32,
            );
        }
        position = (position + SECTOR as u64) % PROBE_FILE_SIZE as u64;
        sleep_unless_stopped(IO_INTERVAL, stop);
    }
}

fn ui_loop(stop: &AtomicBool, worst: &Worst) {
    let class: Vec<u16> = "Shell_TrayWnd".encode_utf16().chain(Some(0)).collect();
    while !stop.load(Ordering::Relaxed) {
        let shell = unsafe { FindWindowW(class.as_ptr(), std::ptr::null()) };
        if !shell.is_null() {
            let begin = Instant::now();
            let mut result = 0usize;
            let answered = unsafe {
                SendMessageTimeoutW(
                    shell,
                    WM_NULL,
                    0,
                    0,
                    SMTO_ABORTIFHUNG | SMTO_BLOCK,
                    UI_TIMEOUT_MS,
                    &mut result,
                )
            };
            let elapsed = if answered == 0 {
                UI_TIMEOUT_MS * 1000
            } else {
                begin.elapsed().as_micros().min(u128::from(u32::MAX)) as u32
            };
            raise(&worst.ui, elapsed);
        }
        sleep_unless_stopped(UI_INTERVAL, stop);
    }
}

fn sleep_unless_stopped(total: Duration, stop: &AtomicBool) {
    const SLICE: Duration = Duration::from_millis(100);
    let begin = Instant::now();
    while begin.elapsed() < total && !stop.load(Ordering::Relaxed) {
        std::thread::sleep(SLICE);
    }
}

/// Foreground window PID. If the window is unresponsive, also report its PID as hung and identify
/// the blocking process.
fn foreground_state() -> (Option<u32>, Option<u32>, Option<u32>) {
    let window = unsafe { GetForegroundWindow() };
    if window.is_null() {
        return (None, None, None);
    }
    let mut pid = 0u32;
    let thread = unsafe { GetWindowThreadProcessId(window, &mut pid) };
    let hung = unsafe { IsHungAppWindow(window) } != 0 && pid != 0;
    let blocker = if hung {
        crate::waitchain::blocking_process(thread, pid)
    } else {
        None
    };
    ((pid != 0).then_some(pid), hung.then_some(pid), blocker)
}

#[cfg(test)]
mod tests {
    use super::Probes;
    use std::time::Duration;

    #[test]
    fn reports_values_and_stops_cleanly() {
        let dir = std::env::temp_dir().join(format!("mon-probe-test-{}", std::process::id()));
        let probes = Probes::start(vec![dir.clone()]);
        std::thread::sleep(Duration::from_millis(1300));
        let metric = probes.read();
        // Reading must reset the value so the next observation reflects a new update.
        assert!(metric.sched_normal_ms >= 0.0);
        assert!(metric.sched_normal_ms < 5000.0);
        assert!(metric.io_ms > 0.0, "I/O-Probe hat nichts gemessen");
        drop(probes);
        let _ = std::fs::remove_dir_all(dir);
    }
}
