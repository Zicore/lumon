//! Scans disk usage using `FindFirstFileExW` for faster enumeration than `std::fs`. Low I/O
//! priority limits interference with other workloads. `mon-scan` provides the tree and saved
//! state.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

pub use mon_scan::{
    Builder, MAX_DEPTH, Scan, ScanNode, ScanState, apply_previous, load_snapshot, save_snapshot,
    sort_by_size,
};
use windows_sys::Win32::Foundation::{INVALID_HANDLE_VALUE, TRUE};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FIND_FIRST_EX_LARGE_FETCH, FindClose,
    FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW, WIN32_FIND_DATAW,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
};

fn file_name(data: &WIN32_FIND_DATAW) -> String {
    let length = data
        .cFileName
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(data.cFileName.len());
    String::from_utf16_lossy(&data.cFileName[..length])
}

pub fn walk(
    dir: &Path,
    builder: &mut Builder,
    shared: &Mutex<ScanState>,
    stop: &AtomicBool,
    depth: usize,
) {
    if stop.load(Ordering::Relaxed) || depth > MAX_DEPTH {
        return;
    }
    let pattern: Vec<u16> = dir
        .join("*")
        .to_string_lossy()
        .encode_utf16()
        .chain(Some(0))
        .collect();
    // Count failures on long paths and special names as unreadable entries.
    let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
    let handle = unsafe {
        FindFirstFileExW(
            pattern.as_ptr(),
            FindExInfoBasic,
            (&raw mut data).cast(),
            FindExSearchNameMatch,
            std::ptr::null(),
            FIND_FIRST_EX_LARGE_FETCH,
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        builder.state.unreadable += 1;
        return;
    }
    let mut subdirs: Vec<String> = Vec::new();
    loop {
        let name = file_name(&data);
        if name != "." && name != ".." {
            let attributes = data.dwFileAttributes;
            if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                // Avoid double counting links and mount points.
            } else if attributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
                subdirs.push(name);
            } else {
                let size = (u64::from(data.nFileSizeHigh) << 32) | u64::from(data.nFileSizeLow);
                builder.file(&name, size);
            }
        }
        if unsafe { FindNextFileW(handle, &mut data) } != TRUE {
            break;
        }
    }
    unsafe { FindClose(handle) };

    builder.publish_if_due(shared, dir);
    for name in subdirs {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        builder.enter_dir(&name);
        walk(&dir.join(&name), builder, shared, stop, depth + 1);
        builder.leave_dir();
    }
}

/// Scans `drive` in the background at low CPU and I/O priority.
pub fn start(
    drive: char,
    total_bytes: u64,
    on_done: impl FnOnce(&ScanState) + Send + 'static,
) -> mon_scan::Scan {
    mon_scan::Scan::start_with(
        PathBuf::from(format!("{drive}:\\")),
        total_bytes,
        walk,
        || unsafe {
            SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
        },
        on_done,
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn scans_a_real_directory_tree() {
        const MB: u64 = 1024 * 1024;
        let drive = std::env::temp_dir()
            .to_string_lossy()
            .chars()
            .next()
            .expect("Laufwerk");
        // Test startup and cancellation only. A full scan takes too long for a unit test.
        let scan = super::start(drive, 1024 * 1024 * MB, |_| {});
        std::thread::sleep(std::time::Duration::from_millis(1200));
        let state = scan.state.lock().expect("Sperre").clone();
        drop(scan);
        assert!(state.files > 0 || state.done, "{state:?}");
    }
}
