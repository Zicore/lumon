//! Like Task Manager, Lumon uses the graphics driver (D3DKMT) to list adapters and read their
//! names, memory capacities and temperatures where available. GPU counters
//! ([`crate::system::GpuProcessReader`]) supply utilization and memory usage. For NVIDIA cards,
//! Lumon loads NVML at runtime for temperature, fan speed and power. PCI addresses identify cards
//! across APIs even when enumeration order differs.

use std::collections::HashMap;

use mon_model::GpuMetric;

use crate::system::AdapterLoad;
use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

const NVML_SUCCESS: i32 = 0;
const TEMPERATURE_GPU: u32 = 0;

#[repr(C)]
#[derive(Default)]
struct Utilization {
    gpu: u32,
    memory: u32,
}

#[repr(C)]
#[derive(Default)]
struct Memory {
    total: u64,
    free: u64,
    used: u64,
}

/// `nvmlPciInfo_t`.
#[repr(C)]
#[derive(Default)]
struct PciInfo {
    bus_id_legacy: [u8; 16],
    domain: u32,
    bus: u32,
    device: u32,
    device_id: u32,
    subsystem_id: u32,
    bus_id: [u8; 32],
}

/// PCI address shared by the graphics driver and NVML. Each may list cards in a different order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PciLocation {
    pub bus: u32,
    pub device: u32,
}

type Device = *mut core::ffi::c_void;
type Init = unsafe extern "C" fn() -> i32;
type GetCount = unsafe extern "C" fn(*mut u32) -> i32;
type GetHandle = unsafe extern "C" fn(u32, *mut Device) -> i32;
type GetPciInfo = unsafe extern "C" fn(Device, *mut PciInfo) -> i32;
type GetUtilization = unsafe extern "C" fn(Device, *mut Utilization) -> i32;
type GetTemperature = unsafe extern "C" fn(Device, u32, *mut u32) -> i32;
type GetValue = unsafe extern "C" fn(Device, *mut u32) -> i32;
type GetMemory = unsafe extern "C" fn(Device, *mut Memory) -> i32;

/// Maximum number of NVIDIA cards to sample.
const MAX_NVML_DEVICES: u32 = 16;

pub struct Nvml {
    /// Each card needs a PCI address to match it to an adapter.
    devices: Vec<(PciLocation, Device)>,
    utilization: GetUtilization,
    temperature: GetTemperature,
    fan: Option<GetValue>,
    power: Option<GetValue>,
    memory: GetMemory,
}

// NVML is thread-safe and the handle remains valid throughout its use.
unsafe impl Send for Nvml {}

fn symbol<T: Copy>(library: HMODULE, name: &str) -> Option<T> {
    debug_assert_eq!(size_of::<T>(), size_of::<usize>());
    let name: Vec<u8> = name.bytes().chain(Some(0)).collect();
    let address = unsafe { GetProcAddress(library, name.as_ptr()) }?;
    // The caller supplies the function type specified by NVML.
    Some(unsafe { std::mem::transmute_copy(&address) })
}

impl Nvml {
    /// `None` if the NVIDIA driver is missing or no GPU is detected.
    pub fn open() -> Option<Self> {
        let path: Vec<u16> = "nvml.dll".encode_utf16().chain(Some(0)).collect();
        let library = unsafe { LoadLibraryW(path.as_ptr()) };
        if library.is_null() {
            return None;
        }
        let init: Init = symbol(library, "nvmlInit_v2")?;
        let get_count: GetCount = symbol(library, "nvmlDeviceGetCount_v2")?;
        let get_handle: GetHandle = symbol(library, "nvmlDeviceGetHandleByIndex_v2")?;
        let get_pci: GetPciInfo = symbol(library, "nvmlDeviceGetPciInfo_v3")
            .or_else(|| symbol(library, "nvmlDeviceGetPciInfo_v2"))?;
        if unsafe { init() } != NVML_SUCCESS {
            return None;
        }
        let mut count = 0u32;
        if unsafe { get_count(&mut count) } != NVML_SUCCESS {
            return None;
        }
        let devices: Vec<(PciLocation, Device)> = (0..count.min(MAX_NVML_DEVICES))
            .filter_map(|index| {
                let mut device: Device = std::ptr::null_mut();
                let mut pci = PciInfo::default();
                (unsafe { get_handle(index, &mut device) } == NVML_SUCCESS
                    && unsafe { get_pci(device, &mut pci) } == NVML_SUCCESS)
                    .then_some((
                        PciLocation {
                            bus: pci.bus,
                            device: pci.device,
                        },
                        device,
                    ))
            })
            .collect();
        if devices.is_empty() {
            return None;
        }
        Some(Self {
            devices,
            utilization: symbol(library, "nvmlDeviceGetUtilizationRates")?,
            temperature: symbol(library, "nvmlDeviceGetTemperature")?,
            fan: symbol(library, "nvmlDeviceGetFanSpeed"),
            power: symbol(library, "nvmlDeviceGetPowerUsage"),
            memory: symbol(library, "nvmlDeviceGetMemoryInfo")?,
        })
    }

    /// PCI addresses in NVML enumeration order.
    pub fn locations(&self) -> Vec<PciLocation> {
        self.devices.iter().map(|(location, _)| *location).collect()
    }

    /// Readings for the card at this PCI address, or `None` if NVML has no match.
    pub fn read(&self, at: PciLocation) -> Option<GpuMetric> {
        let device = self.devices.iter().find(|(location, _)| *location == at)?.1;
        let mut utilization = Utilization::default();
        let mut temperature = 0u32;
        let mut memory = Memory::default();
        let ok = unsafe {
            (self.utilization)(device, &mut utilization) == NVML_SUCCESS
                && (self.temperature)(device, TEMPERATURE_GPU, &mut temperature) == NVML_SUCCESS
                && (self.memory)(device, &mut memory) == NVML_SUCCESS
        };
        if !ok {
            return None;
        }
        let value = |getter: Option<GetValue>| -> Option<u32> {
            let getter = getter?;
            let mut result = 0u32;
            (unsafe { getter(device, &mut result) } == NVML_SUCCESS).then_some(result)
        };
        Some(GpuMetric {
            utilization_percent: Some(utilization.gpu as f32),
            temperature_c: Some(temperature as f32),
            fan_percent: value(self.fan).map(|percent| percent as f32),
            power_w: value(self.power).map(|milliwatts| milliwatts as f32 / 1000.0),
            memory_used_bytes: Some(memory.used),
            memory_total_bytes: Some(memory.total),
            shared_used_bytes: None,
        })
    }
}

const QUERY_SEGMENT_SIZE: u32 = 3;
const QUERY_ADAPTER_ADDRESS: u32 = 6;
const QUERY_REGISTRY_INFO: u32 = 8;
const QUERY_ADAPTER_TYPE: u32 = 15;
/// `D3DKMT_ADAPTERTYPE` flags.
const TYPE_RENDER: u32 = 1 << 0;
const TYPE_SOFTWARE: u32 = 1 << 2;
const TYPE_INDIRECT_DISPLAY: u32 = 1 << 6;
const QUERY_PERF_DATA: u32 = 62;
const MAX_ADAPTERS: usize = 16;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct AdapterInfo {
    handle: u32,
    luid_low: u32,
    luid_high: i32,
    sources: u32,
    present_regions: i32,
}

#[repr(C)]
struct EnumAdapters {
    count: u32,
    adapters: *mut AdapterInfo,
}

#[repr(C)]
struct QueryInfo {
    adapter: u32,
    kind: u32,
    data: *mut core::ffi::c_void,
    size: u32,
}

#[repr(C)]
#[derive(Default)]
struct SegmentSize {
    dedicated_video: u64,
    dedicated_system: u64,
    shared_system: u64,
}

#[repr(C)]
#[derive(Default)]
struct PerfData {
    physical_adapter: u32,
    memory_frequency: u64,
    max_memory_frequency: u64,
    max_memory_frequency_oc: u64,
    memory_bandwidth: u64,
    pcie_bandwidth: u64,
    fan_rpm: u32,
    /// Power in tenths of a percent of maximum power.
    power: u32,
    /// Temperature in tenths of a degree Celsius.
    temperature: u32,
    power_state_override: u8,
}

/// `D3DKMT_ADAPTERADDRESS`.
#[repr(C)]
#[derive(Default)]
struct AdapterAddress {
    bus: u32,
    device: u32,
    function: u32,
}

#[repr(C)]
struct RegistryInfo {
    adapter_string: [u16; 260],
    bios_string: [u16; 260],
    dac_type: [u16; 260],
    chip_type: [u16; 260],
}

impl Default for RegistryInfo {
    fn default() -> Self {
        Self {
            adapter_string: [0; 260],
            bios_string: [0; 260],
            dac_type: [0; 260],
            chip_type: [0; 260],
        }
    }
}

#[repr(C)]
struct CloseAdapter {
    adapter: u32,
}

#[link(name = "gdi32")]
unsafe extern "system" {
    fn D3DKMTEnumAdapters2(enumerate: *mut EnumAdapters) -> i32;
    fn D3DKMTQueryAdapterInfo(query: *mut QueryInfo) -> i32;
    fn D3DKMTCloseAdapter(close: *const CloseAdapter) -> i32;
}

fn query<T: Default>(adapter: u32, kind: u32) -> Option<T> {
    let mut value = T::default();
    let mut request = QueryInfo {
        adapter,
        kind,
        data: (&raw mut value).cast(),
        size: size_of::<T>() as u32,
    };
    (unsafe { D3DKMTQueryAdapterInfo(&mut request) } == 0).then_some(value)
}

/// A graphics adapter as listed in Task Manager (GPU 0, GPU 1, etc.).
struct Adapter {
    handle: u32,
    /// Lowercase identifier used by GPU counters, e.g. `luid_0x00000000_0x00013d93`.
    key: String,
    name: String,
    dedicated_bytes: u64,
    /// May be absent for adapters without a PCI device.
    location: Option<PciLocation>,
}

/// Compute-capable graphics adapters. Like Task Manager, exclude display-only devices such as
/// virtual monitors and the Windows software renderer.
pub struct Adapters {
    list: Vec<Adapter>,
}

// The handles are valid throughout the process.
unsafe impl Send for Adapters {}

/// Lowercase counter identifier for a LUID.
pub fn luid_key(high: i32, low: u32) -> String {
    format!("luid_0x{:08x}_0x{low:08x}", high as u32)
}

/// Text from a fixed-length UTF-16 field.
fn wide_text(units: &[u16]) -> String {
    let end = units
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(units.len());
    String::from_utf16_lossy(&units[..end]).trim().to_string()
}

impl Adapters {
    /// May be empty on a VM without a graphics driver.
    pub fn open() -> Self {
        let mut list = [AdapterInfo::default(); MAX_ADAPTERS];
        let mut request = EnumAdapters {
            count: MAX_ADAPTERS as u32,
            adapters: list.as_mut_ptr(),
        };
        if unsafe { D3DKMTEnumAdapters2(&mut request) } != 0 {
            return Self { list: Vec::new() };
        }
        let mut adapters = Vec::new();
        for info in &list[..(request.count as usize).min(MAX_ADAPTERS)] {
            let kind = query::<u32>(info.handle, QUERY_ADAPTER_TYPE).unwrap_or(TYPE_RENDER);
            let rendering =
                kind & TYPE_RENDER != 0 && kind & (TYPE_SOFTWARE | TYPE_INDIRECT_DISPLAY) == 0;
            let key = luid_key(info.luid_high, info.luid_low);
            // Count each card once even if it appears multiple times.
            if !rendering || adapters.iter().any(|known: &Adapter| known.key == key) {
                unsafe {
                    D3DKMTCloseAdapter(&CloseAdapter {
                        adapter: info.handle,
                    })
                };
                continue;
            }
            let name = query::<RegistryInfo>(info.handle, QUERY_REGISTRY_INFO)
                .map(|registry| wide_text(&registry.adapter_string))
                .unwrap_or_default();
            adapters.push(Adapter {
                handle: info.handle,
                key,
                location: query::<AdapterAddress>(info.handle, QUERY_ADAPTER_ADDRESS).map(
                    |address| PciLocation {
                        bus: address.bus,
                        device: address.device,
                    },
                ),
                name,
                dedicated_bytes: query::<SegmentSize>(info.handle, QUERY_SEGMENT_SIZE)
                    .map_or(0, |size| size.dedicated_video),
            });
        }
        Self { list: adapters }
    }

    /// Names in the order returned by [`Adapters::read`].
    pub fn names(&self) -> Vec<String> {
        self.list
            .iter()
            .map(|adapter| adapter.name.clone())
            .collect()
    }

    /// Counter identifiers in the order returned by [`Adapters::read`], as in [`luid_key`].
    pub fn keys(&self) -> Vec<String> {
        self.list
            .iter()
            .map(|adapter| adapter.key.clone())
            .collect()
    }

    /// Readings by adapter. `loads` contains GPU counter data keyed by [`luid_key`]. NVML
    /// supplies additional readings for cards with matching PCI addresses.
    pub fn read(
        &self,
        loads: &HashMap<String, AdapterLoad>,
        nvml: Option<&Nvml>,
    ) -> Vec<GpuMetric> {
        let locations: Vec<Option<PciLocation>> =
            self.list.iter().map(|adapter| adapter.location).collect();
        let matched = nvml.map_or_else(
            || vec![None; locations.len()],
            |nvml| match_nvml(&locations, &nvml.locations()),
        );
        self.list
            .iter()
            .zip(matched)
            .map(|(adapter, nvml_at)| {
                let load = loads.get(&adapter.key).copied().unwrap_or_default();
                let total = (adapter.dedicated_bytes > 0).then_some(adapter.dedicated_bytes);
                let temperature = query::<PerfData>(adapter.handle, QUERY_PERF_DATA)
                    .map(|perf| perf.temperature)
                    .filter(|tenths| *tenths > 0)
                    .map(|tenths| tenths as f32 / 10.0);
                let mut metric = GpuMetric {
                    utilization_percent: load.percent.map(|percent| percent.min(100.0)),
                    temperature_c: temperature,
                    fan_percent: None,
                    power_w: None,
                    memory_used_bytes: total.and(load.dedicated_bytes),
                    memory_total_bytes: total,
                    shared_used_bytes: load.shared_bytes,
                };
                if let Some(official) = nvml_at.zip(nvml).and_then(|(at, nvml)| nvml.read(at)) {
                    metric = GpuMetric {
                        shared_used_bytes: metric.shared_used_bytes,
                        ..official
                    };
                }
                metric
            })
            .collect()
    }
}

/// Matches each adapter to an NVML card by PCI address. Without a unique match, use driver
/// readings alone.
fn match_nvml(adapters: &[Option<PciLocation>], nvml: &[PciLocation]) -> Vec<Option<PciLocation>> {
    adapters
        .iter()
        .map(|location| {
            let location = (*location)?;
            let mut hits = nvml.iter().filter(|known| **known == location);
            let hit = *hits.next()?;
            hits.next().is_none().then_some(hit)
        })
        .collect()
}

impl Drop for Adapters {
    fn drop(&mut self) {
        for adapter in &self.list {
            unsafe {
                D3DKMTCloseAdapter(&CloseAdapter {
                    adapter: adapter.handle,
                })
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::{Adapters, Nvml, PciLocation, luid_key, match_nvml};

    /// Each card must have a name and valid readings. The count cannot exceed the device list
    /// length. The list may be empty on VMs such as CI runners.
    #[test]
    fn every_adapter_has_a_name_and_plausible_values() {
        let adapters = Adapters::open();
        let names = adapters.names();
        let metrics = adapters.read(&HashMap::new(), Nvml::open().as_ref());
        assert_eq!(names.len(), metrics.len());
        for (name, metric) in names.iter().zip(&metrics) {
            assert!(!name.is_empty());
            assert!(
                !name.contains("Basic Render"),
                "Software-Grafik zählt nicht"
            );
            assert!(
                metric
                    .temperature_c
                    .is_none_or(|celsius| (1.0..130.0).contains(&celsius)),
                "{name}: {metric:?}"
            );
            if let (Some(used), Some(total)) = (metric.memory_used_bytes, metric.memory_total_bytes)
            {
                assert!(used <= total, "{name}: {metric:?}");
            }
        }
    }

    #[test]
    fn counter_keys_match_the_driver_luid() {
        assert_eq!(luid_key(0, 0x13D93), "luid_0x00000000_0x00013d93");
        assert_eq!(luid_key(-1, 1), "luid_0xffffffff_0x00000001");
    }

    /// NVML uses its own enumeration order. Match cards by PCI address alone.
    #[test]
    fn nvml_values_follow_the_pci_location_not_the_order() {
        let at = |bus| PciLocation { bus, device: 0 };
        // GPU 0 is integrated (bus 0). NVML lists NVIDIA GPUs 1 and 2 in reverse order.
        let adapters = [Some(at(0)), Some(at(1)), Some(at(2)), None];
        assert_eq!(
            match_nvml(&adapters, &[at(2), at(1)]),
            vec![None, Some(at(1)), Some(at(2)), None]
        );
        // For ambiguous or unknown addresses, keep the driver readings.
        assert_eq!(
            match_nvml(&adapters, &[at(1), at(1), at(5)]),
            vec![None, None, None, None]
        );
    }

    #[test]
    fn reads_plausible_values_when_present() {
        // Skip this check on systems without an NVIDIA GPU, including some CI runners.
        let Some(nvml) = Nvml::open() else {
            return;
        };
        // The driver and NVML must report the same PCI address for NVML readings to appear.
        let adapters = Adapters::open();
        for at in nvml.locations() {
            assert!(
                adapters
                    .list
                    .iter()
                    .any(|adapter| adapter.location == Some(at)),
                "{at:?}"
            );
        }
        let metric = nvml.read(nvml.locations()[0]).expect("NVML-Werte");
        assert!(
            metric
                .utilization_percent
                .is_some_and(|load| (0.0..=100.0).contains(&load))
        );
        assert!(
            metric
                .temperature_c
                .is_some_and(|celsius| (1.0..130.0).contains(&celsius))
        );
        assert!(metric.memory_total_bytes.is_some_and(|total| total > 0));
    }
}
