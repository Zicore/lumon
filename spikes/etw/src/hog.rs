//! Generate bounded memory and disk pressure in separate processes.
//!
//! Both generators stop at their deadlines. Their files are deleted even after
//! a crash. A job object also terminates them when the orchestrator exits.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_DELETE_ON_CLOSE, FILE_FLAG_NO_BUFFERING, FILE_FLAG_WRITE_THROUGH, GetDiskFreeSpaceExW,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_READ, MapViewOfFile, PAGE_READONLY, UnmapViewOfFile,
};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

const GIB: u64 = 1024 * 1024 * 1024;
const PAGE: usize = 4096;
const FSCTL_SET_SPARSE: u32 = 0x0009_00C4;
const SHARE_ALL: u32 = 0x7;

/// Map more than physical RAM to reach the lower bound before the mapping ends.
const SPARSE_FILE_SIZE: u64 = 96 * GIB;
const MAP_CHUNK: usize = 256 * 1024 * 1024;
/// Always stop below this threshold.
const HARD_FLOOR_BYTES: u64 = GIB;

const DISK_FILE_SIZE: u64 = 4 * GIB;
/// Cap writes per run to limit SSD wear.
const DISK_WRITE_BUDGET: u64 = 4 * GIB;
const DISK_MIN_FREE: u64 = 64 * GIB;
const DISK_READERS: usize = 96;
const DISK_WRITERS: usize = 4;
const BLOCK: usize = 1024 * 1024;
const DIRECT_IO_ALIGNMENT: usize = 4096;

fn memory_status() -> MEMORYSTATUSEX {
    let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    status.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    unsafe { GlobalMemoryStatusEx(&mut status) };
    status
}

fn ready() -> Result<(), String> {
    println!("ready");
    std::io::stdout().flush().map_err(|error| error.to_string())
}

/// Fill physical memory with a read-only mapping of a sparse file.
///
/// These pages consume neither commit nor disk space. This creates memory pressure
/// without causing other programs to hit the commit limit and fail allocations.
pub fn memory(dir: &Path, seconds: u64, floor_gib: u64) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let floor = floor_gib * GIB;

    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .share_mode(SHARE_ALL)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
        .open(dir.join(format!("spike-mem-{}.tmp", std::process::id())))
        .map_err(|error| format!("File: {error}"))?;
    let handle = file.as_raw_handle();

    let mut returned = 0;
    let sparse = unsafe {
        DeviceIoControl(
            handle,
            FSCTL_SET_SPARSE,
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if sparse == 0 {
        return Err(format!("Sparse: {}", std::io::Error::last_os_error()));
    }
    file.set_len(SPARSE_FILE_SIZE)
        .map_err(|error| format!("Length: {error}"))?;

    let mapping = unsafe {
        CreateFileMappingW(
            handle,
            std::ptr::null(),
            PAGE_READONLY,
            0,
            0,
            std::ptr::null(),
        )
    };
    if mapping.is_null() {
        return Err(format!("Mapping: {}", std::io::Error::last_os_error()));
    }
    let view = unsafe { MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, 0) };
    if view.Value.is_null() {
        return Err(format!("View: {}", std::io::Error::last_os_error()));
    }
    let base = view.Value.cast::<u8>();

    let touch = |from: usize, to: usize| {
        let mut sum = 0u8;
        for offset in (from..to).step_by(PAGE) {
            sum = sum.wrapping_add(unsafe { base.add(offset).read_volatile() });
        }
        std::hint::black_box(sum);
    };

    let mut mapped = 0usize;
    let mut announced = false;
    while Instant::now() < deadline {
        let available = memory_status().ullAvailPhys;
        if available < HARD_FLOOR_BYTES {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        }
        if available > floor && (mapped as u64) + (MAP_CHUNK as u64) < SPARSE_FILE_SIZE {
            touch(mapped, mapped + MAP_CHUNK);
            mapped += MAP_CHUNK;
            continue;
        }
        if !announced {
            ready()?;
            announced = true;
        }
        // Reread the pages to keep them in the working set and displace other pages.
        let mut offset = 0;
        while offset < mapped && Instant::now() < deadline {
            if memory_status().ullAvailPhys < HARD_FLOOR_BYTES {
                std::thread::sleep(Duration::from_millis(100));
            }
            touch(offset, (offset + MAP_CHUNK).min(mapped));
            offset += MAP_CHUNK;
        }
    }

    if !announced {
        ready()?;
    }
    unsafe { UnmapViewOfFile(view) };
    Ok(())
}

fn wide_path(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

/// Buffer aligned for unbuffered I/O.
struct AlignedBlock {
    storage: Vec<u8>,
    start: usize,
}

impl AlignedBlock {
    fn new(fill: u8) -> Self {
        let storage = vec![fill; BLOCK + DIRECT_IO_ALIGNMENT];
        let start = storage.as_ptr().align_offset(DIRECT_IO_ALIGNMENT);
        Self { storage, start }
    }

    fn as_mut_slice(&mut self, length: usize) -> &mut [u8] {
        &mut self.storage[self.start..self.start + length]
    }
}

fn open_direct(path: &Path, create: bool) -> std::io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(create)
        .share_mode(SHARE_ALL)
        .custom_flags(FILE_FLAG_NO_BUFFERING | FILE_FLAG_WRITE_THROUGH | FILE_FLAG_DELETE_ON_CLOSE)
        .open(path)
}

/// A simple generator distributes accesses evenly across the file.
fn next_random(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

/// Apply unbuffered I/O pressure to a volume with a fixed write budget.
pub fn disk(dir: &Path, seconds: u64) -> Result<(), String> {
    let mut free = 0u64;
    let wide = wide_path(dir);
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if ok == 0 || free < DISK_MIN_FREE {
        return Err(format!("Insufficient free space: {} GiB", free / GIB));
    }

    let path = dir.join(format!("spike-disk-{}.tmp", std::process::id()));
    let first = open_direct(&path, true).map_err(|error| format!("File: {error}"))?;
    let mut block = AlignedBlock::new(0x5a);
    let mut offset = 0;
    while offset < DISK_FILE_SIZE {
        first
            .seek_write(block.as_mut_slice(BLOCK), offset)
            .map_err(|error| format!("Setup: {error}"))?;
        offset += BLOCK as u64;
    }

    let deadline = Instant::now() + Duration::from_secs(seconds);
    let stop = Arc::new(AtomicBool::new(false));
    let written = Arc::new(AtomicU64::new(0));
    let mut threads = Vec::new();

    for index in 0..DISK_READERS {
        // Use one handle per thread because synchronous handles serialize access.
        let file = open_direct(&path, false).map_err(|error| format!("Reader: {error}"))?;
        let stop = Arc::clone(&stop);
        threads.push(std::thread::spawn(move || {
            let mut block = AlignedBlock::new(0);
            let mut state = 0x9e37_79b9_7f4a_7c15u64 ^ (index as u64 + 1);
            while !stop.load(Ordering::Relaxed) {
                let pages = 1 + (next_random(&mut state) % 16) as usize;
                let length = pages * PAGE;
                let last = DISK_FILE_SIZE - length as u64;
                let position = next_random(&mut state) % last / PAGE as u64 * PAGE as u64;
                let _ = file.seek_read(block.as_mut_slice(length), position);
            }
        }));
    }
    for index in 0..DISK_WRITERS {
        let file = open_direct(&path, false).map_err(|error| format!("Writer: {error}"))?;
        let stop = Arc::clone(&stop);
        let written = Arc::clone(&written);
        threads.push(std::thread::spawn(move || {
            let mut block = AlignedBlock::new(0xa5);
            let mut position =
                DISK_FILE_SIZE / DISK_WRITERS as u64 * index as u64 / BLOCK as u64 * BLOCK as u64;
            while !stop.load(Ordering::Relaxed)
                && written.fetch_add(BLOCK as u64, Ordering::Relaxed) < DISK_WRITE_BUDGET
            {
                let _ = file.seek_write(block.as_mut_slice(BLOCK), position);
                position = (position + BLOCK as u64) % DISK_FILE_SIZE;
            }
        }));
    }

    ready()?;
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    stop.store(true, Ordering::Relaxed);
    for thread in threads {
        let _ = thread.join();
    }
    drop(first);
    Ok(())
}
