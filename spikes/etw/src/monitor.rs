//! Use PDH system counters to verify load independently.

use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use windows_sys::Win32::System::Performance::{
    PDH_FMT_COUNTERVALUE, PDH_FMT_DOUBLE, PdhAddEnglishCounterW, PdhCloseQuery,
    PdhCollectQueryData, PdhGetFormattedCounterValue, PdhOpenQueryW,
};

const INTERVAL: Duration = Duration::from_millis(500);

const COUNTERS: &[(&str, &str)] = &[
    ("avail_mb", r"\Memory\Available MBytes"),
    ("pages_in", r"\Memory\Pages Input/sec"),
    ("pages_out", r"\Memory\Pages Output/sec"),
    ("lat_c_ms", r"\LogicalDisk(C:)\Avg. Disk sec/Transfer"),
    ("queue_c", r"\LogicalDisk(C:)\Current Disk Queue Length"),
    ("lat_d_ms", r"\LogicalDisk(D:)\Avg. Disk sec/Transfer"),
    ("queue_d", r"\LogicalDisk(D:)\Current Disk Queue Length"),
    ("cpu", r"\Processor(_Total)\% Processor Time"),
];

#[derive(Clone, Copy)]
struct Series {
    sum: f64,
    count: u32,
    min: f64,
    max: f64,
}

pub struct Monitor {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<Vec<Series>>,
}

impl Monitor {
    pub fn start() -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let thread = std::thread::spawn(move || sample(&flag));
        Self { stop, thread }
    }

    /// Column values in the order defined by [`header`].
    pub fn finish(self) -> String {
        self.stop.store(true, Ordering::Relaxed);
        let series = self.thread.join().unwrap_or_default();
        let mut text = String::new();
        for (index, (name, _)) in COUNTERS.iter().enumerate() {
            let Some(values) = series.get(index) else {
                text.push_str("\tNaN\tNaN\tNaN");
                continue;
            };
            let scale = if name.starts_with("lat_") {
                1000.0
            } else {
                1.0
            };
            let average = values.sum / f64::from(values.count.max(1)) * scale;
            let _ = write!(
                text,
                "\t{:.1}\t{:.1}\t{:.1}",
                values.min * scale,
                average,
                values.max * scale
            );
        }
        text
    }
}

pub fn header() -> String {
    let mut text = String::new();
    for (name, _) in COUNTERS {
        let _ = write!(text, "\t{name}_min\t{name}_avg\t{name}_max");
    }
    text
}

pub fn empty_columns() -> String {
    "\tNaN\tNaN\tNaN".repeat(COUNTERS.len())
}

fn sample(stop: &AtomicBool) -> Vec<Series> {
    let mut query = std::ptr::null_mut();
    if unsafe { PdhOpenQueryW(std::ptr::null(), 0, &mut query) } != 0 {
        return Vec::new();
    }
    let mut handles = Vec::new();
    for (_, path) in COUNTERS {
        let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
        let mut counter = std::ptr::null_mut();
        let status = unsafe { PdhAddEnglishCounterW(query, wide.as_ptr(), 0, &mut counter) };
        handles.push((status == 0).then_some(counter));
    }

    let mut series = vec![
        Series {
            sum: 0.0,
            count: 0,
            min: f64::INFINITY,
            max: f64::NEG_INFINITY,
        };
        COUNTERS.len()
    ];
    // Rate counters need two samples.
    unsafe { PdhCollectQueryData(query) };
    while !stop.load(Ordering::Relaxed) {
        std::thread::sleep(INTERVAL);
        if unsafe { PdhCollectQueryData(query) } != 0 {
            continue;
        }
        for (index, handle) in handles.iter().enumerate() {
            let Some(handle) = handle else { continue };
            let mut value: PDH_FMT_COUNTERVALUE = unsafe { std::mem::zeroed() };
            let status = unsafe {
                PdhGetFormattedCounterValue(
                    *handle,
                    PDH_FMT_DOUBLE,
                    std::ptr::null_mut(),
                    &mut value,
                )
            };
            if status == 0 {
                let number = unsafe { value.Anonymous.doubleValue };
                let entry = &mut series[index];
                entry.sum += number;
                entry.count += 1;
                entry.min = entry.min.min(number);
                entry.max = entry.max.max(number);
            }
        }
    }
    unsafe { PdhCloseQuery(query) };
    series
}
