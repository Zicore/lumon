//! CPU and motherboard readings from the sensor sidecar (`sidecars/sensors`).
//!
//! The sidecar runs with administrator privileges because PawnIO requires them (ADR 0003). It
//! writes one line per second to a named pipe. This process only reads from the pipe.

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use mon_model::{FanMetric, SensorMetric};

pub const PIPE_NAME: &str = r"\\.\pipe\monitor-app-sensors";
/// Identifier and version at the start of each line.
const HEADER: &str = "mon-sensors 1";
/// Treat older readings as unavailable.
const STALE_AFTER: Duration = Duration::from_secs(5);
const RETRY_EVERY: Duration = Duration::from_secs(5);

/// Parses one sidecar line. Skip unknown fields so newer sidecars work with older apps.
pub fn parse_line(line: &str) -> Option<SensorMetric> {
    let mut fields = line.trim_end().split('\t');
    if fields.next()? != HEADER {
        return None;
    }
    let number = |text: &str| text.parse::<f32>().ok().filter(|value| value.is_finite());
    let mut sensors = SensorMetric::default();
    for field in fields {
        let Some((name, value)) = field.split_once('=') else {
            continue;
        };
        match name {
            "cpu" => sensors.cpu_c = number(value),
            "ccd" => sensors.ccd_c = value.split(',').filter_map(number).collect(),
            "power" => sensors.cpu_power_w = number(value),
            "board" => sensors.board_c = number(value),
            "fan" => {
                let mut parts = value.split('|');
                let (Some(label), Some(rpm)) = (parts.next(), parts.next().and_then(number)) else {
                    continue;
                };
                sensors.fans.push(FanMetric {
                    name: label.to_string(),
                    rpm,
                    percent: parts.next().and_then(number),
                });
            }
            _ => {}
        }
    }
    Some(sensors)
}

type Latest = Mutex<Option<(Instant, SensorMetric)>>;

/// Keeps the latest sidecar readings. If the sidecar is unavailable, leave the readings empty and
/// retry every few seconds.
pub struct SensorFeed {
    latest: Arc<Latest>,
}

impl SensorFeed {
    pub fn start() -> Self {
        let latest = Arc::new(Mutex::new(None));
        let weak = Arc::downgrade(&latest);
        // Avoid joining the thread so a stalled sidecar cannot delay shutdown. The thread exits
        // when the last reader drops.
        let _ = std::thread::Builder::new()
            .name("sensors".to_string())
            .spawn(move || follow(&weak));
        Self { latest }
    }

    /// Latest readings, if still fresh.
    pub fn read(&self) -> Option<SensorMetric> {
        let latest = self.latest.lock().ok()?;
        let (when, sensors) = latest.as_ref()?;
        (when.elapsed() < STALE_AFTER).then(|| sensors.clone())
    }
}

fn follow(latest: &Weak<Latest>) {
    loop {
        if latest.strong_count() == 0 {
            return;
        }
        if let Ok(pipe) = std::fs::File::open(PIPE_NAME) {
            for line in BufReader::new(pipe).lines() {
                let Ok(line) = line else {
                    break;
                };
                let Some(target) = latest.upgrade() else {
                    return;
                };
                if let Some(sensors) = parse_line(&line)
                    && let Ok(mut shared) = target.lock()
                {
                    *shared = Some((Instant::now(), sensors));
                }
            }
        }
        std::thread::sleep(RETRY_EVERY);
    }
}

/// Reads one line within `timeout`, for example for `mon doctor`.
pub fn read_once(timeout: Duration) -> Result<SensorMetric, String> {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let result = std::fs::File::open(PIPE_NAME)
            .map_err(|_| "sensor component not running".to_string())
            .and_then(|pipe| {
                let mut line = String::new();
                BufReader::new(pipe)
                    .read_line(&mut line)
                    .map_err(|error| error.to_string())?;
                parse_line(&line).ok_or_else(|| "unreadable sensor line".to_string())
            });
        let _ = sender.send(result);
    });
    receiver
        .recv_timeout(timeout)
        .unwrap_or_else(|_| Err("sensor component does not answer".to_string()))
}

/// Installation directory under `Program Files`. Only administrators may change the sidecar
/// because its scheduled task runs with the highest privileges.
pub fn installed_dir() -> PathBuf {
    std::env::var_os("ProgramFiles")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"))
        .join("monitor-app")
        .join("sensors")
}

pub const SIDECAR_EXE: &str = "MonSensors.exe";

/// Whether the sidecar is installed.
pub fn is_installed() -> bool {
    installed_dir().join(SIDECAR_EXE).is_file()
}

/// Requested setup action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Setup {
    Install,
    Remove,
}

/// Sidecar bundled alongside the executables by `cargo xtask build`.
fn bundled_exe() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let bundled = exe.parent()?.join("sensors").join(SIDECAR_EXE);
    bundled.is_file().then_some(bundled)
}

/// Program files used to detect a new sidecar version.
const SIDECAR_FILES: [&str; 2] = [SIDECAR_EXE, "MonSensors.dll"];

/// Whether the installed copy differs from the bundled sidecar. Rerunning setup updates the copy
/// under `Program Files`. Returns false if no sidecar is bundled.
pub fn is_outdated() -> bool {
    let Some(bundled) = bundled_exe().and_then(|exe| exe.parent().map(PathBuf::from)) else {
        return false;
    };
    let installed = installed_dir();
    is_installed()
        && SIDECAR_FILES.iter().any(|name| {
            std::fs::read(bundled.join(name)).ok() != std::fs::read(installed.join(name)).ok()
        })
}

/// Installs or removes sensor access. The user confirms the UAC prompt. Run on a separate thread
/// because this blocks until the sidecar exits.
pub fn run_setup(setup: Setup) -> Result<(), String> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, INFINITE, WaitForSingleObject,
    };
    use windows_sys::Win32::UI::Shell::{
        SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

    let exe = match setup {
        Setup::Install => bundled_exe(),
        // Prefer the bundled copy for removal. The installed copy cannot delete its own directory
        // while running there.
        Setup::Remove => bundled_exe().or_else(|| {
            let installed = installed_dir().join(SIDECAR_EXE);
            installed.is_file().then_some(installed)
        }),
    }
    .ok_or_else(|| "Sensor component not found next to the app".to_string())?;
    let parameters = match setup {
        Setup::Install => {
            let user = std::env::var("USERNAME").map_err(|_| "Unknown user".to_string())?;
            let user = match std::env::var("USERDOMAIN") {
                Ok(domain) if !domain.is_empty() => format!("{domain}\\{user}"),
                _ => user,
            };
            format!("--install --user \"{user}\"")
        }
        Setup::Remove => "--uninstall".to_string(),
    };
    let wide = |text: &str| -> Vec<u16> { text.encode_utf16().chain(Some(0)).collect() };
    let file = wide(&exe.to_string_lossy());
    let verb = wide("runas");
    let parameters = wide(&parameters);
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC;
    info.lpVerb = verb.as_ptr();
    info.lpFile = file.as_ptr();
    info.lpParameters = parameters.as_ptr();
    info.nShow = SW_HIDE;
    if unsafe { ShellExecuteExW(&mut info) } == 0 || info.hProcess.is_null() {
        return Err("Administrator confirmation was cancelled".to_string());
    }
    let mut code = 1u32;
    unsafe {
        WaitForSingleObject(info.hProcess, INFINITE);
        GetExitCodeProcess(info.hProcess, &mut code);
        CloseHandle(info.hProcess);
    }
    if code == 0 {
        Ok(())
    } else {
        Err(format!("Sensor setup failed (exit code {code})"))
    }
}

#[cfg(test)]
mod tests {
    use super::parse_line;

    #[test]
    fn parses_a_full_line() {
        let line = "mon-sensors 1\tcpu=54.9\tccd=41.9,57.1\tpower=87\tboard=28\t\
                    fan=CPU Fan|1453.2|38\tfan=AIO Pump|2789.3|100\tfan=Chassis Fan #1|775\n";
        let sensors = parse_line(line).expect("Zeile");
        assert_eq!(sensors.cpu_c, Some(54.9));
        assert_eq!(sensors.ccd_c, [41.9, 57.1]);
        assert_eq!(sensors.cpu_power_w, Some(87.0));
        assert_eq!(sensors.board_c, Some(28.0));
        assert_eq!(sensors.fans.len(), 3);
        assert_eq!(sensors.fans[0].name, "CPU Fan");
        assert_eq!(sensors.fans[1].percent, Some(100.0));
        assert_eq!(sensors.fans[2].percent, None);
    }

    #[test]
    fn rejects_foreign_lines_and_skips_unknown_or_broken_fields() {
        assert!(parse_line("mon-sensors 2\tcpu=50").is_none());
        assert!(parse_line("hello").is_none());
        let sensors = parse_line("mon-sensors 1\tcpu=NaN\tnew=1\tfan=broken\tboard=x").unwrap();
        assert_eq!(sensors.cpu_c, None);
        assert_eq!(sensors.board_c, None);
        assert!(sensors.fans.is_empty());
    }
}
