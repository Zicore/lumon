//! All processes and threads in one system call.

use mon_model::cpu_detail::ThreadTimes;
use mon_model::{ProcKey, ProcSample};

const STATUS_SUCCESS: i32 = 0;
const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004_u32 as i32;
const SYSTEM_PROCESS_INFORMATION_CLASS: i32 = 5;
const THREAD_ENTRY_SIZE: usize = 80;
const THREAD_KERNEL_TIME_OFFSET: usize = 0;
const THREAD_USER_TIME_OFFSET: usize = 8;
const THREAD_ID_OFFSET: usize = 48;
const THREAD_STATE_OFFSET: usize = 68;
const THREAD_STATE_READY: u32 = 1;
const INITIAL_BUFFER: usize = 4 * 1024 * 1024;

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQuerySystemInformation(
        class: i32,
        buffer: *mut u8,
        length: u32,
        returned: *mut u32,
    ) -> i32;
}

/// Reuses a buffer to avoid allocating on every pass.
pub struct Sampler {
    buffer: Vec<u8>,
}

impl Default for Sampler {
    fn default() -> Self {
        Self::new()
    }
}

impl Sampler {
    pub fn new() -> Self {
        Self {
            buffer: vec![0; INITIAL_BUFFER],
        }
    }

    pub fn sample(&mut self, into: &mut Vec<ProcSample>) -> Result<(), String> {
        let data = self.query()?;
        parse(data, into);
        Ok(())
    }

    /// CPU time per thread from the same system call used by [`Sampler::sample`].
    pub fn threads(&mut self, into: &mut Vec<ThreadTimes>) -> Result<(), String> {
        let data = self.query()?;
        parse_threads(data, into);
        Ok(())
    }

    fn query(&mut self) -> Result<&[u8], String> {
        loop {
            let mut returned = 0u32;
            let status = unsafe {
                NtQuerySystemInformation(
                    SYSTEM_PROCESS_INFORMATION_CLASS,
                    self.buffer.as_mut_ptr(),
                    self.buffer.len() as u32,
                    &mut returned,
                )
            };
            match status {
                STATUS_SUCCESS => return Ok(&self.buffer[..returned as usize]),
                STATUS_INFO_LENGTH_MISMATCH => {
                    let wanted = (returned as usize).max(self.buffer.len()) * 2;
                    self.buffer.resize(wanted, 0);
                }
                other => {
                    return Err(format!(
                        "NtQuerySystemInformation meldet 0x{:08X}",
                        other as u32
                    ));
                }
            }
        }
    }
}

fn read_u32(data: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        data.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

fn read_u64(data: &[u8], offset: usize) -> Option<u64> {
    Some(u64::from_le_bytes(
        data.get(offset..offset + 8)?.try_into().ok()?,
    ))
}

// SYSTEM_PROCESS_INFORMATION offsets on x64.
const NEXT_ENTRY: usize = 0;
const NUMBER_OF_THREADS: usize = 4;
const HARD_FAULT_COUNT: usize = 16;
const CYCLE_TIME: usize = 24;
const CREATE_TIME: usize = 32;
const USER_TIME: usize = 40;
const KERNEL_TIME: usize = 48;
const IMAGE_NAME_LENGTH: usize = 56;
const IMAGE_NAME_BUFFER: usize = 64;
const PROCESS_ID: usize = 80;
const PARENT_ID: usize = 88;
const HANDLE_COUNT: usize = 96;
const SESSION_ID: usize = 100;
/// Private working set, excluding shared pages. Task Manager displays this as memory usage.
const WORKING_SET_PRIVATE: usize = 8;
const WORKING_SET: usize = 144;
const PRIVATE_PAGE_COUNT: usize = 200;
const READ_TRANSFER: usize = 232;
const WRITE_TRANSFER: usize = 240;
const THREADS_START: usize = 256;

/// Parses the buffer. Names are absolute pointers into the same buffer.
fn parse(data: &[u8], into: &mut Vec<ProcSample>) {
    into.clear();
    entries(data, |entry| {
        let sample = parse_entry(entry, data)?;
        into.push(sample);
        Some(())
    });
}

/// Exclude idle process threads because their CPU time is idle time.
fn parse_threads(data: &[u8], into: &mut Vec<ThreadTimes>) {
    into.clear();
    entries(data, |entry| {
        let pid = read_u64(entry, PROCESS_ID)? as u32;
        if pid == 0 {
            return Some(());
        }
        let process = ProcKey {
            pid,
            start_time: read_u64(entry, CREATE_TIME)?,
        };
        let process_name = image_name(entry, data, pid)?;
        for index in 0..read_u32(entry, NUMBER_OF_THREADS)? as usize {
            let thread = THREADS_START + index * THREAD_ENTRY_SIZE;
            let kernel = read_u64(entry, thread + THREAD_KERNEL_TIME_OFFSET)?;
            let user = read_u64(entry, thread + THREAD_USER_TIME_OFFSET)?;
            into.push(ThreadTimes {
                process,
                process_name: process_name.clone(),
                tid: read_u64(entry, thread + THREAD_ID_OFFSET)? as u32,
                cpu_ns: (kernel + user).saturating_mul(100),
                last_cpu: None,
            });
        }
        Some(())
    });
}

/// Calls `each` for every process entry until the end or the first unreadable entry.
fn entries(data: &[u8], mut each: impl FnMut(&[u8]) -> Option<()>) {
    let mut offset = 0usize;
    loop {
        let Some(entry) = data.get(offset..) else {
            return;
        };
        if each(entry).is_none() {
            return;
        }
        let next = read_u32(entry, NEXT_ENTRY).unwrap_or(0) as usize;
        if next == 0 {
            return;
        }
        offset += next;
    }
}

fn image_name(entry: &[u8], data: &[u8], pid: u32) -> Option<String> {
    let base = data.as_ptr() as u64;
    let end = base + data.len() as u64;
    let name_bytes = u16::from_le_bytes(
        entry
            .get(IMAGE_NAME_LENGTH..IMAGE_NAME_LENGTH + 2)?
            .try_into()
            .ok()?,
    ) as usize;
    let name_pointer = read_u64(entry, IMAGE_NAME_BUFFER)?;
    Some(
        if name_pointer >= base && name_pointer + (name_bytes as u64) <= end {
            let start = (name_pointer - base) as usize;
            let units: Vec<u16> = data
                .get(start..start + name_bytes)?
                .as_chunks::<2>()
                .0
                .iter()
                .map(|unit| u16::from_le_bytes(*unit))
                .collect();
            String::from_utf16_lossy(&units)
        } else if pid == 0 {
            "Leerlauf".to_string()
        } else {
            String::new()
        },
    )
}

fn parse_entry(entry: &[u8], data: &[u8]) -> Option<ProcSample> {
    let threads = read_u32(entry, NUMBER_OF_THREADS)?;
    let pid = read_u64(entry, PROCESS_ID)? as u32;

    let mut ready_threads = 0;
    for index in 0..threads as usize {
        let state = read_u32(
            entry,
            THREADS_START + index * THREAD_ENTRY_SIZE + THREAD_STATE_OFFSET,
        )?;
        if state == THREAD_STATE_READY {
            ready_threads += 1;
        }
    }
    let name = image_name(entry, data, pid)?;

    let user = read_u64(entry, USER_TIME)?;
    let kernel = read_u64(entry, KERNEL_TIME)?;
    Some(ProcSample {
        key: ProcKey {
            pid,
            start_time: read_u64(entry, CREATE_TIME)?,
        },
        parent_pid: read_u64(entry, PARENT_ID)? as u32,
        name,
        session: read_u32(entry, SESSION_ID)?,
        threads,
        ready_threads,
        cycles: read_u64(entry, CYCLE_TIME)?,
        cpu_time_100ns: user + kernel,
        private_bytes: read_u64(entry, PRIVATE_PAGE_COUNT)?,
        working_set: read_u64(entry, WORKING_SET)?,
        working_set_private: read_u64(entry, WORKING_SET_PRIVATE)?,
        read_bytes: read_u64(entry, READ_TRANSFER)?,
        write_bytes: read_u64(entry, WRITE_TRANSFER)?,
        hard_faults: read_u32(entry, HARD_FAULT_COUNT)?,
        handles: read_u32(entry, HANDLE_COUNT)?,
    })
}

#[cfg(test)]
mod tests {
    use super::Sampler;

    #[test]
    fn finds_itself_with_plausible_values() {
        let mut sampler = Sampler::new();
        let mut samples = Vec::new();
        sampler.sample(&mut samples).expect("Sampling");
        assert!(samples.len() > 3, "nur {} Prozesse", samples.len());

        let own = std::process::id();
        let me = samples
            .iter()
            .find(|sample| sample.key.pid == own)
            .expect("eigener Prozess");
        assert!(me.threads >= 1);
        assert!(me.name.to_lowercase().contains("mon_platform_windows"));
        assert!(me.key.start_time > 116_444_736_000_000_000, "nach 1970");
        assert!(me.private_bytes > 0);
        assert!(me.working_set > 0);
        assert!(me.working_set_private > 0 && me.working_set_private <= me.working_set);
        assert!(me.cycles > 0);
    }

    #[test]
    fn cycle_counter_grows_with_work() {
        let mut sampler = Sampler::new();
        let mut samples = Vec::new();
        let own = std::process::id();
        sampler.sample(&mut samples).expect("Sampling");
        let before = samples.iter().find(|s| s.key.pid == own).unwrap().cycles;
        let mut state = 1u64;
        for _ in 0..50_000_000 {
            state = state.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(1);
        }
        std::hint::black_box(state);
        sampler.sample(&mut samples).expect("Sampling");
        let after = samples.iter().find(|s| s.key.pid == own).unwrap().cycles;
        assert!(after > before + 10_000_000, "{before} -> {after}");
    }

    #[test]
    fn parent_and_identity_match_a_spawned_child() {
        use std::os::windows::process::CommandExt;
        let mut child = std::process::Command::new("cmd")
            .args(["/c", "ping -n 3 127.0.0.1 >NUL"])
            .creation_flags(0x0800_0000)
            .spawn()
            .expect("Kind starten");
        std::thread::sleep(std::time::Duration::from_millis(100));

        let mut sampler = Sampler::new();
        let mut samples = Vec::new();
        sampler.sample(&mut samples).expect("Sampling");
        let found = samples.iter().find(|s| s.key.pid == child.id());
        let _ = child.kill();
        let _ = child.wait();

        let found = found.expect("Kind im Sampling");
        assert_eq!(found.parent_pid, std::process::id());
        assert_eq!(found.name.to_lowercase(), "cmd.exe");
    }
}
