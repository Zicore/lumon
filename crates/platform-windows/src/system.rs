//! System-wide counters from PDH and the memory manager.

use std::collections::HashMap;

use mon_model::{DiskMetric, GpuLoads, SystemMetric};
use windows_sys::Win32::System::Performance::{
    PDH_FMT_COUNTERVALUE, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_MORE_DATA,
    PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW,
    PdhGetFormattedCounterValue, PdhOpenQueryW,
};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

type Handle = *mut core::ffi::c_void;

struct Counter(Handle);

impl Counter {
    fn value(&self) -> f32 {
        let mut value: PDH_FMT_COUNTERVALUE = unsafe { std::mem::zeroed() };
        let status = unsafe {
            PdhGetFormattedCounterValue(self.0, PDH_FMT_DOUBLE, std::ptr::null_mut(), &mut value)
        };
        if status == 0 {
            unsafe { value.Anonymous.doubleValue as f32 }
        } else {
            0.0
        }
    }

    /// All instances of a wildcard counter.
    fn instances(&self, into: &mut Vec<(String, f64)>, buffer: &mut Vec<u64>) {
        into.clear();
        let mut size = 0u32;
        let mut count = 0u32;
        let status = unsafe {
            PdhGetFormattedCounterArrayW(
                self.0,
                PDH_FMT_DOUBLE,
                &mut size,
                &mut count,
                std::ptr::null_mut(),
            )
        };
        if status != PDH_MORE_DATA || size == 0 {
            return;
        }
        buffer.resize((size as usize).div_ceil(8), 0);
        let items = buffer.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>();
        let status = unsafe {
            PdhGetFormattedCounterArrayW(self.0, PDH_FMT_DOUBLE, &mut size, &mut count, items)
        };
        if status != 0 {
            return;
        }
        for item in unsafe { std::slice::from_raw_parts(items, count as usize) } {
            let name = unsafe { wide_z(item.szName) };
            let value = unsafe { item.FmtValue.Anonymous.doubleValue };
            into.push((name, value));
        }
    }
}

unsafe fn wide_z(pointer: *const u16) -> String {
    if pointer.is_null() {
        return String::new();
    }
    let mut length = 0;
    while unsafe { *pointer.add(length) } != 0 {
        length += 1;
    }
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(pointer, length) })
}

struct DiskCounters {
    drive: char,
    latency: Counter,
    queue: Counter,
    transfers: Counter,
    read: Counter,
    write: Counter,
    free_percent: Counter,
    busy: Option<Counter>,
}

pub struct SystemReader {
    query: Handle,
    cpu: Counter,
    cores: Option<Counter>,
    dpc: Counter,
    interrupt: Counter,
    performance: Option<Counter>,
    base_mhz: Option<Counter>,
    limit: Option<Counter>,
    pages_in: Counter,
    pages_out: Counter,
    net_down: Option<Counter>,
    net_up: Option<Counter>,
    thermal: Option<Counter>,
    disks: Vec<DiskCounters>,
    logical_cpus: u32,
    scratch: Vec<(String, f64)>,
    buffer: Vec<u64>,
}

// Only the owning thread uses the query.
unsafe impl Send for SystemReader {}

fn add_counter(query: Handle, path: &str) -> Result<Counter, String> {
    let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
    let mut counter = std::ptr::null_mut();
    let status = unsafe { PdhAddEnglishCounterW(query, wide.as_ptr(), 0, &mut counter) };
    if status == 0 {
        Ok(Counter(counter))
    } else {
        Err(format!("PDH counter {path}: 0x{status:08X}"))
    }
}

/// Processor name detected by Windows at boot.
pub fn cpu_name() -> Option<String> {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    let wide = |text: &str| -> Vec<u16> { text.encode_utf16().chain(Some(0)).collect() };
    let key = wide("HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0");
    let value = wide("ProcessorNameString");
    let mut buffer = [0u16; 128];
    let mut size = size_of_val(&buffer) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    let end = buffer.iter().position(|unit| *unit == 0).unwrap_or(0);
    Some(String::from_utf16_lossy(&buffer[..end]).trim().to_string())
}

/// Bounding rectangle of all monitors, given as left, top, width and height.
pub fn virtual_screen() -> (i32, i32, i32, i32) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN,
    };
    unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    }
}

/// Seconds since boot.
pub fn uptime_seconds() -> u64 {
    unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() / 1000 }
}

/// Local fixed disk volumes, e.g. `['C', 'D']`.
pub fn fixed_drives() -> Vec<char> {
    use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
    const DRIVE_FIXED: u32 = 3;
    let mask = unsafe { GetLogicalDrives() };
    (0u8..26)
        .filter(|bit| mask & (1 << bit) != 0)
        .map(|bit| char::from(b'A' + bit))
        .filter(|drive| {
            let root: Vec<u16> = format!("{drive}:\\")
                .encode_utf16()
                .chain(Some(0))
                .collect();
            unsafe { GetDriveTypeW(root.as_ptr()) == DRIVE_FIXED }
        })
        .collect()
}

/// Volume size and free space.
pub fn drive_space(drive: char) -> Option<(u64, u64)> {
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let root: Vec<u16> = format!("{drive}:\\")
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let (mut free, mut total) = (0u64, 0u64);
    let ok =
        unsafe { GetDiskFreeSpaceExW(root.as_ptr(), &mut free, &mut total, std::ptr::null_mut()) };
    (ok != 0).then_some((total, free))
}

impl SystemReader {
    pub fn new() -> Result<Self, String> {
        let mut query = std::ptr::null_mut();
        let status = unsafe { PdhOpenQueryW(std::ptr::null(), 0, &mut query) };
        if status != 0 {
            return Err(format!("PdhOpenQuery: 0x{status:08X}"));
        }
        let mut disks = Vec::new();
        for drive in fixed_drives() {
            disks.push(DiskCounters {
                drive,
                latency: add_counter(
                    query,
                    &format!(r"\LogicalDisk({drive}:)\Avg. Disk sec/Transfer"),
                )?,
                queue: add_counter(
                    query,
                    &format!(r"\LogicalDisk({drive}:)\Current Disk Queue Length"),
                )?,
                transfers: add_counter(
                    query,
                    &format!(r"\LogicalDisk({drive}:)\Disk Transfers/sec"),
                )?,
                read: add_counter(
                    query,
                    &format!(r"\LogicalDisk({drive}:)\Disk Read Bytes/sec"),
                )?,
                write: add_counter(
                    query,
                    &format!(r"\LogicalDisk({drive}:)\Disk Write Bytes/sec"),
                )?,
                free_percent: add_counter(query, &format!(r"\LogicalDisk({drive}:)\% Free Space"))?,
                busy: add_counter(query, &format!(r"\LogicalDisk({drive}:)\% Idle Time")).ok(),
            });
        }
        let optional = |path: &str| add_counter(query, path).ok();
        let reader = Self {
            query,
            cpu: add_counter(query, r"\Processor(_Total)\% Processor Time")?,
            cores: optional(r"\Processor(*)\% Processor Time"),
            dpc: add_counter(query, r"\Processor(_Total)\% DPC Time")?,
            interrupt: add_counter(query, r"\Processor(_Total)\% Interrupt Time")?,
            performance: optional(r"\Processor Information(_Total)\% Processor Performance"),
            base_mhz: optional(r"\Processor Information(_Total)\Processor Frequency"),
            limit: optional(r"\Processor Information(_Total)\% Performance Limit"),
            pages_in: add_counter(query, r"\Memory\Pages Input/sec")?,
            pages_out: add_counter(query, r"\Memory\Pages Output/sec")?,
            net_down: optional(r"\Network Interface(*)\Bytes Received/sec"),
            net_up: optional(r"\Network Interface(*)\Bytes Sent/sec"),
            thermal: optional(r"\Thermal Zone Information(*)\Temperature"),
            disks,
            logical_cpus: std::thread::available_parallelism()
                .map_or(1, |value| value.get() as u32),
            scratch: Vec::new(),
            buffer: Vec::new(),
        };
        // Rate counters need two samples.
        unsafe { PdhCollectQueryData(query) };
        Ok(reader)
    }

    fn sum_instances(&mut self, pick: fn(&Self) -> Option<&Counter>) -> f32 {
        let mut scratch = std::mem::take(&mut self.scratch);
        let mut buffer = std::mem::take(&mut self.buffer);
        let mut total = 0.0;
        if let Some(counter) = pick(self) {
            counter.instances(&mut scratch, &mut buffer);
            total = scratch.iter().map(|(_, value)| *value).sum::<f64>() as f32;
        }
        self.scratch = scratch;
        self.buffer = buffer;
        total
    }

    fn core_loads(&mut self) -> Vec<f32> {
        let mut scratch = std::mem::take(&mut self.scratch);
        let mut buffer = std::mem::take(&mut self.buffer);
        let mut cores: Vec<(u32, f32)> = Vec::new();
        if let Some(counter) = &self.cores {
            counter.instances(&mut scratch, &mut buffer);
            cores = scratch
                .iter()
                .filter_map(|(name, value)| Some((name.parse().ok()?, *value as f32)))
                .collect();
        }
        self.scratch = scratch;
        self.buffer = buffer;
        cores.sort_by_key(|(index, _)| *index);
        cores.into_iter().map(|(_, value)| value).collect()
    }

    /// Highest reported ACPI temperature in °C. Many boards expose a fixed or coarse thermal
    /// zone.
    fn thermal_zone(&mut self) -> Option<f32> {
        let mut scratch = std::mem::take(&mut self.scratch);
        let mut buffer = std::mem::take(&mut self.buffer);
        let mut hottest = None;
        if let Some(counter) = &self.thermal {
            counter.instances(&mut scratch, &mut buffer);
            hottest = scratch
                .iter()
                .map(|(_, kelvin)| *kelvin as f32 - 273.15)
                .filter(|celsius| (1.0..130.0).contains(celsius))
                .reduce(f32::max);
        }
        self.scratch = scratch;
        self.buffer = buffer;
        hottest
    }

    /// Populates counter fields. The caller adds probe results, GPU metrics and process starts.
    pub fn read(&mut self) -> SystemMetric {
        unsafe { PdhCollectQueryData(self.query) };
        let mut memory: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        memory.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        unsafe { GlobalMemoryStatusEx(&mut memory) };

        let performance = self.performance.as_ref().map_or(0.0, Counter::value);
        let base = self.base_mhz.as_ref().map_or(0.0, Counter::value);
        let net_down = self.sum_instances(|reader| reader.net_down.as_ref());
        let net_up = self.sum_instances(|reader| reader.net_up.as_ref());
        let cores = self.core_loads();
        let thermal = self.thermal_zone();

        SystemMetric {
            cpu_percent: self.cpu.value(),
            cpu_cores: cores,
            cpu_mhz: base * performance / 100.0,
            cpu_limit_percent: self.limit.as_ref().map_or(0.0, Counter::value),
            thermal_zone_c: thermal,
            dpc_percent: self.dpc.value(),
            interrupt_percent: self.interrupt.value(),
            logical_cpus: self.logical_cpus,
            memory_available_bytes: memory.ullAvailPhys,
            memory_total_bytes: memory.ullTotalPhys,
            commit_used_bytes: memory
                .ullTotalPageFile
                .saturating_sub(memory.ullAvailPageFile),
            commit_limit_bytes: memory.ullTotalPageFile,
            pages_in_per_s: self.pages_in.value(),
            pages_out_per_s: self.pages_out.value(),
            net_down_per_s: net_down,
            net_up_per_s: net_up,
            disks: self
                .disks
                .iter()
                .map(|disk| DiskMetric {
                    label: disk.drive.to_string(),
                    latency_ms: disk.latency.value() * 1000.0,
                    queue: disk.queue.value(),
                    transfers_per_s: disk.transfers.value(),
                    read_per_s: disk.read.value(),
                    write_per_s: disk.write.value(),
                    free_percent: Some(disk.free_percent.value()),
                    busy_percent: disk.busy.as_ref().map_or(0.0, |busy| 100.0 - busy.value()),
                })
                .collect(),
            ..SystemMetric::default()
        }
    }
}

impl Drop for SystemReader {
    fn drop(&mut self) {
        unsafe { PdhCloseQuery(self.query) };
    }
}

/// GPU utilization and memory by process and adapter.
///
/// Resolving every PDH instance costs considerably more than reading the other counters. The
/// caller samples these infrequently outside the regular sampling loop.
pub struct GpuProcessReader {
    query: Handle,
    engines: Counter,
    memory: Option<Counter>,
    /// Identifiers of the cards in system order, as in [`crate::gpu::Adapters::keys`].
    cards: Vec<String>,
    /// Memory used on each GPU, an upper bound for per-process readings.
    adapters: Option<Counter>,
    /// System memory shared with each GPU.
    adapters_shared: Option<Counter>,
    scratch: Vec<(String, f64)>,
    buffer: Vec<u64>,
}

unsafe impl Send for GpuProcessReader {}

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct GpuProcess {
    /// Busiest engine across all cards.
    pub percent: f32,
    /// Busiest engine on each card, in system order.
    pub cards: GpuLoads,
    pub memory_bytes: u64,
}

/// Adapter readings. Missing values indicate unavailable counters.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct AdapterLoad {
    /// Use the adapter's busiest engine, as Task Manager does.
    pub percent: Option<f32>,
    pub dedicated_bytes: Option<u64>,
    pub shared_bytes: Option<u64>,
}

/// One sample with process totals across all cards and adapter readings keyed by
/// [`crate::gpu::luid_key`].
#[derive(Clone, Default, Debug, PartialEq)]
pub struct GpuReading {
    pub processes: HashMap<u32, GpuProcess>,
    pub adapters: HashMap<String, AdapterLoad>,
}

/// Lowercase adapter identifier (`luid_0x…_0x…`) from an engine or memory instance.
fn luid_of(instance: &str) -> Option<String> {
    let start = instance.find("luid_")?;
    let rest = &instance[start..];
    let end = rest.find("_phys").unwrap_or(rest.len());
    Some(rest[..end].to_ascii_lowercase())
}

fn pid_of(instance: &str) -> Option<u32> {
    instance
        .strip_prefix("pid_")?
        .split('_')
        .next()?
        .parse()
        .ok()
}

/// Engine identifier without the PID, e.g. `luid_..._phys_0_eng_3_engtype_3D`.
fn engine_of(instance: &str) -> &str {
    instance
        .find("_luid_")
        .map_or(instance, |at| &instance[at..])
}

/// Adapter for a process instance in `GPU Adapter Memory` format, e.g. `luid_..._phys_0`.
fn adapter_of(instance: &str) -> &str {
    instance
        .find("_luid_")
        .map_or(instance, |at| &instance[at + 1..])
}

/// Windows sometimes reports impossible per-process readings, such as 16 TB on a card using 3 GB
/// in total. A process cannot use more than the entire card.
fn plausible_process_memory(value: f64, adapter_usage: Option<f64>) -> bool {
    value.is_finite()
        && value >= 0.0
        && adapter_usage.is_none_or(|adapter| value <= adapter * 1.05 + ADAPTER_SLACK_BYTES)
}

/// Allow for the time difference between process and adapter readings.
const ADAPTER_SLACK_BYTES: f64 = 64.0 * 1024.0 * 1024.0;

/// Loads per process and adapter from the instances of the engine counter. As in Task Manager, the
/// busiest engine counts.
fn engine_loads(instances: &[(String, f64)], cards: &[String]) -> GpuReading {
    let mut reading = GpuReading::default();
    let mut per_process: HashMap<(u32, &str), f64> = HashMap::new();
    // For each adapter, sum each engine's usage across processes and take the busiest engine.
    let mut per_engine: HashMap<&str, f64> = HashMap::new();
    for (instance, value) in instances {
        if let Some(pid) = pid_of(instance) {
            *per_process.entry((pid, engine_of(instance))).or_default() += *value;
            *per_engine.entry(engine_of(instance)).or_default() += *value;
        }
    }
    let mut card_of: HashMap<&str, usize> = HashMap::new();
    for (engine, value) in per_engine {
        let Some(key) = luid_of(engine) else {
            continue;
        };
        if let Some(card) = cards.iter().position(|card| *card == key) {
            card_of.insert(engine, card);
        }
        let load = reading.adapters.entry(key).or_default();
        load.percent = Some(load.percent.unwrap_or(0.0).max(value as f32));
    }
    for ((pid, engine), value) in per_process {
        let entry = reading.processes.entry(pid).or_default();
        entry.percent = entry.percent.max(value as f32);
        let card = card_of.get(engine).copied();
        if let Some(load) = card.and_then(|card| entry.cards.get_mut(card)) {
            *load = load.max(value as f32);
        }
    }
    reading
}

impl GpuProcessReader {
    /// `cards` names the cards in system order. See [`crate::gpu::Adapters::keys`].
    pub fn new(cards: Vec<String>) -> Option<Self> {
        let mut query = std::ptr::null_mut();
        if unsafe { PdhOpenQueryW(std::ptr::null(), 0, &mut query) } != 0 {
            return None;
        }
        let engines = add_counter(query, r"\GPU Engine(*)\Utilization Percentage").ok()?;
        let memory = add_counter(query, r"\GPU Process Memory(*)\Dedicated Usage").ok();
        let adapters = add_counter(query, r"\GPU Adapter Memory(*)\Dedicated Usage").ok();
        let adapters_shared = add_counter(query, r"\GPU Adapter Memory(*)\Shared Usage").ok();
        unsafe { PdhCollectQueryData(query) };
        Some(Self {
            query,
            engines,
            memory,
            cards,
            adapters,
            adapters_shared,
            scratch: Vec::new(),
            buffer: Vec::new(),
        })
    }

    pub fn read(&mut self) -> GpuReading {
        if unsafe { PdhCollectQueryData(self.query) } != 0 {
            return GpuReading::default();
        }
        self.engines.instances(&mut self.scratch, &mut self.buffer);
        let mut reading = engine_loads(&self.scratch, &self.cards);
        let mut adapter_usage: HashMap<String, f64> = HashMap::new();
        if let Some(adapters) = &self.adapters {
            adapters.instances(&mut self.scratch, &mut self.buffer);
            for (instance, value) in &self.scratch {
                if let Some(key) = luid_of(instance) {
                    let load = reading.adapters.entry(key).or_default();
                    load.dedicated_bytes = Some(load.dedicated_bytes.unwrap_or(0) + *value as u64);
                }
            }
            adapter_usage.extend(self.scratch.drain(..));
        }
        if let Some(shared) = &self.adapters_shared {
            shared.instances(&mut self.scratch, &mut self.buffer);
            for (instance, value) in &self.scratch {
                if let Some(key) = luid_of(instance) {
                    let load = reading.adapters.entry(key).or_default();
                    load.shared_bytes = Some(load.shared_bytes.unwrap_or(0) + *value as u64);
                }
            }
        }
        if let Some(memory) = &self.memory {
            memory.instances(&mut self.scratch, &mut self.buffer);
            for (instance, value) in &self.scratch {
                let Some(pid) = pid_of(instance) else {
                    continue;
                };
                let adapter = adapter_usage.get(adapter_of(instance)).copied();
                if plausible_process_memory(*value, adapter) {
                    reading.processes.entry(pid).or_default().memory_bytes += *value as u64;
                }
            }
        }
        reading
    }
}

impl Drop for GpuProcessReader {
    fn drop(&mut self) {
        unsafe { PdhCloseQuery(self.query) };
    }
}

#[cfg(test)]
mod tests {
    use super::{
        GpuProcessReader, SystemReader, adapter_of, drive_space, engine_loads, engine_of,
        fixed_drives, pid_of, plausible_process_memory,
    };

    #[test]
    fn process_gpu_memory_above_the_whole_card_is_ignored() {
        let instance = "pid_17688_luid_0x00000000_0x00013902_phys_0";
        assert_eq!(adapter_of(instance), "luid_0x00000000_0x00013902_phys_0");
        let card = Some(2_758_819_840.0);
        assert!(!plausible_process_memory(15_993_308_917_760.0, card));
        assert!(plausible_process_memory(1_500_000_000.0, card));
        assert!(plausible_process_memory(1_500_000_000.0, None));
        assert!(!plausible_process_memory(-1.0, None));
    }
    use std::time::{Duration, Instant};

    #[test]
    fn names_the_processor_and_knows_the_uptime() {
        let name = super::cpu_name().expect("Prozessorname");
        assert!(name.len() > 3, "{name}");
        assert!(super::uptime_seconds() > 0);
    }

    #[test]
    fn finds_at_least_one_drive_with_space() {
        let drives = fixed_drives();
        assert!(!drives.is_empty());
        let (total, free) = drive_space(drives[0]).expect("Platz");
        assert!(total > 0 && free <= total);
    }

    #[test]
    fn reads_plausible_values_on_german_windows_too() {
        let mut reader = SystemReader::new().expect("PDH");
        std::thread::sleep(Duration::from_millis(600));
        let metric = reader.read();
        assert!(metric.logical_cpus >= 1);
        assert!(metric.memory_total_bytes > 0);
        assert!(metric.commit_limit_bytes >= metric.memory_total_bytes / 2);
        assert!((0.0..=100.5).contains(&metric.cpu_percent));
        assert_eq!(metric.disks.len(), fixed_drives().len());
        assert_eq!(metric.cpu_cores.len(), metric.logical_cpus as usize);
        assert!(metric.cpu_mhz > 100.0, "Takt: {}", metric.cpu_mhz);
        assert!(metric.disks[0].free_percent.unwrap() > 0.0);
        assert!(metric.net_down_per_s >= 0.0);
    }

    #[test]
    fn parses_gpu_instance_names() {
        let name = "pid_1124_luid_0x00000000_0x0000FB3B_phys_0_eng_0_engtype_3D";
        assert_eq!(pid_of(name), Some(1124));
        assert_eq!(
            engine_of(name),
            "_luid_0x00000000_0x0000FB3B_phys_0_eng_0_engtype_3D"
        );
        assert_eq!(pid_of("total"), None);
    }

    #[test]
    fn loads_are_told_apart_by_card_and_engine() {
        let engine = |pid: u32, card: u32, engine: u32| {
            format!("pid_{pid}_luid_0x00000000_0x0000FB3{card}_phys_0_eng_{engine}_engtype_3D")
        };
        let cards = ["luid_0x00000000_0x0000fb30", "luid_0x00000000_0x0000fb31"];
        let instances = [
            (engine(1, 0, 0), 30.0),
            (engine(1, 1, 0), 50.0),
            (engine(1, 1, 3), 20.0),
            (engine(2, 0, 0), 12.0),
            // An adapter outside the list, such as a software renderer.
            (engine(3, 7, 0), 9.0),
        ];
        let reading = engine_loads(&instances, &cards.map(str::to_string));
        let load = |pid: u32| {
            let process = reading.processes[&pid];
            (process.percent, process.cards)
        };
        assert_eq!(load(1), (50.0, [30.0, 50.0, 0.0, 0.0]));
        assert_eq!(load(2), (12.0, [12.0, 0.0, 0.0, 0.0]));
        assert_eq!(load(3), (9.0, [0.0; 4]));
        assert_eq!(reading.adapters[cards[0]].percent, Some(42.0));
        assert_eq!(reading.adapters[cards[1]].percent, Some(50.0));
    }

    #[test]
    fn gpu_process_reader_stays_within_budget_when_present() {
        let Some(mut reader) = GpuProcessReader::new(Vec::new()) else {
            return;
        };
        std::thread::sleep(Duration::from_millis(300));
        let begin = Instant::now();
        let _ = reader.read();
        // Even outside the regular loop, sampling should finish in under two seconds.
        assert!(
            begin.elapsed() < Duration::from_secs(2),
            "{:?}",
            begin.elapsed()
        );
    }
}
