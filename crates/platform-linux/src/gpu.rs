//! GPU metrics from NVML for NVIDIA and `sysfs` for AMD and Intel.
//!
//! Lumon loads NVML (`libnvidia-ml.so.1`) at runtime. The build has no NVML dependency.
//! NVIDIA metrics require the library and the service's explicit access to `/dev/nvidia*`.
//! AMD exposes utilization, memory, temperature, power and fan speed under
//! `/sys/class/drm/card*/device` without extra privileges. Intel exposes temperature and power or
//! energy through hwmon. Intel utilization requires driver performance counters (perf with
//! `CAP_PERFMON`) or access to other processes' counters. The service has neither. RC6 measures
//! time in a low-power state and cannot substitute for utilization. Intel dedicated GPU memory
//! usage is also unavailable.
//!
//! Each reading must be finite and within range for its unit. Missing or invalid values stay
//! unknown, distinct from zero. Lumon shows one GPU, preferring the first NVIDIA card, then AMD,
//! then Intel.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use mon_model::GpuMetric;

const AMD: &str = "0x1002";
const INTEL: &str = "0x8086";

fn read_text(path: &Path) -> Option<String> {
    Some(fs::read_to_string(path).ok()?.trim().to_string())
}

/// A finite, nonnegative number. Other values count as missing.
fn read_number(path: &Path) -> Option<f64> {
    read_text(path)?
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite() && *value >= 0.0)
}

fn percent(value: f64) -> Option<f32> {
    (0.0..=100.0).contains(&value).then_some(value as f32)
}

/// Converts millidegrees Celsius to °C and rejects implausible GPU temperatures.
fn celsius(milli: f64) -> Option<f32> {
    let value = milli / 1000.0;
    (0.0..=150.0).contains(&value).then_some(value as f32)
}

/// Cards under `drm` (`card0`, `card1`, etc.), excluding connectors.
fn cards(drm: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(drm) else {
        return Vec::new();
    };
    let mut cards: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    name.strip_prefix("card")
                        .is_some_and(|rest| rest.chars().all(|c| c.is_ascii_digit()))
                })
        })
        .collect();
    cards.sort();
    cards
}

fn first_hwmon(device: &Path) -> Option<PathBuf> {
    let mut entries: Vec<PathBuf> = fs::read_dir(device.join("hwmon"))
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .collect();
    entries.sort();
    entries.into_iter().next()
}

/// Used and total memory, only when both values are consistent.
fn memory(used: Option<f64>, total: Option<f64>) -> (Option<u64>, Option<u64>) {
    match (used, total) {
        (Some(used), Some(total)) if total > 0.0 && used <= total => {
            (Some(used as u64), Some(total as u64))
        }
        _ => (None, None),
    }
}

/// An AMD card and its sysfs files.
struct Amd {
    device: PathBuf,
    hwmon: Option<PathBuf>,
}

impl Amd {
    /// First AMD card under `drm` that reports utilization.
    fn find(drm: &Path) -> Option<Self> {
        cards(drm).into_iter().find_map(|card| {
            let device = card.join("device");
            let vendor = read_text(&device.join("vendor"))?;
            (vendor == AMD && device.join("gpu_busy_percent").exists()).then(|| Self {
                hwmon: first_hwmon(&device),
                device,
            })
        })
    }

    fn name(&self) -> Option<String> {
        read_text(&self.device.join("product_name")).filter(|name| !name.is_empty())
    }

    fn read(&self) -> GpuMetric {
        let hwmon = |file: &str| {
            self.hwmon
                .as_ref()
                .and_then(|dir| read_number(&dir.join(file)))
        };
        let (memory_used_bytes, memory_total_bytes) = memory(
            read_number(&self.device.join("mem_info_vram_used")),
            read_number(&self.device.join("mem_info_vram_total")),
        );
        GpuMetric {
            utilization_percent: read_number(&self.device.join("gpu_busy_percent"))
                .and_then(percent),
            temperature_c: hwmon("temp1_input").and_then(celsius),
            fan_percent: hwmon("pwm1")
                .filter(|pwm| *pwm <= 255.0)
                .and_then(|pwm| percent(pwm / 255.0 * 100.0)),
            power_w: hwmon("power1_average")
                .or_else(|| hwmon("power1_input"))
                .map(|micro| (micro / 1_000_000.0) as f32),
            memory_used_bytes,
            memory_total_bytes,
            shared_used_bytes: None,
        }
    }
}

/// An Intel card and its hwmon sensors.
struct Intel {
    device: PathBuf,
    hwmon: Option<PathBuf>,
    /// Previous energy reading in µJ, used to calculate power.
    last_energy: Option<(Instant, f64)>,
}

impl Intel {
    /// First Intel card under `drm` that reports temperature, power or energy. A detected card
    /// may lack individual metrics.
    fn find(drm: &Path) -> Option<Self> {
        cards(drm).into_iter().find_map(|card| {
            let device = card.join("device");
            if read_text(&device.join("vendor"))? != INTEL {
                return None;
            }
            let hwmon = first_hwmon(&device)?;
            let measurable = ["temp1_input", "power1_input", "energy1_input"]
                .iter()
                .any(|file| read_number(&hwmon.join(file)).is_some());
            measurable.then_some(Self {
                device,
                hwmon: Some(hwmon),
                last_energy: None,
            })
        })
    }

    fn name(&self) -> Option<String> {
        let id = read_text(&self.device.join("device"))?;
        Some(format!("Intel graphics ({id})"))
    }

    /// Current readings. Use `power1_input` if available until two energy readings allow a power
    /// calculation.
    fn read_at(&mut self, now: Instant) -> GpuMetric {
        let hwmon = |file: &str| {
            self.hwmon
                .as_ref()
                .and_then(|dir| read_number(&dir.join(file)))
        };
        let energy = hwmon("energy1_input");
        let from_energy = energy
            .zip(self.last_energy)
            .and_then(|(now_uj, (then, before))| {
                let elapsed_s = now.saturating_duration_since(then).as_secs_f64();
                (elapsed_s > 0.0 && now_uj >= before)
                    .then(|| ((now_uj - before) / 1_000_000.0 / elapsed_s) as f32)
            });
        self.last_energy = energy.map(|value| (now, value));
        GpuMetric {
            utilization_percent: None,
            temperature_c: hwmon("temp1_input").and_then(celsius),
            fan_percent: None,
            power_w: from_energy
                .or_else(|| hwmon("power1_input").map(|micro| (micro / 1_000_000.0) as f32)),
            memory_used_bytes: None,
            memory_total_bytes: None,
            shared_used_bytes: None,
        }
    }
}

enum Source {
    #[cfg(target_os = "linux")]
    Nvidia(nvml::Nvml<nvml::Dl>),
    Amd(Amd),
    Intel(Intel),
}

/// The GPU shown for this host, if any card provides metrics.
pub struct Gpu {
    source: Source,
    name: Option<String>,
}

impl Gpu {
    /// Finds a GPU with readable metrics. `sys` normally points to `/sys`.
    pub fn detect(sys: &Path) -> Option<Self> {
        #[cfg(target_os = "linux")]
        if let Some(nvml) = nvml::Dl::open().and_then(nvml::Nvml::open) {
            return Some(Self {
                name: nvml.name(),
                source: Source::Nvidia(nvml),
            });
        }
        Self::sysfs(sys)
    }

    /// AMD or Intel via `sysfs`, independent of driver libraries. Also used in tests.
    pub fn sysfs(sys: &Path) -> Option<Self> {
        let drm = sys.join("class/drm");
        if let Some(amd) = Amd::find(&drm) {
            return Some(Self {
                name: amd.name(),
                source: Source::Amd(amd),
            });
        }
        let intel = Intel::find(&drm)?;
        Some(Self {
            name: intel.name(),
            source: Source::Intel(intel),
        })
    }

    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// Metrics for this tick, or `None` if no readings are valid.
    pub fn read(&mut self) -> Option<GpuMetric> {
        let metric = match &mut self.source {
            #[cfg(target_os = "linux")]
            Source::Nvidia(nvml) => nvml.read(),
            Source::Amd(amd) => amd.read(),
            Source::Intel(intel) => intel.read_at(Instant::now()),
        };
        let any = metric.utilization_percent.is_some()
            || metric.temperature_c.is_some()
            || metric.fan_percent.is_some()
            || metric.power_w.is_some()
            || metric.memory_total_bytes.is_some();
        any.then_some(metric)
    }
}

#[cfg(any(target_os = "linux", test))]
mod nvml {
    //! NVML calls needed for sampling, with signatures from `nvml.h`. Every successful
    //! initialization has a matching `nvmlShutdown`, even if a later step fails.

    use std::ffi::{CStr, c_char, c_int, c_uint, c_void};

    use mon_model::GpuMetric;

    pub type Device = *mut c_void;
    pub const SUCCESS: c_int = 0;
    /// `NVML_TEMPERATURE_GPU`.
    const TEMPERATURE_GPU: c_int = 0;

    #[repr(C)]
    #[derive(Default)]
    pub struct Utilization {
        pub gpu: c_uint,
        pub memory: c_uint,
    }

    #[repr(C)]
    #[derive(Default)]
    pub struct Memory {
        pub total: u64,
        pub free: u64,
        pub used: u64,
    }

    /// Symbol source, either the actual library or a test double.
    pub trait Library {
        fn symbol(&self, name: &CStr) -> *mut c_void;
    }

    /// `libnvidia-ml.so.1`. Calls `dlclose` on drop.
    #[cfg(target_os = "linux")]
    pub struct Dl(*mut c_void);

    #[cfg(target_os = "linux")]
    impl Dl {
        pub fn open() -> Option<Self> {
            Self::open_named(c"libnvidia-ml.so.1")
        }

        /// Return `None` if the library is missing. Only construct `Dl` from a valid handle
        /// because `Drop` calls `dlclose` and `dlclose(NULL)` crashes.
        pub fn open_named(name: &CStr) -> Option<Self> {
            // SAFETY: The library name is NUL-terminated and we check the result of dlopen.
            let library = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
            if library.is_null() {
                return None;
            }
            Some(Self(library))
        }
    }

    #[cfg(target_os = "linux")]
    impl Library for Dl {
        fn symbol(&self, name: &CStr) -> *mut c_void {
            // SAFETY: The handle is valid and the name is NUL-terminated.
            unsafe { libc::dlsym(self.0, name.as_ptr()) }
        }
    }

    #[cfg(target_os = "linux")]
    impl Drop for Dl {
        fn drop(&mut self) {
            // SAFETY: The handle came from dlopen and is never used again.
            unsafe { libc::dlclose(self.0) };
        }
    }

    /// Resolves a function symbol.
    ///
    /// SAFETY: `T` must match the symbol's signature in `nvml.h`.
    unsafe fn function<L: Library, T: Copy>(library: &L, name: &CStr) -> Option<T> {
        let pointer = library.symbol(name);
        (!pointer.is_null()).then(|| unsafe { std::mem::transmute_copy(&pointer) })
    }

    type Shutdown = unsafe extern "C" fn() -> c_int;

    /// An initialized NVML session. Fields drop after `drop` runs, so `nvmlShutdown` runs before
    /// the library releases its handle.
    struct Session<L: Library> {
        library: L,
        shutdown: Shutdown,
    }

    impl<L: Library> Drop for Session<L> {
        fn drop(&mut self) {
            // SAFETY: This call balances a successful initialization.
            unsafe { (self.shutdown)() };
        }
    }

    struct Functions {
        name: unsafe extern "C" fn(Device, *mut c_char, c_uint) -> c_int,
        utilization: unsafe extern "C" fn(Device, *mut Utilization) -> c_int,
        memory: unsafe extern "C" fn(Device, *mut Memory) -> c_int,
        temperature: unsafe extern "C" fn(Device, c_int, *mut c_uint) -> c_int,
        power: unsafe extern "C" fn(Device, *mut c_uint) -> c_int,
        fan: unsafe extern "C" fn(Device, *mut c_uint) -> c_int,
    }

    pub struct Nvml<L: Library> {
        functions: Functions,
        device: Device,
        session: Session<L>,
    }

    // SAFETY: NVML documents thread safety. This value exclusively owns the library and device.
    unsafe impl<L: Library + Send> Send for Nvml<L> {}

    impl<L: Library> Nvml<L> {
        /// Initializes NVML and opens the first card. On subsequent failure, the session shuts
        /// down NVML before unloading the library.
        pub fn open(library: L) -> Option<Self> {
            // SAFETY: Signatures match nvml.h.
            unsafe {
                let init: unsafe extern "C" fn() -> c_int = function(&library, c"nvmlInit_v2")?;
                let shutdown: Shutdown = function(&library, c"nvmlShutdown")?;
                if init() != SUCCESS {
                    return None;
                }
                let session = Session { library, shutdown };
                let library = &session.library;
                let count: unsafe extern "C" fn(*mut c_uint) -> c_int =
                    function(library, c"nvmlDeviceGetCount_v2")?;
                let handle: unsafe extern "C" fn(c_uint, *mut Device) -> c_int =
                    function(library, c"nvmlDeviceGetHandleByIndex_v2")?;
                let mut devices: c_uint = 0;
                if count(&mut devices) != SUCCESS || devices == 0 {
                    return None;
                }
                let mut device: Device = std::ptr::null_mut();
                if handle(0, &mut device) != SUCCESS {
                    return None;
                }
                let functions = Functions {
                    name: function(library, c"nvmlDeviceGetName")?,
                    utilization: function(library, c"nvmlDeviceGetUtilizationRates")?,
                    memory: function(library, c"nvmlDeviceGetMemoryInfo")?,
                    temperature: function(library, c"nvmlDeviceGetTemperature")?,
                    power: function(library, c"nvmlDeviceGetPowerUsage")?,
                    fan: function(library, c"nvmlDeviceGetFanSpeed")?,
                };
                Some(Self {
                    functions,
                    device,
                    session,
                })
            }
        }

        pub fn name(&self) -> Option<String> {
            let mut buffer = [0 as c_char; 96];
            // SAFETY: The buffer has the stated length and NVML writes a NUL-terminated string.
            let status = unsafe {
                (self.functions.name)(self.device, buffer.as_mut_ptr(), buffer.len() as c_uint)
            };
            if status != SUCCESS {
                return None;
            }
            // SAFETY: On success, the buffer contains a NUL-terminated string.
            let name = unsafe { CStr::from_ptr(buffer.as_ptr()) };
            Some(name.to_string_lossy().trim().to_string()).filter(|name| !name.is_empty())
        }

        /// Accept each reading only if the call succeeds and the value is within range for its
        /// unit.
        pub fn read(&mut self) -> GpuMetric {
            let _ = &self.session;
            let mut utilization = Utilization::default();
            let mut memory = Memory::default();
            let mut temperature: c_uint = 0;
            let mut power: c_uint = 0;
            let mut fan: c_uint = 0;
            // SAFETY: Output pointers reference valid variables of the required sizes.
            let (utilization_ok, memory_ok, temperature_ok, power_ok, fan_ok) = unsafe {
                (
                    (self.functions.utilization)(self.device, &mut utilization) == SUCCESS,
                    (self.functions.memory)(self.device, &mut memory) == SUCCESS,
                    (self.functions.temperature)(self.device, TEMPERATURE_GPU, &mut temperature)
                        == SUCCESS,
                    (self.functions.power)(self.device, &mut power) == SUCCESS,
                    (self.functions.fan)(self.device, &mut fan) == SUCCESS,
                )
            };
            let memory_ok = memory_ok && memory.total > 0 && memory.used <= memory.total;
            GpuMetric {
                utilization_percent: (utilization_ok && utilization.gpu <= 100)
                    .then_some(utilization.gpu as f32),
                temperature_c: (temperature_ok && temperature <= 150).then_some(temperature as f32),
                fan_percent: (fan_ok && fan <= 100).then_some(fan as f32),
                power_w: power_ok.then(|| power as f32 / 1000.0),
                memory_used_bytes: memory_ok.then_some(memory.used),
                memory_total_bytes: memory_ok.then_some(memory.total),
                shared_used_bytes: None,
            }
        }
    }

    #[cfg(test)]
    mod tests {
        //! The fake NVML library counts initialization and shutdown calls.
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicU32, Ordering};

        use super::*;

        static INITS: AtomicU32 = AtomicU32::new(0);
        static SHUTDOWNS: AtomicU32 = AtomicU32::new(0);
        static DEVICES: AtomicU32 = AtomicU32::new(1);
        /// All tests in this module share the counters.
        static SERIAL: Mutex<()> = Mutex::new(());

        unsafe extern "C" fn init() -> c_int {
            INITS.fetch_add(1, Ordering::SeqCst);
            SUCCESS
        }
        unsafe extern "C" fn shutdown() -> c_int {
            SHUTDOWNS.fetch_add(1, Ordering::SeqCst);
            SUCCESS
        }
        unsafe extern "C" fn count(out: *mut c_uint) -> c_int {
            unsafe { *out = DEVICES.load(Ordering::SeqCst) };
            SUCCESS
        }
        unsafe extern "C" fn handle(_: c_uint, out: *mut Device) -> c_int {
            unsafe { *out = 1 as Device };
            SUCCESS
        }
        unsafe extern "C" fn name(_: Device, out: *mut c_char, length: c_uint) -> c_int {
            let text = c"Fake GPU";
            let bytes = text.to_bytes_with_nul();
            assert!(bytes.len() <= length as usize);
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr().cast(), out, bytes.len()) };
            SUCCESS
        }
        unsafe extern "C" fn utilization(_: Device, out: *mut Utilization) -> c_int {
            unsafe { *out = Utilization { gpu: 37, memory: 5 } };
            SUCCESS
        }
        unsafe extern "C" fn memory(_: Device, out: *mut Memory) -> c_int {
            unsafe {
                *out = Memory {
                    total: 100,
                    free: 70,
                    used: 30,
                }
            };
            SUCCESS
        }
        unsafe extern "C" fn temperature(_: Device, _: c_int, out: *mut c_uint) -> c_int {
            unsafe { *out = 44 };
            SUCCESS
        }
        /// Simulate a card without power monitoring.
        unsafe extern "C" fn unsupported(_: Device, _: *mut c_uint) -> c_int {
            3
        }

        /// Fake library that omits the symbol named by `missing`.
        struct Fake {
            missing: &'static CStr,
        }

        impl Library for Fake {
            fn symbol(&self, wanted: &CStr) -> *mut c_void {
                if wanted == self.missing {
                    return std::ptr::null_mut();
                }
                let pointer: *const () = match wanted.to_bytes() {
                    b"nvmlInit_v2" => init as *const (),
                    b"nvmlShutdown" => shutdown as *const (),
                    b"nvmlDeviceGetCount_v2" => count as *const (),
                    b"nvmlDeviceGetHandleByIndex_v2" => handle as *const (),
                    b"nvmlDeviceGetName" => name as *const (),
                    b"nvmlDeviceGetUtilizationRates" => utilization as *const (),
                    b"nvmlDeviceGetMemoryInfo" => memory as *const (),
                    b"nvmlDeviceGetTemperature" => temperature as *const (),
                    b"nvmlDeviceGetPowerUsage" | b"nvmlDeviceGetFanSpeed" => {
                        unsupported as *const ()
                    }
                    _ => std::ptr::null(),
                };
                pointer.cast_mut().cast()
            }
        }

        /// A missing library yields `None` without closing an invalid handle.
        #[cfg(target_os = "linux")]
        #[test]
        fn a_missing_library_is_none_and_closes_nothing() {
            assert!(Dl::open_named(c"libmon-does-not-exist.so.1").is_none());
            // An available library opens and closes successfully.
            assert!(Dl::open_named(c"libc.so.6").is_some());
        }

        fn balanced() -> bool {
            INITS.load(Ordering::SeqCst) == SHUTDOWNS.load(Ordering::SeqCst)
        }

        #[test]
        fn every_initialization_is_shut_down_also_on_failure() {
            let _serial = SERIAL.lock().unwrap();
            // No GPU present.
            DEVICES.store(0, Ordering::SeqCst);
            assert!(Nvml::open(Fake { missing: c"none" }).is_none());
            assert!(balanced(), "nach Count = 0");
            DEVICES.store(1, Ordering::SeqCst);
            // A symbol needed later is missing.
            assert!(
                Nvml::open(Fake {
                    missing: c"nvmlDeviceGetFanSpeed"
                })
                .is_none()
            );
            assert!(balanced(), "nach fehlendem Symbol");
            // Skip initialization if the shutdown symbol is missing.
            let before = INITS.load(Ordering::SeqCst);
            assert!(
                Nvml::open(Fake {
                    missing: c"nvmlShutdown"
                })
                .is_none()
            );
            assert_eq!(INITS.load(Ordering::SeqCst), before);
            // Successful sampling leaves unsupported metrics unknown and shuts down NVML on drop.
            let mut nvml = Nvml::open(Fake { missing: c"none" }).expect("geöffnet");
            assert_eq!(nvml.name().as_deref(), Some("Fake GPU"));
            let metric = nvml.read();
            assert_eq!(metric.utilization_percent, Some(37.0));
            assert_eq!(metric.temperature_c, Some(44.0));
            assert_eq!((metric.power_w, metric.fan_percent), (None, None));
            assert_eq!(metric.memory_used_bytes, Some(30));
            assert!(!balanced());
            drop(nvml);
            assert!(balanced(), "nach Drop");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn card(sys: &Path, index: usize, vendor: &str, files: &[(&str, &str)]) -> PathBuf {
        let device = sys.join(format!("class/drm/card{index}/device"));
        fs::create_dir_all(device.join("hwmon/hwmon3")).unwrap();
        fs::write(device.join("vendor"), format!("{vendor}\n")).unwrap();
        for (file, value) in files {
            fs::write(device.join(file), format!("{value}\n")).unwrap();
        }
        device
    }

    fn temp(tag: &str) -> PathBuf {
        let sys = std::env::temp_dir().join(format!("mon-gpu-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&sys);
        sys
    }

    #[test]
    fn an_amd_card_reports_load_memory_temperature_power_and_fan() {
        let sys = temp("amd");
        // Skip the Intel card with no sensor readings or idle time counter.
        card(&sys, 0, INTEL, &[]);
        let device = card(
            &sys,
            1,
            AMD,
            &[
                ("gpu_busy_percent", "37"),
                ("mem_info_vram_used", "2147483648"),
                ("mem_info_vram_total", "17163091968"),
                ("product_name", "AMD Radeon RX 7800 XT"),
                ("hwmon/hwmon3/temp1_input", "51000"),
                ("hwmon/hwmon3/power1_average", "64000000"),
                ("hwmon/hwmon3/pwm1", "102"),
            ],
        );
        fs::create_dir_all(sys.join("class/drm/card1-DP-1")).unwrap();
        let mut gpu = Gpu::sysfs(&sys).expect("AMD-Karte");
        assert_eq!(gpu.name(), Some("AMD Radeon RX 7800 XT"));
        let metric = gpu.read().unwrap();
        assert_eq!(metric.utilization_percent, Some(37.0));
        assert_eq!(metric.memory_used_bytes, Some(2 << 30));
        assert_eq!(metric.temperature_c, Some(51.0));
        assert_eq!(metric.power_w, Some(64.0));
        assert_eq!(metric.fan_percent, Some(40.0));
        // Missing or invalid values stay unknown, distinct from zero.
        fs::remove_file(device.join("hwmon/hwmon3/pwm1")).unwrap();
        fs::write(device.join("hwmon/hwmon3/power1_average"), "-5\n").unwrap();
        fs::write(device.join("gpu_busy_percent"), "NaN\n").unwrap();
        fs::write(device.join("hwmon/hwmon3/temp1_input"), "inf\n").unwrap();
        let metric = gpu.read().unwrap();
        assert_eq!(metric.utilization_percent, None);
        assert_eq!(metric.temperature_c, None);
        assert_eq!((metric.fan_percent, metric.power_w), (None, None));
        assert_eq!(metric.memory_used_bytes, Some(2 << 30), "der Rest bleibt");
        // Used memory cannot exceed total memory. Without any valid reading, there is no sample.
        fs::write(device.join("mem_info_vram_used"), "99999999999999\n").unwrap();
        assert_eq!(gpu.read(), None);
        fs::write(device.join("gpu_busy_percent"), "250\n").unwrap();
        fs::remove_file(device.join("mem_info_vram_total")).unwrap();
        fs::remove_file(device.join("hwmon/hwmon3/power1_average")).unwrap();
        fs::remove_file(device.join("hwmon/hwmon3/temp1_input")).unwrap();
        assert_eq!(gpu.read(), None, "kein gültiger Wert, keine Messung");
        fs::remove_dir_all(&sys).unwrap();
        assert!(Gpu::sysfs(&sys).is_none());
    }

    #[test]
    fn an_intel_gpu_reports_temperature_and_power_but_no_made_up_load() {
        let sys = temp("intel");
        let device = card(
            &sys,
            0,
            INTEL,
            &[
                ("device", "0x46a6"),
                ("hwmon/hwmon3/temp1_input", "42000"),
                ("hwmon/hwmon3/power1_input", "5000000"),
            ],
        );
        // An RC6 counter alone cannot provide utilization.
        let rc6 = sys.join("class/drm/card0/gt/gt0");
        fs::create_dir_all(&rc6).unwrap();
        fs::write(rc6.join("rc6_residency_ms"), "5000\n").unwrap();
        let mut gpu = Gpu::sysfs(&sys).expect("Intel-Karte");
        assert_eq!(gpu.name(), Some("Intel graphics (0x46a6)"));
        let metric = gpu.read().unwrap();
        assert_eq!(metric.utilization_percent, None, "keine erfundene Last");
        assert_eq!(metric.temperature_c, Some(42.0));
        assert_eq!(metric.power_w, Some(5.0));
        assert_eq!(
            metric.memory_total_bytes, None,
            "eigener Speicher unbekannt"
        );
        fs::remove_dir_all(&sys).unwrap();

        // An energy delta of 4 J over 1 s gives 4 W.
        let sys = temp("intel-energy");
        let device_energy = card(&sys, 0, INTEL, &[("hwmon/hwmon3/energy1_input", "1000000")]);
        let Some(Gpu {
            source: Source::Intel(mut intel),
            ..
        }) = Gpu::sysfs(&sys)
        else {
            panic!("Intel-Karte mit Energiezähler");
        };
        let start = Instant::now();
        assert_eq!(
            intel.read_at(start).power_w,
            None,
            "erstes Lesen ohne Vergleich"
        );
        fs::write(
            device_energy.join("hwmon/hwmon3/energy1_input"),
            "5000000\n",
        )
        .unwrap();
        let second = intel.read_at(start + Duration::from_millis(1000));
        assert!((second.power_w.unwrap() - 4.0).abs() < 0.01);
        fs::remove_dir_all(&sys).unwrap();

        // Skip cards with no readable metrics.
        let sys = temp("intel-empty");
        card(&sys, 0, INTEL, &[]);
        assert!(Gpu::sysfs(&sys).is_none());
        fs::remove_dir_all(&sys).unwrap();
        let _ = device;
    }

    /// On a host with a GPU, run `cargo test -p mon-platform-linux live_gpu -- --ignored`.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore]
    fn live_gpu() {
        let mut gpu = Gpu::detect(Path::new("/sys")).expect("messbare Grafikkarte");
        let metric = gpu.read().expect("Werte");
        println!("{:?}: {metric:?}", gpu.name());
        assert!(metric.memory_total_bytes.is_some());
    }
}
