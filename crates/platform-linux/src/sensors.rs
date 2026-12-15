//! Sensors readable through `hwmon` (`/sys/class/hwmon`) without root privileges.
//!
//! Only driver names and labels identify what each file measures. Map the files at startup and
//! every ten minutes, then read only the mapped files on each tick. Ignore implausible readings
//! such as −40 °C from a disconnected probe. Missing values stay unknown.

use std::fs;
use std::path::{Path, PathBuf};

use mon_model::{FanMetric, SensorMetric};

/// Ticks between scans to pick up drivers loaded later.
const REDISCOVER_TICKS: u64 = 600;
/// CPU temperature drivers for AMD (k10temp, zenpower) and Intel (coretemp).
const CPU_CHIPS: &[&str] = &["k10temp", "zenpower", "coretemp"];
/// Motherboard controller drivers.
const BOARD_CHIPS: &[&str] = &[
    "asusec",
    "asus_wmi_sensors",
    "nct6775",
    "nct6683",
    "nct6687",
    "it87",
    "it8686",
    "it8688",
    "f71882fg",
    "w83627ehf",
    "dell_smm",
    "thinkpad",
];

#[derive(Clone, Debug, PartialEq)]
enum Role {
    Cpu,
    Ccd,
    Board,
    Fan(String),
}

/// Detected sensors and their files.
#[derive(Default)]
pub struct Sensors {
    root: PathBuf,
    found: Vec<(Role, PathBuf)>,
    tick: u64,
    /// Whether the initial probe returned at least one valid reading.
    measured: bool,
}

fn read_text(path: &Path) -> Option<String> {
    Some(fs::read_to_string(path).ok()?.trim().to_string())
}

/// Converts millidegrees Celsius to °C and rejects implausible temperatures.
fn celsius(raw: &str) -> Option<f32> {
    let value = raw.parse::<f32>().ok()? / 1000.0;
    (-20.0..=150.0).contains(&value).then_some(value)
}

/// Finds sensors in a `hwmon` directory.
fn discover(root: &Path) -> Vec<(Role, PathBuf)> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut chips: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    chips.sort();
    let mut cpu: Option<(u8, PathBuf)> = None;
    let mut ccds = Vec::new();
    let mut board: Option<(u8, PathBuf)> = None;
    let mut fans = Vec::new();
    for chip in chips {
        let Some(name) = read_text(&chip.join("name")) else {
            continue;
        };
        let Ok(files) = fs::read_dir(&chip) else {
            continue;
        };
        let mut inputs: Vec<String> = files
            .flatten()
            .filter_map(|file| file.file_name().into_string().ok())
            .filter(|file| file.ends_with("_input"))
            .collect();
        inputs.sort();
        for input in inputs {
            let path = chip.join(&input);
            let base = input.trim_end_matches("_input");
            let label = read_text(&chip.join(format!("{base}_label"))).unwrap_or_default();
            let lower = label.to_ascii_lowercase();
            if base.starts_with("temp") {
                if CPU_CHIPS.contains(&name.as_str()) {
                    // Prefer Tdie over Tctl and package temperature over individual cores.
                    let rank = match lower.as_str() {
                        "tdie" => 3,
                        "tctl" => 2,
                        _ if lower.starts_with("package") => 3,
                        _ if lower.starts_with("tccd") => {
                            ccds.push(path);
                            continue;
                        }
                        _ => 0,
                    };
                    if rank > 0 && cpu.as_ref().is_none_or(|(best, _)| rank > *best) {
                        cpu = Some((rank, path));
                    }
                } else if BOARD_CHIPS.contains(&name.as_str()) {
                    // Require a reliable label for motherboard sensors. The hwmon interface
                    // leaves the source of an unlabeled input unspecified.
                    let rank = match lower.as_str() {
                        "motherboard" | "mainboard" | "systin" | "system" => 2,
                        _ => 0,
                    };
                    if rank > 0 && board.as_ref().is_none_or(|(best, _)| rank > *best) {
                        board = Some((rank, path));
                    }
                }
            } else if base.starts_with("fan") {
                let name = if label.is_empty() {
                    format!("{name} {base}")
                } else {
                    label
                };
                fans.push((Role::Fan(name), path));
            }
        }
    }
    let mut found = Vec::new();
    found.extend(cpu.map(|(_, path)| (Role::Cpu, path)));
    found.extend(ccds.into_iter().map(|path| (Role::Ccd, path)));
    found.extend(board.map(|(_, path)| (Role::Board, path)));
    found.extend(fans);
    found
}

impl Sensors {
    /// Sensors under `root`, normally `/sys/class/hwmon`.
    pub fn at(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        let found = discover(&root);
        let measured = measure(&found).is_some();
        Self {
            found,
            root,
            tick: 0,
            measured,
        }
    }

    /// Whether the detected sensors return valid readings. Files alone are insufficient.
    pub fn any(&self) -> bool {
        self.measured
    }

    /// Readings for this tick, or `None` if no value is valid.
    pub fn read(&mut self) -> Option<SensorMetric> {
        self.tick += 1;
        if self.tick.is_multiple_of(REDISCOVER_TICKS) {
            self.found = discover(&self.root);
        }
        measure(&self.found)
    }
}

/// Reads the mapped files. Accept only plausible temperatures and finite, nonnegative fan speeds.
/// A stopped fan reads 0 rpm.
fn measure(found: &[(Role, PathBuf)]) -> Option<SensorMetric> {
    let mut metric = SensorMetric::default();
    for (role, path) in found {
        let Some(raw) = read_text(path) else {
            continue;
        };
        match role {
            Role::Cpu => metric.cpu_c = celsius(&raw),
            Role::Ccd => metric.ccd_c.extend(celsius(&raw)),
            Role::Board => metric.board_c = celsius(&raw),
            Role::Fan(name) => {
                if let Some(rpm) = raw
                    .parse::<f32>()
                    .ok()
                    .filter(|rpm| rpm.is_finite() && *rpm >= 0.0)
                {
                    metric.fans.push(FanMetric {
                        name: name.clone(),
                        rpm,
                        percent: None,
                    });
                }
            }
        }
    }
    let any = metric.cpu_c.is_some()
        || !metric.ccd_c.is_empty()
        || metric.board_c.is_some()
        || !metric.fans.is_empty();
    any.then_some(metric)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chip(root: &Path, index: usize, name: &str, files: &[(&str, &str)]) {
        let dir = root.join(format!("hwmon{index}"));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("name"), format!("{name}\n")).unwrap();
        for (file, value) in files {
            fs::write(dir.join(file), format!("{value}\n")).unwrap();
        }
    }

    fn temp(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("mon-hwmon-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn an_amd_desktop_maps_cpu_ccds_board_and_fans() {
        let root = temp("amd");
        chip(
            &root,
            0,
            "nvme",
            &[("temp1_input", "50850"), ("temp1_label", "Composite")],
        );
        chip(
            &root,
            1,
            "k10temp",
            &[
                ("temp1_input", "42875"),
                ("temp1_label", "Tctl"),
                ("temp3_input", "34250"),
                ("temp3_label", "Tccd1"),
                ("temp4_input", "35500"),
                ("temp4_label", "Tccd2"),
            ],
        );
        chip(
            &root,
            2,
            "asusec",
            &[
                ("temp1_input", "70000"),
                ("temp1_label", "Chipset"),
                ("temp3_input", "41000"),
                ("temp3_label", "Motherboard"),
                ("temp4_input", "-40000"),
                ("temp4_label", "T_Sensor"),
                ("fan1_input", "3276"),
                ("fan1_label", "Chipset"),
            ],
        );
        let mut sensors = Sensors::at(&root);
        assert!(sensors.any());
        let metric = sensors.read().unwrap();
        assert_eq!(metric.cpu_c, Some(42.875));
        assert_eq!(metric.ccd_c, vec![34.25, 35.5]);
        assert_eq!(metric.board_c, Some(41.0), "Mainboard, nicht Chipsatz");
        assert_eq!(metric.cpu_power_w, None);
        assert_eq!(metric.fans.len(), 1);
        assert_eq!(metric.fans[0].name, "Chipset");
        assert_eq!(metric.fans[0].rpm, 3276.0);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn intel_package_wins_and_a_missing_or_broken_sensor_stays_unknown() {
        let root = temp("intel");
        chip(
            &root,
            0,
            "coretemp",
            &[
                ("temp2_input", "51000"),
                ("temp2_label", "Core 0"),
                ("temp1_input", "55000"),
                ("temp1_label", "Package id 0"),
            ],
        );
        chip(
            &root,
            1,
            "nct6775",
            &[
                ("temp1_input", "55000"),
                ("temp2_input", "-40000"),
                ("temp2_label", "SYSTIN"),
                ("fan2_input", "0"),
                ("fan3_input", "-1"),
                ("fan4_input", "NaN"),
            ],
        );
        let mut sensors = Sensors::at(&root);
        let metric = sensors.read().unwrap();
        assert_eq!(metric.cpu_c, Some(55.0));
        assert_eq!(
            metric.board_c, None,
            "-40 °C ist kein Messwert, unbeschriftet keine Rolle"
        );
        assert_eq!(
            metric.fans.len(),
            1,
            "nur der stehende Lüfter, nicht -1 oder NaN"
        );
        assert_eq!(metric.fans[0].name, "nct6775 fan2");
        assert_eq!(metric.fans[0].rpm, 0.0);
        fs::remove_dir_all(root).unwrap();

        // Without a valid reading, report neither a measurement nor sensor support.
        let broken = temp("broken");
        chip(
            &broken,
            0,
            "k10temp",
            &[("temp1_input", "-40000"), ("temp1_label", "Tctl")],
        );
        let mut sensors = Sensors::at(&broken);
        assert!(!sensors.any());
        assert_eq!(sensors.read(), None);
        fs::remove_dir_all(broken).unwrap();

        let empty = temp("none");
        let mut sensors = Sensors::at(&empty);
        assert!(!sensors.any());
        assert_eq!(sensors.read(), None);
        assert_eq!(Sensors::at(empty.join("missing")).read(), None);
        fs::remove_dir_all(empty).unwrap();
    }
}
