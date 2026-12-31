//! Pure, deterministic diagnostic rules over recorded frames.
//!
//! Each rule reports what the data shows. Measurements identify the largest resource consumer. A
//! possible link to a hang is labeled as a correlation.

use std::collections::HashMap;

use mon_collect::catalog::{Catalog, display_name};
use mon_collect::tree::{NodeKind, Owner, agent_project, owner_of, session_label};
use mon_model::{Frame, GpuMetric, ProcKey, SystemMetric};

/// Use the last few seconds to assess current conditions.
const RECENT_SECONDS: usize = 5;
/// Fans respond to load over the past few minutes.
const HEAT_SECONDS: usize = 120;

const SCHED_LATE_MS: f32 = 25.0;
const SCHED_KERNEL_MS: f32 = 25.0;
const UI_SLOW_MS: f32 = 300.0;
const IO_SLOW_MS: f32 = 100.0;
const CPU_SATURATED_PERCENT: f32 = 85.0;
const MEMORY_LOW_PERCENT: f32 = 5.0;
const MEMORY_TIGHT_PERCENT: f32 = 15.0;
const PAGING_HEAVY_PER_S: f32 = 2000.0;
const COMMIT_HIGH_PERCENT: f32 = 90.0;
const DISK_LATENCY_MS: f32 = 30.0;
const KERNEL_LOAD_PERCENT: f32 = 15.0;
const STORM_STARTS_PER_S: f32 = 20.0;
/// Report unattributed CPU usage separately once it reaches this many percentage points.
const UNATTRIBUTED_PERCENT: f32 = 10.0;
const GPU_FULL_PERCENT: f32 = 95.0;
const HEAT_CPU_PERCENT: f32 = 40.0;
const HEAT_GPU_TEMP_C: f32 = 80.0;
/// From the sensor sidecar. Ryzen and Core CPUs typically throttle between 95 and 100 °C.
const HEAT_CPU_TEMP_C: f32 = 85.0;
const HEAT_GPU_FAN_PERCENT: f32 = 60.0;
const CPU_THROTTLED_PERCENT: f32 = 95.0;
const TOP_CONSUMERS: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Symptom {
    /// Poor system responsiveness.
    Hang,
    /// Thermal load that can make fans run loudly.
    Heat,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    CpuSaturated,
    MemoryLow,
    CommitHigh,
    DiskBusy,
    KernelLoad,
    ProcessStorm,
    WindowHung,
    GpuFull,
    HeatCpu,
    HeatGpu,
    Throttled,
    EventsLost,
    Unknown,
}

/// How strong is the evidence linking a contributor to the symptom?
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Certainty {
    Measured,
    Correlated,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub role: &'static str,
    pub value: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Consumer {
    pub owner: Owner,
    /// Percentage of total capacity, bytes per second or bytes, depending on the rule.
    pub value: f32,
    pub value_text: String,
    /// Individual values for agent sessions grouped by project, largest first. Empty for other
    /// consumers.
    pub parts: Vec<Consumer>,
}

impl Consumer {
    /// Name with the number of grouped sessions, e.g. `claude · api-service ×3`.
    pub fn label(&self) -> String {
        if self.parts.len() > 1 {
            format!("{} ×{}", self.owner.label, self.parts.len())
        } else {
            self.owner.label.clone()
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Finding {
    pub symptom: Symptom,
    pub kind: Kind,
    pub title: String,
    pub certainty: Certainty,
    pub chain: Vec<Step>,
    pub consumers: Vec<Consumer>,
    /// Number of consecutive seconds the condition has held.
    pub since_seconds: u32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Report {
    pub findings: Vec<Finding>,
    /// Do current measurements indicate poor responsiveness?
    pub hang_active: bool,
    pub heat_active: bool,
}

impl Report {
    pub fn of(&self, symptom: Symptom) -> impl Iterator<Item = &Finding> {
        self.findings
            .iter()
            .filter(move |finding| finding.symptom == symptom)
    }

    pub fn headline(&self) -> String {
        match (self.hang_active, self.heat_active) {
            (true, true) => "Hang and heat load".to_string(),
            (true, false) => "Hang".to_string(),
            (false, true) => "Heat load".to_string(),
            (false, false) => "All clear".to_string(),
        }
    }

    /// Plain-text report shared by `mon why` and “Copy report”.
    pub fn to_text(&self) -> String {
        let mut text = self.headline();
        text.push('\n');
        for (symptom, name) in [(Symptom::Hang, "Hang"), (Symptom::Heat, "Heat")] {
            for finding in self.of(symptom) {
                let certainty = match finding.certainty {
                    Certainty::Measured => "measured",
                    Certainty::Correlated => "correlated",
                };
                let duration = if finding.since_seconds > 0 {
                    format!(", for {}", seconds_text(finding.since_seconds))
                } else {
                    String::new()
                };
                text.push_str(&format!(
                    "\n{name}: {} ({certainty}{duration})\n",
                    finding.title
                ));
                for step in &finding.chain {
                    text.push_str(&format!("  {:<26} {}\n", step.role, step.value));
                }
                // A single consumer already appears in the chain unless it groups multiple
                // sessions.
                if finding.consumers.len() > 1
                    || finding
                        .consumers
                        .iter()
                        .any(|consumer| !consumer.parts.is_empty())
                {
                    text.push_str("  Consumers:\n");
                    for consumer in &finding.consumers {
                        text.push_str(&format!(
                            "    {:<24} {}\n",
                            consumer.label(),
                            consumer.value_text
                        ));
                        for part in &consumer.parts {
                            text.push_str(&format!(
                                "      {:<22} {}\n",
                                part.owner.label, part.value_text
                            ));
                        }
                    }
                }
            }
        }
        text
    }
}

pub fn seconds_text(seconds: u32) -> String {
    if seconds >= 3600 {
        format!("{} h {} min", seconds / 3600, seconds % 3600 / 60)
    } else if seconds >= 60 {
        format!("{} min {} s", seconds / 60, seconds % 60)
    } else {
        format!("{seconds} s")
    }
}

pub fn bytes_text(bytes: f64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{value:.0} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn average(frames: &[Frame], value: impl Fn(&Frame) -> f32) -> f32 {
    if frames.is_empty() {
        return 0.0;
    }
    frames.iter().map(value).sum::<f32>() / frames.len() as f32
}

fn maximum(frames: &[Frame], value: impl Fn(&Frame) -> f32) -> f32 {
    frames.iter().map(value).fold(0.0, f32::max)
}

/// Counts consecutive seconds that meet the condition, working backward from the latest frame.
fn duration(frames: &[Frame], condition: impl Fn(&Frame) -> bool) -> u32 {
    let mut seconds = 0.0;
    for frame in frames.iter().rev() {
        if !condition(frame) {
            break;
        }
        seconds += frame.interval_s;
    }
    seconds.round() as u32
}

/// Sums a process metric by owner across frames and returns the largest contributors.
fn top_consumers(
    frames: &[Frame],
    catalog: &Catalog,
    value: impl Fn(&mon_model::ProcUsage) -> f32,
    include_churn: bool,
    format: impl Fn(f32) -> String,
) -> Vec<Consumer> {
    if frames.is_empty() {
        return Vec::new();
    }
    let mut totals: HashMap<ProcKey, (Owner, f32)> = HashMap::new();
    for frame in frames {
        for (key, usage) in &frame.usage {
            let amount = value(usage);
            if amount <= 0.0 {
                continue;
            }
            if let Some(owner) = owner_of(*key, catalog) {
                totals.entry(owner.key).or_insert((owner, 0.0)).1 += amount;
            }
        }
        if include_churn {
            for group in &frame.churn {
                let owner = group
                    .parent
                    .and_then(|parent| owner_of(parent, catalog))
                    .unwrap_or_else(|| Owner::unknown(&group.name));
                totals.entry(owner.key).or_insert((owner, 0.0)).1 += group.cpu_percent;
            }
        }
    }
    let count = frames.len() as f32;
    let consumers: Vec<Consumer> = totals
        .into_values()
        .map(|(owner, total)| {
            let mean = total / count;
            Consumer {
                owner,
                value: mean,
                value_text: format(mean),
                parts: Vec::new(),
            }
        })
        .collect();
    largest(by_project(consumers, catalog, &format))
}

fn sort_consumers(consumers: &mut [Consumer]) {
    consumers.sort_by(|left, right| {
        right
            .value
            .total_cmp(&left.value)
            .then_with(|| left.owner.label.cmp(&right.owner.label))
    });
}

fn largest(mut consumers: Vec<Consumer>) -> Vec<Consumer> {
    sort_consumers(&mut consumers);
    consumers.truncate(TOP_CONSUMERS);
    consumers
}

/// Group agent sessions by project as in the process list. Keep each session's value and use the
/// largest contributor as the representative. Only aggregate usage already attributed to a session.
fn by_project(
    consumers: Vec<Consumer>,
    catalog: &Catalog,
    format: &impl Fn(f32) -> String,
) -> Vec<Consumer> {
    let mut output = Vec::with_capacity(consumers.len());
    let mut order: Vec<String> = Vec::new();
    let mut projects: HashMap<String, (String, Vec<Consumer>)> = HashMap::new();
    for consumer in consumers {
        let project = (consumer.owner.kind == NodeKind::Agent)
            .then(|| agent_project(consumer.owner.key, catalog))
            .flatten();
        let Some((key, label)) = project else {
            output.push(consumer);
            continue;
        };
        projects
            .entry(key.clone())
            .or_insert_with(|| {
                order.push(key);
                (label, Vec::new())
            })
            .1
            .push(consumer);
    }
    for key in order {
        let Some((label, mut sessions)) = projects.remove(&key) else {
            continue;
        };
        if sessions.len() == 1 {
            let mut single = sessions.remove(0);
            single.owner.label = label;
            output.push(single);
            continue;
        }
        sort_consumers(&mut sessions);
        for session in &mut sessions {
            session.owner.label = session_label(session.owner.key, catalog);
        }
        let value = sessions.iter().map(|session| session.value).sum();
        output.push(Consumer {
            owner: Owner {
                key: sessions[0].owner.key,
                label,
                kind: NodeKind::Agent,
            },
            value,
            value_text: format(value),
            parts: sessions,
        });
    }
    output
}

/// Average unattributed CPU usage in percentage points of total capacity. Exclude DPCs and
/// interrupts from total load, then subtract CPU usage in the process rows and exit groups.
/// The remainder can include processes missed between samples, activity below the
/// recording threshold and measurement error. Their individual shares are unknown.
fn unattributed_cpu(frames: &[Frame]) -> f32 {
    average(frames, |frame| {
        let processes = frame
            .usage
            .iter()
            .map(|(_, usage)| usage.cpu_percent)
            .sum::<f32>()
            + frame
                .churn
                .iter()
                .map(|group| group.cpu_percent)
                .sum::<f32>();
        (frame.system.cpu_percent
            - frame.system.dpc_percent
            - frame.system.interrupt_percent
            - processes)
            .max(0.0)
    })
}

fn percent_text(value: f32) -> String {
    format!("{value:.0} %")
}

fn top_step(consumers: &[Consumer]) -> Option<Step> {
    let top = consumers.first()?;
    Some(Step {
        role: "Top consumer",
        value: format!("{}, {}", top.label(), top.value_text),
    })
}

fn hang_signal(recent: &[Frame]) -> bool {
    recent.iter().any(|frame| {
        let probes = &frame.system.probes;
        probes.sched_normal_ms > SCHED_LATE_MS
            || probes.ui_ms > UI_SLOW_MS
            || probes.io_ms > IO_SLOW_MS
            || probes.hung_pid.is_some()
    })
}

fn victim(recent: &[Frame], catalog: &Catalog) -> Option<Step> {
    let pid = recent.last()?.system.probes.foreground_pid?;
    let meta = catalog.iter().find(|meta| meta.key.pid == pid)?;
    Some(Step {
        role: "Foreground",
        value: display_name(&meta.name).to_string(),
    })
}

/// Analyzes `frames` in chronological order, oldest first.
pub fn analyze(frames: &[Frame], catalog: &Catalog) -> Report {
    let start = frames.len().saturating_sub(RECENT_SECONDS);
    let recent = &frames[start..];
    if recent.is_empty() {
        return Report::default();
    }
    let hang_active = hang_signal(recent);
    let mut findings = Vec::new();
    let front = |findings_chain: &mut Vec<Step>| {
        if hang_active && let Some(step) = victim(recent, catalog) {
            findings_chain.insert(0, step);
        }
    };

    // An unresponsive window is a direct observation.
    if let Some(pid) = recent
        .iter()
        .rev()
        .find_map(|frame| frame.system.probes.hung_pid)
    {
        let name = catalog.iter().find(|meta| meta.key.pid == pid).map_or_else(
            || format!("PID {pid}"),
            |meta| display_name(&meta.name).to_string(),
        );
        findings.push(Finding {
            symptom: Symptom::Hang,
            kind: Kind::WindowHung,
            title: format!("Not responding: {name}"),
            certainty: Certainty::Measured,
            chain: {
                let mut chain = vec![Step {
                    role: "Window",
                    value: name,
                }];
                // The window thread's current wait target is measured directly.
                if let Some(blocker) = recent
                    .iter()
                    .rev()
                    .find_map(|frame| frame.system.probes.blocked_by_pid)
                {
                    let blocker_name = catalog
                        .iter()
                        .find(|meta| meta.key.pid == blocker)
                        .map_or_else(
                            || format!("PID {blocker}"),
                            |meta| display_name(&meta.name).to_string(),
                        );
                    chain.push(Step {
                        role: "Waiting for",
                        value: blocker_name,
                    });
                }
                chain
            },
            consumers: catalog
                .iter()
                .find(|meta| meta.key.pid == pid)
                .and_then(|meta| owner_of(meta.key, catalog))
                .map(|owner| Consumer {
                    owner,
                    value: 0.0,
                    value_text: "Not responding".to_string(),
                    parts: Vec::new(),
                })
                .into_iter()
                .collect(),
            since_seconds: duration(frames, |frame| frame.system.probes.hung_pid == Some(pid)),
        });
    }

    let cpu = average(recent, |frame| frame.system.cpu_percent);
    if cpu >= CPU_SATURATED_PERCENT {
        let consumers = top_consumers(
            recent,
            catalog,
            |usage| usage.cpu_percent,
            true,
            percent_text,
        );
        let mut chain = vec![Step {
            role: "Resource",
            value: format!("CPU {cpu:.0} %"),
        }];
        // Show unexplained usage separately so the largest observed consumer doesn't appear solely
        // responsible. List the larger share first.
        let unattributed = unattributed_cpu(recent);
        let open = (unattributed >= UNATTRIBUTED_PERCENT).then(|| Step {
            role: "Not attributed",
            value: percent_text(unattributed),
        });
        let top_value = consumers.first().map_or(0.0, |consumer| consumer.value);
        if unattributed > top_value {
            chain.extend(open.clone());
            chain.extend(top_step(&consumers));
        } else {
            chain.extend(top_step(&consumers));
            chain.extend(open.clone());
        }
        // A concurrent burst of process starts could explain the remainder, but the timing alone
        // cannot establish cause.
        let starts = average(recent, |frame| frame.system.process_starts_per_s);
        if open.is_some() && starts >= STORM_STARTS_PER_S {
            let exact = recent.iter().all(|frame| frame.system.starts_exact);
            chain.push(Step {
                role: "Process storm",
                value: if exact {
                    format!("{starts:.0}/s")
                } else {
                    format!("at least {starts:.0}/s")
                },
            });
            // Only count observed processes with known parents. A child's name cannot identify its
            // launcher.
            let sample = seen_starts(recent, catalog);
            if let Some((starter, count)) = &sample.starter {
                chain.push(Step {
                    role: "Most seen starts from",
                    value: format!("{starter}, {count} of {}", sample.seen),
                });
            }
            if !exact {
                chain.push(Step {
                    role: "Capture",
                    value: "Basic, short-lived processes are not measured".to_string(),
                });
            }
        }
        front(&mut chain);
        findings.push(Finding {
            symptom: Symptom::Hang,
            kind: Kind::CpuSaturated,
            title: "CPU saturated".to_string(),
            certainty: Certainty::Correlated,
            chain,
            consumers,
            since_seconds: duration(frames, |frame| {
                frame.system.cpu_percent >= CPU_SATURATED_PERCENT
            }),
        });
    }

    let last = &recent[recent.len() - 1].system;
    let available_percent = 100.0 - last.memory_used_percent();
    let paging = average(recent, |frame| frame.system.pages_in_per_s);
    if available_percent <= MEMORY_LOW_PERCENT
        || (available_percent <= MEMORY_TIGHT_PERCENT && paging >= PAGING_HEAVY_PER_S)
    {
        let consumers = top_consumers(
            recent,
            catalog,
            |usage| usage.private_bytes as f32,
            false,
            |value| bytes_text(f64::from(value)),
        );
        let mut chain = vec![Step {
            role: "Resource",
            value: format!(
                "{} free, {paging:.0} pages/s in",
                bytes_text(last.memory_available_bytes as f64)
            ),
        }];
        chain.extend(top_step(&consumers));
        front(&mut chain);
        findings.push(Finding {
            symptom: Symptom::Hang,
            kind: Kind::MemoryLow,
            title: "Memory low".to_string(),
            certainty: Certainty::Correlated,
            chain,
            consumers,
            since_seconds: duration(frames, |frame| {
                100.0 - frame.system.memory_used_percent() <= MEMORY_TIGHT_PERCENT
            }),
        });
    }

    if last.commit_used_percent() >= COMMIT_HIGH_PERCENT {
        let consumers = top_consumers(
            recent,
            catalog,
            |usage| usage.private_bytes as f32,
            false,
            |value| bytes_text(f64::from(value)),
        );
        let mut chain = vec![Step {
            role: "Resource",
            value: format!(
                "Commit {} of {}",
                bytes_text(last.commit_used_bytes as f64),
                bytes_text(last.commit_limit_bytes as f64)
            ),
        }];
        chain.extend(top_step(&consumers));
        findings.push(Finding {
            symptom: Symptom::Hang,
            kind: Kind::CommitHigh,
            title: "Commit limit near".to_string(),
            certainty: Certainty::Measured,
            chain,
            consumers,
            since_seconds: duration(frames, |frame| {
                frame.system.commit_used_percent() >= COMMIT_HIGH_PERCENT
            }),
        });
    }

    if let Some(disk) = recent
        .iter()
        .flat_map(|frame| frame.system.worst_disk())
        .max_by(|left, right| left.latency_ms.total_cmp(&right.latency_ms))
    {
        let probe_io = maximum(recent, |frame| frame.system.probes.io_ms);
        let mean_latency = average(recent, |frame| {
            frame
                .system
                .worst_disk()
                .map_or(0.0, |disk| disk.latency_ms)
        });
        if mean_latency >= DISK_LATENCY_MS || probe_io >= IO_SLOW_MS {
            let consumers = top_consumers(
                recent,
                catalog,
                |usage| usage.read_bytes_per_s + usage.write_bytes_per_s,
                false,
                |value| format!("{}/s", bytes_text(f64::from(value))),
            );
            let mut chain = vec![Step {
                role: "Resource",
                value: format!(
                    "Disk {}: {:.0} ms, queue {:.0}",
                    disk.label, disk.latency_ms, disk.queue
                ),
            }];
            chain.extend(top_step(&consumers));
            front(&mut chain);
            findings.push(Finding {
                symptom: Symptom::Hang,
                kind: Kind::DiskBusy,
                title: format!("Disk {} overloaded", disk.label),
                certainty: Certainty::Correlated,
                chain,
                consumers,
                since_seconds: duration(frames, |frame| {
                    frame
                        .system
                        .worst_disk()
                        .is_some_and(|disk| disk.latency_ms >= DISK_LATENCY_MS)
                }),
            });
        }
    }

    let kernel = average(recent, |frame| {
        frame.system.dpc_percent + frame.system.interrupt_percent
    });
    let high_late = maximum(recent, |frame| frame.system.probes.sched_high_ms);
    if kernel >= KERNEL_LOAD_PERCENT
        || (high_late >= SCHED_KERNEL_MS && cpu < CPU_SATURATED_PERCENT)
    {
        findings.push(Finding {
            symptom: Symptom::Hang,
            kind: Kind::KernelLoad,
            title: "Kernel or driver load".to_string(),
            certainty: Certainty::Correlated,
            chain: vec![
                Step {
                    role: "DPC and interrupts",
                    value: percent_text(kernel),
                },
                Step {
                    role: "High priority timer",
                    value: format!("{high_late:.0} ms late"),
                },
            ],
            consumers: Vec::new(),
            since_seconds: duration(frames, |frame| {
                frame.system.dpc_percent + frame.system.interrupt_percent >= KERNEL_LOAD_PERCENT
            }),
        });
    }

    let starts = average(recent, |frame| frame.system.process_starts_per_s);
    if starts >= STORM_STARTS_PER_S {
        let exact = recent.iter().all(|frame| frame.system.starts_exact);
        let consumers = storm_starters(recent, catalog);
        let mut chain = vec![Step {
            role: "Process starts",
            value: if exact {
                format!("{starts:.0}/s")
            } else {
                format!("at least {starts:.0}/s")
            },
        }];
        if let Some(group) = busiest_churn(recent) {
            chain.push(Step {
                role: "Most frequent",
                value: group,
            });
        }
        chain.extend(top_step(&consumers));
        findings.push(Finding {
            symptom: Symptom::Hang,
            kind: Kind::ProcessStorm,
            title: "Process storm".to_string(),
            certainty: if exact {
                Certainty::Measured
            } else {
                Certainty::Correlated
            },
            chain,
            consumers,
            since_seconds: duration(frames, |frame| {
                frame.system.process_starts_per_s >= STORM_STARTS_PER_S
            }),
        });
    }

    // Check each GPU separately so an idle integrated GPU cannot mask a saturated adapter.
    let gpu_full = last.gpus.iter().enumerate().find(|(_, gpu)| {
        gpu.utilization_percent
            .is_some_and(|load| load >= GPU_FULL_PERCENT)
            && gpu
                .memory_used_percent()
                .is_some_and(|used| used >= GPU_FULL_PERCENT)
    });
    if let Some((index, gpu)) = gpu_full {
        {
            findings.push(Finding {
                symptom: Symptom::Hang,
                kind: Kind::GpuFull,
                title: "GPU and VRAM full".to_string(),
                certainty: Certainty::Correlated,
                chain: vec![Step {
                    role: "Resource",
                    value: format!(
                        "GPU{} {:.0} %, VRAM {} of {}",
                        gpu_suffix(last, index)
                            .map(|label| format!(" {}", label.trim_start_matches("GPU ")))
                            .unwrap_or_default(),
                        gpu.utilization_percent.unwrap_or_default(),
                        bytes_text(gpu.memory_used_bytes.unwrap_or_default() as f64),
                        bytes_text(gpu.memory_total_bytes.unwrap_or_default() as f64)
                    ),
                }],
                consumers: Vec::new(),
                since_seconds: 0,
            });
        }
    }

    // Look back several minutes because fans respond to load with a delay.
    let heat_start = frames.len().saturating_sub(HEAT_SECONDS);
    let heat_window = &frames[heat_start..];
    // Treat missing history as idle time. Ten seconds of load alone cannot establish thermal load.
    let heat_cpu = heat_window
        .iter()
        .map(|frame| frame.system.cpu_percent)
        .sum::<f32>()
        / heat_window.len().max(HEAT_SECONDS) as f32;
    let mut heat_active = false;
    let cpu_c = |frame: &Frame| {
        frame
            .system
            .sensors
            .as_ref()
            .and_then(|sensors| sensors.cpu_c)
    };
    let sensors = last.sensors.as_ref();
    let cpu_hot = sensors
        .and_then(|item| item.cpu_c)
        .is_some_and(|temperature| temperature >= HEAT_CPU_TEMP_C);
    if heat_cpu >= HEAT_CPU_PERCENT || cpu_hot {
        heat_active = true;
        let consumers = top_consumers(
            heat_window,
            catalog,
            |usage| usage.cpu_percent,
            true,
            percent_text,
        );
        let mut chain = Vec::new();
        // Use sensor measurements where available and infer heat from load otherwise.
        if let Some(temperature) = sensors.and_then(|item| item.cpu_c) {
            chain.push(Step {
                role: "CPU",
                value: format!("{temperature:.0} °C"),
            });
        }
        if let Some(fan) =
            sensors.and_then(|item| item.fans.iter().find(|fan| fan.name == "CPU Fan"))
        {
            chain.push(Step {
                role: "CPU fan",
                value: format!("{:.0} rpm", fan.rpm),
            });
        }
        chain.push(Step {
            role: "CPU, 2 min average",
            value: percent_text(heat_cpu),
        });
        chain.extend(top_step(&consumers));
        let (title, certainty, since_seconds) = if cpu_hot {
            (
                "CPU heat load",
                Certainty::Measured,
                duration(frames, |frame| {
                    cpu_c(frame).is_some_and(|temperature| temperature >= HEAT_CPU_TEMP_C)
                }),
            )
        } else {
            (
                "Sustained CPU load",
                Certainty::Correlated,
                duration(frames, |frame| frame.system.cpu_percent >= HEAT_CPU_PERCENT),
            )
        };
        findings.push(Finding {
            symptom: Symptom::Heat,
            kind: Kind::HeatCpu,
            title: title.to_string(),
            certainty,
            chain,
            consumers,
            since_seconds,
        });
    }
    let gpu_hot = |gpu: &GpuMetric| {
        gpu.temperature_c
            .is_some_and(|celsius| celsius >= HEAT_GPU_TEMP_C)
            || gpu
                .fan_percent
                .is_some_and(|fan| fan >= HEAT_GPU_FAN_PERCENT)
    };
    // Hottest GPU above the threshold.
    let hot = last
        .gpus
        .iter()
        .enumerate()
        .filter(|(_, gpu)| gpu_hot(gpu))
        .max_by(|(_, a), (_, b)| {
            a.temperature_c
                .unwrap_or(0.0)
                .total_cmp(&b.temperature_c.unwrap_or(0.0))
        });
    if let Some((index, gpu)) = hot {
        {
            heat_active = true;
            let mut chain = vec![Step {
                role: "GPU",
                value: format!(
                    "{}{}",
                    gpu.temperature_c
                        .map_or_else(|| "–".to_string(), |celsius| format!("{celsius:.0} °C")),
                    gpu_suffix(last, index)
                        .map(|label| format!(" ({})", label.trim()))
                        .unwrap_or_default()
                ),
            }];
            if let Some(fan) = gpu.fan_percent {
                chain.push(Step {
                    role: "GPU fan",
                    value: percent_text(fan),
                });
            }
            if let Some(power) = gpu.power_w {
                chain.push(Step {
                    role: "GPU power",
                    value: format!("{power:.0} W"),
                });
            }
            let consumers = top_consumers(
                recent,
                catalog,
                |usage| usage.gpu_percent,
                false,
                percent_text,
            );
            chain.extend(top_step(&consumers));
            findings.push(Finding {
                symptom: Symptom::Heat,
                kind: Kind::HeatGpu,
                title: "GPU heat load".to_string(),
                certainty: Certainty::Measured,
                chain,
                consumers,
                since_seconds: duration(frames, |frame| {
                    frame.system.gpus.iter().any(|gpu| {
                        gpu.temperature_c
                            .is_some_and(|celsius| celsius >= HEAT_GPU_TEMP_C)
                    })
                }),
            });
        }
    }

    let limit = average(recent, |frame| frame.system.cpu_limit_percent);
    if limit > 0.0 && limit < CPU_THROTTLED_PERCENT {
        heat_active = true;
        findings.push(Finding {
            symptom: Symptom::Heat,
            kind: Kind::Throttled,
            title: "CPU throttled".to_string(),
            certainty: Certainty::Measured,
            chain: vec![
                Step {
                    role: "Performance limit",
                    value: percent_text(limit),
                },
                Step {
                    role: "Clock",
                    value: format!("{:.2} GHz", last.cpu_mhz / 1000.0),
                },
            ],
            consumers: Vec::new(),
            since_seconds: duration(frames, |frame| {
                frame.system.cpu_limit_percent > 0.0
                    && frame.system.cpu_limit_percent < CPU_THROTTLED_PERCENT
            }),
        });
    }

    if hang_active
        && !findings
            .iter()
            .any(|finding| finding.symptom == Symptom::Hang)
    {
        let mut chain = vec![Step {
            role: "Normal priority timer",
            value: format!(
                "{:.0} ms late",
                maximum(recent, |frame| frame.system.probes.sched_normal_ms)
            ),
        }];
        chain.push(Step {
            role: "Disk probe",
            value: format!(
                "{:.0} ms",
                maximum(recent, |frame| frame.system.probes.io_ms)
            ),
        });
        chain.push(Step {
            role: "Shell response",
            value: format!(
                "{:.0} ms",
                maximum(recent, |frame| frame.system.probes.ui_ms)
            ),
        });
        findings.insert(
            0,
            Finding {
                symptom: Symptom::Hang,
                kind: Kind::Unknown,
                title: "Slow response, cause unknown".to_string(),
                certainty: Certainty::Measured,
                chain,
                consumers: Vec::new(),
                since_seconds: 0,
            },
        );
    }

    if last.events_lost > 0 {
        findings.push(Finding {
            symptom: Symptom::Hang,
            kind: Kind::EventsLost,
            title: "Capture incomplete".to_string(),
            certainty: Certainty::Measured,
            chain: vec![Step {
                role: "Lost events",
                value: last.events_lost.to_string(),
            }],
            consumers: Vec::new(),
            since_seconds: 0,
        });
    }

    Report {
        findings,
        hang_active,
        heat_active,
    }
}

/// A continuous period of poor responsiveness or thermal load.
#[derive(Clone, Debug, PartialEq)]
pub struct Incident {
    pub symptom: Symptom,
    pub start_ms: u64,
    pub end_ms: u64,
    pub title: String,
    /// Type of the first finding, if available, for use in explanations.
    pub kind: Option<Kind>,
    pub consumer: Option<String>,
}

/// Evaluation interval and lookback window.
const INCIDENT_STEP: usize = 5;
const INCIDENT_LOOKBACK: usize = 120;
/// Quiet period required to close an incident.
const INCIDENT_QUIET_MS: u64 = 15_000;

/// Scans history for incidents and returns them in chronological order.
pub fn find_incidents(frames: &[Frame], catalog: &Catalog) -> Vec<Incident> {
    let mut done: Vec<Incident> = Vec::new();
    let mut open: [Option<Incident>; 2] = [None, None];
    let mut end = INCIDENT_STEP.min(frames.len());
    while end <= frames.len() && end > 0 {
        let window = &frames[end.saturating_sub(INCIDENT_LOOKBACK)..end];
        let report = analyze(window, catalog);
        let now = window[window.len() - 1].time_ms;

        for (slot, symptom) in [(0, Symptom::Hang), (1, Symptom::Heat)] {
            // Include every finding. Even with timers running on time, CPU saturation belongs in
            // the history.
            let active = report
                .of(symptom)
                .any(|finding| finding.kind != Kind::EventsLost);
            if active {
                let finding = report
                    .of(symptom)
                    .find(|finding| finding.kind != Kind::EventsLost);
                let title = finding.map_or_else(String::new, |finding| finding.title.clone());
                let kind = finding.map(|finding| finding.kind);
                let consumer = finding
                    .and_then(|finding| finding.consumers.first())
                    .map(|consumer| consumer.owner.label.clone());
                match &mut open[slot] {
                    Some(incident) => {
                        incident.end_ms = now;
                        if incident.consumer.is_none() {
                            incident.consumer = consumer;
                        }
                    }
                    None => {
                        open[slot] = Some(Incident {
                            symptom,
                            start_ms: window[window.len().saturating_sub(INCIDENT_STEP)].time_ms,
                            end_ms: now,
                            title,
                            kind,
                            consumer,
                        });
                    }
                }
            } else if let Some(incident) = &open[slot]
                && now.saturating_sub(incident.end_ms) > INCIDENT_QUIET_MS
                && let Some(closed) = open[slot].take()
            {
                done.push(closed);
            }
        }
        if end == frames.len() {
            break;
        }
        end = (end + INCIDENT_STEP).min(frames.len());
    }
    done.extend(open.into_iter().flatten());
    done.sort_by_key(|incident| incident.start_ms);
    done
}

/// Rank owners by the number of children in churn groups, regardless of CPU usage.
fn storm_starters(recent: &[Frame], catalog: &Catalog) -> Vec<Consumer> {
    let mut totals: HashMap<ProcKey, (Owner, u32)> = HashMap::new();
    for frame in recent {
        for group in &frame.churn {
            let owner = group
                .parent
                .and_then(|parent| owner_of(parent, catalog))
                .unwrap_or_else(|| Owner::unknown(&group.name));
            totals.entry(owner.key).or_insert((owner, 0)).1 += group.count;
        }
    }
    let starts = |count: f32| format!("×{count:.0}");
    let consumers: Vec<Consumer> = totals
        .into_values()
        .map(|(owner, count)| Consumer {
            owner,
            value: count as f32,
            value_text: starts(count as f32),
            parts: Vec::new(),
        })
        .collect();
    largest(by_project(consumers, catalog, &starts))
}

/// Process counts and launcher attribution from [`Frame::churn`].
#[derive(Clone, Debug, PartialEq)]
pub struct SeenStarts {
    /// Newly observed processes when polling, or recorded exits in full mode.
    pub seen: u32,
    /// Most frequent known launcher and its process count. Exclude unknown parents from
    /// launcher counts and combine sessions of the same project.
    pub starter: Option<(String, u32)>,
}

/// Counts processes in churn groups across `frames` and finds the most frequent known launcher.
pub fn seen_starts(frames: &[Frame], catalog: &Catalog) -> SeenStarts {
    let mut seen = 0;
    let mut starters: HashMap<String, (String, u32)> = HashMap::new();
    for group in frames.iter().flat_map(|frame| &frame.churn) {
        seen += group.count;
        let Some(owner) = group.parent.and_then(|parent| owner_of(parent, catalog)) else {
            continue;
        };
        let (key, label) = agent_project(owner.key, catalog)
            .unwrap_or_else(|| (format!("{:?}", owner.key), owner.label));
        starters.entry(key).or_insert((label, 0)).1 += group.count;
    }
    let starter = starters
        .into_values()
        .max_by(|left, right| left.1.cmp(&right.1).then_with(|| right.0.cmp(&left.0)));
    SeenStarts { seen, starter }
}

fn busiest_churn(recent: &[Frame]) -> Option<String> {
    let mut groups: HashMap<&str, u32> = HashMap::new();
    for frame in recent {
        for group in &frame.churn {
            *groups.entry(group.name.as_str()).or_default() += group.count;
        }
    }
    let (name, count) = groups
        .into_iter()
        .max_by(|left, right| left.1.cmp(&right.1).then_with(|| right.0.cmp(left.0)))?;
    Some(format!("{name} ×{count}"))
}

/// Use labels such as “GPU 1” as in Task Manager. Omit the label for a single GPU.
fn gpu_suffix(system: &SystemMetric, index: usize) -> Option<String> {
    (system.gpus.len() > 1).then(|| format!("GPU {index}"))
}

#[cfg(test)]
mod tests {
    use super::{Certainty, Kind, Symptom, analyze};
    use mon_collect::catalog::Catalog;
    use mon_model::{
        ChurnGroup, DiskMetric, FanMetric, Frame, GpuMetric, ProbeMetric, ProcKey, ProcMeta,
        ProcUsage, SensorMetric, SystemMetric,
    };

    fn key(pid: u32) -> ProcKey {
        ProcKey {
            pid,
            start_time: u64::from(pid),
        }
    }

    fn catalog() -> Catalog {
        let mut catalog = Catalog::default();
        let mut add = |pid: u32, parent: Option<u32>, name: &str| {
            catalog.insert(ProcMeta {
                key: key(pid),
                parent: parent.map(key),
                parent_pid: parent.unwrap_or(0),
                name: name.to_string(),
                session: 1,
                command: None,
                directory: None,
                inherited: Default::default(),
            });
        };
        add(1, None, "explorer.exe");
        add(10, Some(1), "codex.exe");
        add(11, Some(10), "python.exe");
        add(12, Some(11), "pytest.exe");
        add(20, Some(1), "firefox.exe");
        add(30, Some(1), "Code.exe");
        catalog
    }

    fn calm() -> Frame {
        Frame {
            time_ms: 0,
            interval_s: 1.0,
            system: SystemMetric {
                cpu_percent: 8.0,
                dpc_percent: 0.3,
                logical_cpus: 32,
                memory_available_bytes: 40 << 30,
                memory_total_bytes: 64 << 30,
                commit_used_bytes: 30 << 30,
                commit_limit_bytes: 70 << 30,
                disks: vec![DiskMetric {
                    label: "C".to_string(),
                    latency_ms: 0.5,
                    ..DiskMetric::default()
                }],
                probes: ProbeMetric {
                    sched_normal_ms: 1.0,
                    sched_high_ms: 0.5,
                    io_ms: 0.3,
                    ui_ms: 1.0,
                    hung_pid: None,
                    blocked_by_pid: None,
                    foreground_pid: Some(30),
                },
                ..SystemMetric::default()
            },
            usage: vec![(
                key(20),
                ProcUsage {
                    cpu_percent: 2.0,
                    ..ProcUsage::default()
                },
            )],
            churn: Vec::new(),
            gpu_loads: Vec::new(),
        }
    }

    fn series(count: usize, change: impl Fn(&mut Frame)) -> Vec<Frame> {
        (0..count)
            .map(|index| {
                let mut frame = calm();
                frame.time_ms = index as u64 * 1000;
                change(&mut frame);
                frame
            })
            .collect()
    }

    fn kinds(frames: &[Frame]) -> Vec<Kind> {
        analyze(frames, &catalog())
            .findings
            .iter()
            .map(|finding| finding.kind)
            .collect()
    }

    #[test]
    fn calm_system_reports_nothing() {
        let report = analyze(&series(60, |_| {}), &catalog());
        assert!(report.findings.is_empty(), "{:?}", report.findings);
        assert!(!report.hang_active);
        assert!(!report.heat_active);
        assert_eq!(report.headline(), "All clear");
    }

    #[test]
    fn empty_history_is_no_finding() {
        assert_eq!(analyze(&[], &catalog()).findings.len(), 0);
    }

    /// Three sessions share a project's load. Much of the load is unattributed, and one session
    /// also starts many short-lived processes.
    fn agent_storm(exact: bool) -> (Vec<Frame>, Catalog) {
        let mut catalog = catalog();
        for (pid, directory) in [
            (40, r"C:\examples\shop\.worktrees\task-1"),
            (50, r"C:\examples\shop\.worktrees\task-2"),
            (60, r"C:\examples\shop"),
        ] {
            catalog.insert(ProcMeta {
                key: key(pid),
                parent: None,
                parent_pid: 0,
                name: "claude.exe".to_string(),
                session: 1,
                command: None,
                directory: Some(directory.to_string()),
                inherited: Default::default(),
            });
            catalog.insert(ProcMeta {
                key: key(pid + 1),
                parent: Some(key(pid)),
                parent_pid: pid,
                name: "node.exe".to_string(),
                session: 1,
                command: None,
                directory: None,
                inherited: Default::default(),
            });
        }
        let frames = series(10, |frame| {
            frame.system.cpu_percent = 97.0;
            frame.system.dpc_percent = 1.0;
            frame.system.process_starts_per_s = 150.0;
            frame.system.starts_exact = exact;
            frame.usage = [(41, 9.0), (51, 6.0), (61, 3.0), (20, 12.0)]
                .map(|(pid, cpu_percent)| {
                    (
                        key(pid),
                        ProcUsage {
                            cpu_percent,
                            ..ProcUsage::default()
                        },
                    )
                })
                .to_vec();
            frame.churn = vec![ChurnGroup {
                parent: Some(key(51)),
                name: "bash".to_string(),
                count: 150,
                cpu_percent: 2.0,
            }];
        });
        (frames, catalog)
    }

    fn cpu_finding(report: &super::Report) -> &super::Finding {
        report
            .findings
            .iter()
            .find(|finding| finding.kind == Kind::CpuSaturated)
            .expect("Befund")
    }

    #[test]
    fn cpu_saturation_shows_unattributed_cpu_and_sessions_per_project() {
        let (frames, catalog) = agent_storm(false);
        let report = analyze(&frames, &catalog);
        let finding = cpu_finding(&report);
        let shop = &finding.consumers[0];
        assert_eq!(shop.label(), "claude · shop ×3");
        assert!((shop.value - 20.0).abs() < 0.01, "{}", shop.value);
        // Keep individual sessions in descending order of usage. Session 50 includes the measured
        // usage of its short-lived children.
        let parts: Vec<(&str, &str)> = shop
            .parts
            .iter()
            .map(|part| (part.owner.label.as_str(), part.value_text.as_str()))
            .collect();
        assert_eq!(
            parts,
            [
                ("claude · task-1 · PID 40", "9 %"),
                ("claude · task-2 · PID 50", "8 %"),
                ("claude · shop · PID 60", "3 %"),
            ]
        );
        // Group only usage already attributed to sessions. The measured total must stay the same.
        let total: f32 = finding
            .consumers
            .iter()
            .map(|consumer| consumer.value)
            .sum();
        assert!((total - 32.0).abs() < 0.01, "{total}");
        let steps: Vec<(&str, &str)> = finding
            .chain
            .iter()
            .map(|step| (step.role, step.value.as_str()))
            .collect();
        // 97 − 1 DPC − 32 recorded = 64 unattributed points, more than the largest consumer.
        assert_eq!(
            steps,
            [
                ("Resource", "CPU 97 %"),
                ("Not attributed", "64 %"),
                ("Top consumer", "claude · shop ×3, 20 %"),
                ("Process storm", "at least 150/s"),
                // Five frames with 150 observed starts each, all from one session of the project.
                ("Most seen starts from", "claude · shop, 750 of 750"),
                ("Capture", "Basic, short-lived processes are not measured"),
            ]
        );
        assert_eq!(finding.certainty, Certainty::Correlated);
        let text = report.to_text();
        assert!(text.contains("claude · shop ×3"), "{text}");
        assert!(text.contains("claude · task-1 · PID 40"), "{text}");

        // Full capture makes the coverage note unnecessary.
        let (frames, catalog) = agent_storm(true);
        let report = analyze(&frames, &catalog);
        assert!(
            cpu_finding(&report)
                .chain
                .iter()
                .all(|step| step.role != "Capture")
        );
    }

    /// Only a few of the 150 starts per second are visible. Attribute only observed starts with
    /// known parents.
    #[test]
    fn storm_starter_is_named_only_for_seen_starts_with_a_known_parent() {
        let (mut frames, catalog) = agent_storm(false);
        for frame in &mut frames {
            frame.churn = vec![
                ChurnGroup {
                    parent: Some(key(51)),
                    name: "bash".to_string(),
                    count: 1,
                    cpu_percent: 0.0,
                },
                ChurnGroup {
                    parent: None,
                    name: "bash".to_string(),
                    count: 2,
                    cpu_percent: 0.0,
                },
            ];
        }
        let report = analyze(&frames, &catalog);
        let steps: Vec<(&str, &str)> = cpu_finding(&report)
            .chain
            .iter()
            .map(|step| (step.role, step.value.as_str()))
            .collect();
        assert!(
            steps.contains(&("Process storm", "at least 150/s")),
            "{steps:?}"
        );
        assert!(
            steps.contains(&("Most seen starts from", "claude · shop, 5 of 15")),
            "{steps:?}"
        );

        // With all parents unknown, report the burst without naming a launcher.
        for frame in &mut frames {
            frame.churn.remove(0);
        }
        let report = analyze(&frames, &catalog);
        let chain = &cpu_finding(&report).chain;
        assert!(chain.iter().any(|step| step.role == "Process storm"));
        assert!(
            chain
                .iter()
                .all(|step| step.role != "Most seen starts from" && !step.value.contains("bash")),
            "{chain:?}"
        );
        assert_eq!(
            super::seen_starts(&frames[5..], &catalog),
            super::SeenStarts {
                seen: 10,
                starter: None
            }
        );
    }

    #[test]
    fn small_unattributed_rest_and_storm_without_rest_add_nothing() {
        // Recorded processes account for almost all usage. Omit both the remainder and the burst
        // hint.
        let (mut frames, catalog) = agent_storm(false);
        for frame in &mut frames {
            frame.usage.push((
                key(30),
                ProcUsage {
                    cpu_percent: 60.0,
                    ..ProcUsage::default()
                },
            ));
        }
        let report = analyze(&frames, &catalog);
        let roles: Vec<&str> = cpu_finding(&report)
            .chain
            .iter()
            .map(|step| step.role)
            .collect();
        assert_eq!(roles, ["Resource", "Top consumer"]);
    }

    #[test]
    fn cpu_saturation_names_the_agent_tree_not_the_worker() {
        let frames = series(20, |frame| {
            frame.system.cpu_percent = 95.0;
            frame.system.probes.sched_normal_ms = 80.0;
            frame.usage = vec![
                (
                    key(12),
                    ProcUsage {
                        cpu_percent: 80.0,
                        ..ProcUsage::default()
                    },
                ),
                (
                    key(20),
                    ProcUsage {
                        cpu_percent: 5.0,
                        ..ProcUsage::default()
                    },
                ),
            ];
        });
        let report = analyze(&frames, &catalog());
        assert!(report.hang_active);
        let finding = report.of(Symptom::Hang).next().expect("Befund");
        assert_eq!(finding.kind, Kind::CpuSaturated);
        assert_eq!(finding.consumers[0].owner.label, "codex");
        assert_eq!(finding.consumers[0].owner.key, key(10));
        assert_eq!(finding.certainty, Certainty::Correlated);
        assert_eq!(finding.since_seconds, 20);
        assert_eq!(finding.chain[0].role, "Foreground");
        assert_eq!(finding.chain[0].value, "Code");
    }

    #[test]
    fn short_cpu_spike_does_not_trigger() {
        let mut frames = series(30, |_| {});
        frames[29].system.cpu_percent = 100.0;
        assert!(!kinds(&frames).contains(&Kind::CpuSaturated));
    }

    #[test]
    fn memory_pressure_needs_low_memory_or_paging() {
        let frames = series(10, |frame| {
            frame.system.memory_available_bytes = 2 << 30;
            frame.usage = vec![(
                key(20),
                ProcUsage {
                    private_bytes: 30 << 30,
                    ..ProcUsage::default()
                },
            )];
        });
        let report = analyze(&frames, &catalog());
        let finding = report.of(Symptom::Hang).next().expect("Befund");
        assert_eq!(finding.kind, Kind::MemoryLow);
        assert_eq!(finding.consumers[0].owner.label, "firefox");

        // With 10% free and little paging, expect no finding.
        let frames = series(10, |frame| frame.system.memory_available_bytes = 6 << 30);
        assert!(!kinds(&frames).contains(&Kind::MemoryLow));
        // With 10% free and heavy paging, expect a finding.
        let frames = series(10, |frame| {
            frame.system.memory_available_bytes = 6 << 30;
            frame.system.pages_in_per_s = 5000.0;
        });
        assert!(kinds(&frames).contains(&Kind::MemoryLow));
    }

    #[test]
    fn commit_limit_is_its_own_finding() {
        let frames = series(5, |frame| frame.system.commit_used_bytes = 66 << 30);
        assert!(kinds(&frames).contains(&Kind::CommitHigh));
    }

    #[test]
    fn disk_saturation_names_drive_and_consumer() {
        let frames = series(10, |frame| {
            frame.system.disks[0].latency_ms = 120.0;
            frame.system.disks[0].queue = 40.0;
            frame.usage = vec![(
                key(12),
                ProcUsage {
                    read_bytes_per_s: 400.0 * 1024.0 * 1024.0,
                    ..ProcUsage::default()
                },
            )];
        });
        let report = analyze(&frames, &catalog());
        let finding = report.of(Symptom::Hang).next().expect("Befund");
        assert_eq!(finding.kind, Kind::DiskBusy);
        assert_eq!(finding.title, "Disk C overloaded");
        assert_eq!(finding.consumers[0].owner.label, "codex");
        assert_eq!(finding.consumers[0].value_text, "400.0 MB/s");
    }

    #[test]
    fn kernel_load_is_separated_from_cpu_saturation() {
        let frames = series(10, |frame| {
            frame.system.cpu_percent = 30.0;
            frame.system.probes.sched_high_ms = 60.0;
            frame.system.probes.sched_normal_ms = 60.0;
        });
        let found = kinds(&frames);
        assert!(found.contains(&Kind::KernelLoad));
        assert!(!found.contains(&Kind::CpuSaturated));

        let frames = series(10, |frame| {
            frame.system.dpc_percent = 18.0;
        });
        assert!(kinds(&frames).contains(&Kind::KernelLoad));
    }

    #[test]
    fn process_storm_reports_count_and_exactness() {
        let frames = series(10, |frame| {
            frame.system.process_starts_per_s = 60.0;
            frame.system.starts_exact = true;
            frame.churn = vec![ChurnGroup {
                parent: Some(key(11)),
                name: "pytest".to_string(),
                count: 60,
                cpu_percent: 30.0,
            }];
        });
        let report = analyze(&frames, &catalog());
        let finding = report.of(Symptom::Hang).next().expect("Befund");
        assert_eq!(finding.kind, Kind::ProcessStorm);
        assert_eq!(finding.certainty, Certainty::Measured);
        assert_eq!(finding.chain[0].value, "60/s");
        assert_eq!(finding.chain[1].value, "pytest ×300");
        assert_eq!(
            finding.consumers[0].owner.label, "codex",
            "kurzlebige Prozesse zählen zu dem, der sie startet"
        );
        assert_eq!(finding.consumers[0].value_text, "×300");

        let frames = series(10, |frame| frame.system.process_starts_per_s = 30.0);
        let report = analyze(&frames, &catalog());
        let finding = report.of(Symptom::Hang).next().expect("Befund");
        assert_eq!(finding.certainty, Certainty::Correlated);
        assert_eq!(finding.chain[0].value, "at least 30/s");
    }

    #[test]
    fn hung_window_is_named_and_measured() {
        let frames = series(5, |frame| frame.system.probes.hung_pid = Some(30));
        let report = analyze(&frames, &catalog());
        let finding = report.of(Symptom::Hang).next().expect("Befund");
        assert_eq!(finding.kind, Kind::WindowHung);
        assert_eq!(finding.title, "Not responding: Code");
        assert_eq!(finding.certainty, Certainty::Measured);
        assert_eq!(
            finding.consumers[0].owner.label, "Code",
            "Karte führt zum Programm"
        );
    }

    #[test]
    fn report_text_names_finding_and_cause() {
        let frames = series(5, |frame| frame.system.probes.hung_pid = Some(30));
        let text = analyze(&frames, &catalog()).to_text();
        assert!(text.starts_with("Hang\n"), "{text}");
        assert!(
            text.contains("Hang: Not responding: Code (measured"),
            "{text}"
        );
    }

    #[test]
    fn hung_window_names_what_it_waits_for() {
        let frames = series(5, |frame| {
            frame.system.probes.hung_pid = Some(30);
            frame.system.probes.blocked_by_pid = Some(12);
        });
        let report = analyze(&frames, &catalog());
        let finding = report.of(Symptom::Hang).next().expect("Befund");
        assert_eq!(finding.chain[1].role, "Waiting for");
        assert_eq!(finding.chain[1].value, "pytest");
    }

    #[test]
    fn bad_response_without_cause_says_so() {
        let frames = series(10, |frame| frame.system.probes.ui_ms = 900.0);
        let report = analyze(&frames, &catalog());
        assert!(report.hang_active);
        assert_eq!(report.findings[0].kind, Kind::Unknown);
        assert_eq!(report.findings[0].title, "Slow response, cause unknown");
    }

    #[test]
    fn heat_looks_back_after_the_load_already_ended() {
        // Fans still run after 90 seconds of full load from the agent and 20 seconds of idle time.
        let mut frames = series(90, |frame| {
            frame.system.cpu_percent = 80.0;
            frame.usage = vec![(
                key(12),
                ProcUsage {
                    cpu_percent: 70.0,
                    ..ProcUsage::default()
                },
            )];
        });
        frames.extend(series(20, |_| {}));
        let report = analyze(&frames, &catalog());
        assert!(!report.hang_active);
        assert!(report.heat_active);
        let finding = report.of(Symptom::Heat).next().expect("Befund");
        assert_eq!(finding.kind, Kind::HeatCpu);
        assert_eq!(finding.consumers[0].owner.label, "codex");
        assert!(
            kinds(&frames)
                .iter()
                .all(|kind| *kind != Kind::CpuSaturated)
        );
    }

    #[test]
    fn short_load_is_not_yet_heat() {
        let frames = series(10, |frame| frame.system.cpu_percent = 100.0);
        assert!(!analyze(&frames, &catalog()).heat_active);
    }

    #[test]
    fn cpu_heat_is_measured_when_sensors_report_it() {
        let frames = series(5, |frame| {
            frame.system.cpu_percent = 20.0;
            frame.system.sensors = Some(SensorMetric {
                cpu_c: Some(92.0),
                fans: vec![FanMetric {
                    name: "CPU Fan".to_string(),
                    rpm: 2400.0,
                    percent: Some(90.0),
                }],
                ..SensorMetric::default()
            });
        });
        let report = analyze(&frames, &catalog());
        assert!(report.heat_active);
        let finding = report.of(Symptom::Heat).next().expect("Befund");
        assert_eq!(finding.kind, Kind::HeatCpu);
        assert_eq!(finding.title, "CPU heat load");
        assert_eq!(finding.certainty, Certainty::Measured);
        assert_eq!(finding.chain[0].value, "92 °C");
        assert_eq!(finding.chain[1].value, "2400 rpm");
    }

    #[test]
    fn a_cool_cpu_under_short_load_is_no_heat() {
        let frames = series(10, |frame| {
            frame.system.cpu_percent = 100.0;
            frame.system.sensors = Some(SensorMetric {
                cpu_c: Some(70.0),
                ..SensorMetric::default()
            });
        });
        assert!(!analyze(&frames, &catalog()).heat_active);
    }

    #[test]
    fn gpu_heat_is_reported_from_sensors() {
        let frames = series(5, |frame| {
            // Alongside an idle integrated GPU.
            frame.system.gpus = vec![
                GpuMetric {
                    utilization_percent: Some(2.0),
                    ..GpuMetric::default()
                },
                GpuMetric {
                    utilization_percent: Some(99.0),
                    temperature_c: Some(84.0),
                    fan_percent: Some(70.0),
                    power_w: Some(480.0),
                    memory_used_bytes: Some(10 << 30),
                    memory_total_bytes: Some(32 << 30),
                    shared_used_bytes: None,
                },
            ];
        });
        let report = analyze(&frames, &catalog());
        assert!(report.heat_active);
        let finding = report.of(Symptom::Heat).next().expect("Befund");
        assert_eq!(finding.kind, Kind::HeatGpu);
        assert_eq!(finding.chain[0].value, "84 °C (GPU 1)");
        assert_eq!(finding.chain[2].value, "480 W");
    }

    #[test]
    fn hang_and_heat_can_have_different_causes() {
        let frames = series(120, |frame| {
            frame.system.cpu_percent = 60.0;
            frame.system.probes.io_ms = 200.0;
            frame.system.disks[0].latency_ms = 90.0;
            frame.usage = vec![
                (
                    key(12),
                    ProcUsage {
                        cpu_percent: 2.0,
                        read_bytes_per_s: 800.0 * 1024.0 * 1024.0,
                        ..ProcUsage::default()
                    },
                ),
                (
                    key(20),
                    ProcUsage {
                        cpu_percent: 50.0,
                        ..ProcUsage::default()
                    },
                ),
            ];
        });
        let report = analyze(&frames, &catalog());
        let hang = report.of(Symptom::Hang).next().expect("Hänger");
        let heat = report.of(Symptom::Heat).next().expect("Wärme");
        assert_eq!(hang.consumers[0].owner.label, "codex");
        assert_eq!(heat.consumers[0].owner.label, "firefox");
        assert_eq!(report.headline(), "Hang and heat load");
    }

    #[test]
    fn finds_separate_incidents_in_a_recording() {
        let mut frames = series(30, |_| {});
        frames.extend(series(20, |frame| {
            frame.system.cpu_percent = 96.0;
            frame.system.probes.sched_normal_ms = 90.0;
            frame.usage = vec![(
                key(12),
                ProcUsage {
                    cpu_percent: 90.0,
                    ..ProcUsage::default()
                },
            )];
        }));
        frames.extend(series(60, |_| {}));
        frames.extend(series(20, |frame| frame.system.probes.ui_ms = 1500.0));
        for (index, frame) in frames.iter_mut().enumerate() {
            frame.time_ms = index as u64 * 1000;
        }
        let incidents = super::find_incidents(&frames, &catalog());
        let hangs: Vec<_> = incidents
            .iter()
            .filter(|incident| incident.symptom == Symptom::Hang)
            .collect();
        assert_eq!(hangs.len(), 2, "{incidents:?}");
        assert_eq!(hangs[0].title, "CPU saturated");
        assert_eq!(hangs[0].consumer.as_deref(), Some("codex"));
        assert!(hangs[0].start_ms >= 25_000 && hangs[0].start_ms <= 40_000);
        assert_eq!(hangs[1].title, "Slow response, cause unknown");
    }

    #[test]
    fn saturation_without_late_timers_is_still_an_incident() {
        let mut frames = series(30, |_| {});
        frames.extend(series(25, |frame| {
            frame.system.cpu_percent = 100.0;
            frame.system.probes.sched_normal_ms = 10.0;
        }));
        frames.extend(series(30, |_| {}));
        for (index, frame) in frames.iter_mut().enumerate() {
            frame.time_ms = index as u64 * 1000;
        }
        let incidents = super::find_incidents(&frames, &catalog());
        assert_eq!(incidents.len(), 1, "{incidents:?}");
        assert_eq!(incidents[0].title, "CPU saturated");
    }

    #[test]
    fn no_incidents_in_a_calm_recording() {
        assert!(super::find_incidents(&series(200, |_| {}), &catalog()).is_empty());
        assert!(super::find_incidents(&[], &catalog()).is_empty());
    }

    #[test]
    fn throttling_is_measured_heat() {
        let frames = series(5, |frame| {
            frame.system.cpu_limit_percent = 80.0;
            frame.system.cpu_mhz = 3400.0;
        });
        let report = analyze(&frames, &catalog());
        assert!(report.heat_active);
        let finding = report.of(Symptom::Heat).next().expect("Befund");
        assert_eq!(finding.kind, Kind::Throttled);
        assert_eq!(finding.chain[1].value, "3.40 GHz");

        let frames = series(5, |frame| frame.system.cpu_limit_percent = 100.0);
        assert!(!kinds(&frames).contains(&Kind::Throttled));
        // With no counter available, zero means the throttling status is unknown.
        assert!(!kinds(&series(5, |_| {})).contains(&Kind::Throttled));
    }

    #[test]
    fn lost_events_are_visible() {
        let frames = series(5, |frame| frame.system.events_lost = 12);
        assert!(kinds(&frames).contains(&Kind::EventsLost));
    }
}
