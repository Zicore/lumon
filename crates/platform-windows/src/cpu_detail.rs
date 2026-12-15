//! On-demand CPU time analysis by thread and logical processor. These queries require no
//! administrator privileges and leave no traces or counters running.

use mon_model::cpu_detail::{CoreTimes, CpuDetail, ThreadPlacement};
use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, LocalFree};
use windows_sys::Win32::System::Kernel::PROCESSOR_NUMBER;
use windows_sys::Win32::System::SystemInformation::GROUP_AFFINITY;
use windows_sys::Win32::System::Threading::{
    GetActiveProcessorCount, GetActiveProcessorGroupCount, GetCurrentThread, GetProcessIdOfThread,
    GetThreadDescription, GetThreadGroupAffinity, GetThreadIdealProcessorEx, GetThreadTimes,
    OpenThread, THREAD_QUERY_LIMITED_INFORMATION,
};

use crate::sampler::Sampler;

const STATUS_SUCCESS: i32 = 0;
const SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION: i32 = 8;
/// IdleTime, KernelTime (including idle), UserTime, DpcTime and InterruptTime each occupy eight
/// bytes, followed by InterruptCount and padding.
const PROCESSOR_ENTRY_SIZE: usize = 48;

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQuerySystemInformationEx(
        class: i32,
        input: *const u16,
        input_length: u32,
        buffer: *mut u8,
        length: u32,
        returned: *mut u32,
    ) -> i32;
}

/// Reuses the same buffers across reads.
#[derive(Default)]
pub struct Reader {
    sampler: Sampler,
    processors: Vec<u8>,
}

impl Reader {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn read(&mut self) -> Result<CpuDetail, String> {
        let mut detail = CpuDetail::default();
        self.sampler.threads(&mut detail.threads)?;
        for group in 0..unsafe { GetActiveProcessorGroupCount() } {
            self.read_group(group, &mut detail.cores)?;
        }
        Ok(detail)
    }

    fn read_group(&mut self, group: u16, into: &mut Vec<CoreTimes>) -> Result<(), String> {
        let count = unsafe { GetActiveProcessorCount(group) } as usize;
        self.processors.resize(count * PROCESSOR_ENTRY_SIZE, 0);
        let mut returned = 0u32;
        let status = unsafe {
            NtQuerySystemInformationEx(
                SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION,
                &group,
                2,
                self.processors.as_mut_ptr(),
                self.processors.len() as u32,
                &mut returned,
            )
        };
        if status != STATUS_SUCCESS {
            return Err(format!(
                "NtQuerySystemInformationEx meldet 0x{:08X}",
                status as u32
            ));
        }
        let entries = self.processors[..returned as usize]
            .as_chunks::<PROCESSOR_ENTRY_SIZE>()
            .0;
        for entry in entries {
            let field = |index: usize| {
                let bytes: [u8; 8] = entry[index * 8..index * 8 + 8]
                    .try_into()
                    .unwrap_or_default();
                u64::from_le_bytes(bytes)
            };
            let (idle, kernel, user) = (field(0), field(1), field(2));
            let total = kernel + user;
            into.push(CoreTimes {
                total_ns: total.saturating_mul(100),
                busy_ns: total.saturating_sub(idle).saturating_mul(100),
                interrupt_ns: (field(3) + field(4)).saturating_mul(100),
            });
        }
        Ok(())
    }
}

/// Closes the handle even if a query fails.
struct Thread(HANDLE);

impl Drop for Thread {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

/// Thread name, allowed CPUs and preferred CPU. Leave unavailable fields empty if access is
/// denied.
pub fn placement(pid: u32, tid: u32) -> ThreadPlacement {
    let handle = unsafe { OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, tid) };
    if handle.is_null() {
        return ThreadPlacement::default();
    }
    let thread = Thread(handle);
    // Windows reuses thread IDs. A different owner means this is a different thread.
    if unsafe { GetProcessIdOfThread(thread.0) } != pid {
        return ThreadPlacement::default();
    }
    ThreadPlacement {
        name: description(&thread),
        allowed: allowed(&thread),
        ideal: ideal(&thread),
    }
}

/// First global index of each processor group. Windows numbers processors within each group.
fn group_start(group: u16) -> u32 {
    (0..group)
        .map(|index| unsafe { GetActiveProcessorCount(index) })
        .sum()
}

fn allowed(thread: &Thread) -> Option<Vec<u32>> {
    let mut affinity: GROUP_AFFINITY = unsafe { std::mem::zeroed() };
    if unsafe { GetThreadGroupAffinity(thread.0, &mut affinity) } == 0 {
        return None;
    }
    let start = group_start(affinity.Group);
    Some(
        (0..usize::BITS)
            .filter(|bit| affinity.Mask & (1usize << bit) != 0)
            .map(|bit| start + bit)
            .collect(),
    )
}

fn ideal(thread: &Thread) -> Option<u32> {
    let mut number: PROCESSOR_NUMBER = unsafe { std::mem::zeroed() };
    if unsafe { GetThreadIdealProcessorEx(thread.0, &mut number) } == 0 {
        return None;
    }
    Some(group_start(number.Group) + u32::from(number.Number))
}

fn description(thread: &Thread) -> Option<String> {
    let mut text: *mut u16 = std::ptr::null_mut();
    if unsafe { GetThreadDescription(thread.0, &mut text) } < 0 || text.is_null() {
        return None;
    }
    let length = (0..)
        .take_while(|&index| unsafe { *text.add(index) } != 0)
        .count();
    let name = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, length) });
    unsafe { LocalFree(text.cast()) };
    let name = name.trim().to_string();
    (!name.is_empty()).then_some(name)
}

/// CPU time of the calling thread, used to measure analysis overhead.
pub fn own_thread_cpu_ns() -> Option<u64> {
    let mut times: [FILETIME; 4] = unsafe { std::mem::zeroed() };
    let [created, exited, kernel, user] = &mut times;
    if unsafe { GetThreadTimes(GetCurrentThread(), created, exited, kernel, user) } == 0 {
        return None;
    }
    let value =
        |time: &FILETIME| u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime);
    Some((value(kernel) + value(user)).saturating_mul(100))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::time::Duration;

    use super::{Reader, own_thread_cpu_ns, placement};

    #[test]
    fn a_busy_thread_shows_about_one_processor_and_cores_add_up() {
        let stop = Arc::new(AtomicBool::new(false));
        let tid = Arc::new(AtomicU32::new(0));
        let worker = {
            let (stop, tid) = (stop.clone(), tid.clone());
            std::thread::spawn(move || {
                tid.store(
                    unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() },
                    Ordering::SeqCst,
                );
                let mut state = 1u64;
                while !stop.load(Ordering::Relaxed) {
                    state = state.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(1);
                }
                std::hint::black_box(state);
            })
        };
        while tid.load(Ordering::SeqCst) == 0 {
            std::thread::yield_now();
        }
        let mut reader = Reader::new();
        let before = reader.read().expect("erster Stand");
        std::thread::sleep(Duration::from_millis(500));
        let after = reader.read().expect("zweiter Stand");
        stop.store(true, Ordering::Relaxed);
        worker.join().unwrap();

        let tid = tid.load(Ordering::SeqCst);
        let used = |detail: &mon_model::cpu_detail::CpuDetail| {
            detail
                .threads
                .iter()
                .find(|thread| thread.tid == tid)
                .map(|thread| thread.cpu_ns)
                .expect("Arbeits-Thread")
        };
        let share = (used(&after) - used(&before)) as f64 / 500e6;
        assert!(share > 0.6 && share < 1.2, "Anteil {share}");
        assert!(after.threads.iter().all(|thread| thread.process.pid != 0));
        assert_eq!(after.cores.len(), before.cores.len());
        assert_eq!(
            after.cores.len(),
            std::thread::available_parallelism().unwrap().get()
        );
        let busy: u64 = after
            .cores
            .iter()
            .zip(&before.cores)
            .map(|(after, before)| after.busy_ns - before.busy_ns)
            .sum();
        assert!(busy as f64 >= 0.5 * 500e6, "beschäftigt {busy}");
    }

    #[test]
    fn placement_of_an_own_thread_names_its_processors() {
        let tid = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
        let place = placement(std::process::id(), tid);
        let allowed = place.allowed.expect("erlaubte Prozessoren");
        assert!(!allowed.is_empty());
        if let Some(ideal) = place.ideal {
            assert!(allowed.contains(&ideal), "{ideal} nicht in {allowed:?}");
        }
        // Pairing the current thread ID with another PID must fail the identity check.
        assert_eq!(placement(4, tid), Default::default());
        assert!(own_thread_cpu_ns().is_some());
    }
}
