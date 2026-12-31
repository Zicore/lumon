//! The Analysis page samples CPU time per thread and logical processor on demand. It reports what
//! the samples can explain and shows process origins from the active capture. Sampling stops after
//! a few seconds and leaves the regular capture unchanged.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use eframe::egui::{self, RichText};
use mon_collect::catalog::{Catalog, Platform};
use mon_collect::tree::{Node, NodeKind, agent_project, owner_of};
use mon_diagnose::Kind;
use mon_model::cpu_detail::{CpuDetail, ThreadPlacement};
use mon_model::{Frame, ProcKey};

use crate::app::{App, Page};
use crate::i18n::{decimal, t, tf};
use crate::kit::{self, Share, Stat, card, faint, soft};
use crate::platform::cpu_detail;
use crate::theme::{clock, colors, icon, icons, regular, semibold};

/// Number of one-second steps. On Linux, each step records where a thread ran.
const STEPS: u32 = 5;
/// Duration in seconds for displays outside this page.
pub const SECONDS: u32 = STEPS;
const STEP: Duration = Duration::from_secs(1);
/// Interval between cancellation checks.
const POLL: Duration = Duration::from_millis(100);
/// Load at which a logical processor counts as saturated.
const FULL_CORE: f32 = 85.0;
/// Load at which one thread occupies nearly a full logical processor.
const WHOLE_CORE: f32 = 80.0;
/// Minimum share of a processor for driver activity to count as significant.
const DRIVER_SHARE: f32 = 20.0;
const MIN_THREAD: f32 = 5.0;
/// Visible thread rows. Attribution includes all threads at or above `MIN_THREAD`.
const SHOWN_THREADS: usize = 8;
/// A thread restricted to this many processors may explain load on any of them. Only a single
/// allowed processor confirms placement.
const PINNED_AT_MOST: usize = 2;
/// Minimum unattributed load worth reporting, in percentage points of total CPU capacity.
const UNATTRIBUTED_SHARE: f32 = 10.0;

#[derive(Clone, Debug, PartialEq)]
pub struct CoreLoad {
    /// Percentage of the measurement interval.
    pub busy: f32,
    pub interrupts: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HotThread {
    pub process: ProcKey,
    pub process_name: String,
    pub tid: u32,
    /// Percentage of one logical processor (100 means fully occupied).
    pub percent: f32,
    /// Sample counts per processor, most frequent first.
    pub seen_on: Vec<(u32, u32)>,
    pub placement: ThreadPlacement,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    pub seconds: f32,
    pub finished_ms: u64,
    pub cores: Vec<CoreLoad>,
    pub threads: Vec<HotThread>,
    /// CPU time of all threads still running at the end, including small contributors, as a
    /// percentage of total CPU capacity.
    pub threads_total: f32,
    /// CPU time spent on the measurement itself.
    pub own_cpu_ms: Option<f32>,
}

/// Breakdown of CPU time during the measurement as percentages of total CPU capacity.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Balance {
    pub busy: f32,
    /// Driver time in interrupts and deferred procedure calls.
    pub drivers: f32,
    /// Threads still running at the end.
    pub threads: f32,
    /// Unexplained time combines measurement error with time spent in threads and processes that
    /// exited during sampling. Their separate contributions are unknown.
    pub unattributed: f32,
}

pub fn balance(report: &Report) -> Balance {
    let mean = |value: fn(&CoreLoad) -> f32| {
        if report.cores.is_empty() {
            0.0
        } else {
            report.cores.iter().map(value).sum::<f32>() / report.cores.len() as f32
        }
    };
    let busy = mean(|core| core.busy);
    let drivers = mean(|core| core.interrupts);
    Balance {
        busy,
        drivers,
        threads: report.threads_total,
        unattributed: (busy - drivers - report.threads_total).max(0.0),
    }
}

/// Process starts from the regular recording during analysis. They can help explain unattributed
/// time but are measured separately.
#[derive(Clone, Debug, PartialEq)]
pub struct Storm {
    /// Mean process start rate across the selected frames.
    pub starts_per_s: f32,
    /// Processes in churn groups, counted on first observation when polling or at exit in full mode.
    pub seen: u32,
    /// Most frequent known launcher and its process count across those groups.
    pub starter: Option<(String, u32)>,
}

/// Detects a process storm using only existing recording frames that overlap the measurement.
pub fn storm_during(report: &Report, frames: &[Frame], catalog: &Catalog) -> Option<Storm> {
    let start = report
        .finished_ms
        .saturating_sub((f64::from(report.seconds) * 1000.0) as u64);
    // Each frame covers the preceding second. Include the frame in which sampling ended.
    let during: Vec<Frame> = frames
        .iter()
        .filter(|frame| frame.time_ms > start && frame.time_ms <= report.finished_ms + 1000)
        .cloned()
        .collect();
    let diagnosis = mon_diagnose::analyze(&during, catalog);
    if !diagnosis
        .findings
        .iter()
        .any(|finding| finding.kind == Kind::ProcessStorm)
    {
        return None;
    }
    let mon_diagnose::SeenStarts { seen, starter } = mon_diagnose::seen_starts(&during, catalog);
    Some(Storm {
        starts_per_s: during
            .iter()
            .map(|frame| frame.system.process_starts_per_s)
            .sum::<f32>()
            / during.len().max(1) as f32,
        seen,
        starter,
    })
}

/// Evidence of where a thread ran.
#[derive(Clone, Debug, PartialEq)]
pub enum Where {
    /// Measured affinity restricts the thread to these processors.
    Only(Vec<u32>),
    /// Observed here in most samples.
    Mostly {
        cpu: u32,
        checks: u32,
        of: u32,
    },
    /// Observed on different processors across samples.
    Varies,
    /// The scheduler prefers this processor and it was saturated. Placement is uncertain.
    Prefers(u32),
    Unknown,
}

pub fn place(report: &Report, thread: &HotThread) -> Where {
    if let Some(allowed) = &thread.placement.allowed
        && !allowed.is_empty()
        && allowed.len() < report.cores.len()
    {
        return Where::Only(allowed.clone());
    }
    let checks: u32 = thread.seen_on.iter().map(|(_, count)| count).sum();
    if let Some(&(cpu, count)) = thread.seen_on.first() {
        return if count * 2 > checks {
            Where::Mostly {
                cpu,
                checks: count,
                of: checks,
            }
        } else {
            Where::Varies
        };
    }
    match thread.placement.ideal {
        Some(ideal)
            if thread.percent >= WHOLE_CORE
                && report
                    .cores
                    .get(ideal as usize)
                    .is_some_and(|core| core.busy >= FULL_CORE) =>
        {
            Where::Prefers(ideal)
        }
        _ => Where::Unknown,
    }
}

/// Strength of the evidence linking a thread to a saturated processor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    /// Restricted to this processor or observed here in most samples.
    Measured,
    /// Allowed on this processor and a few others, or preferred here by Windows.
    Possible,
}

/// Determines how strongly `place` links a thread to processor `index`.
pub fn cause(place: &Where, index: usize) -> Option<Cause> {
    let here = |cpu: &u32| *cpu as usize == index;
    match place {
        Where::Only(cpus) if cpus.len() == 1 && cpus.iter().any(here) => Some(Cause::Measured),
        Where::Only(cpus) if cpus.len() <= PINNED_AT_MOST && cpus.iter().any(here) => {
            Some(Cause::Possible)
        }
        Where::Mostly { cpu, .. } if here(cpu) => Some(Cause::Measured),
        Where::Prefers(cpu) if here(cpu) => Some(Cause::Possible),
        _ => None,
    }
}

/// Possible causes of saturation on one processor.
#[derive(Clone, Debug, PartialEq)]
pub struct FullCore {
    pub index: usize,
    pub load: CoreLoad,
    /// Indices into `Report::threads` with supporting evidence.
    pub threads: Vec<(usize, Where, Cause)>,
}

impl FullCore {
    /// Driver load counts as a measured cause. A hint alone is insufficient.
    pub fn has_measured_cause(&self) -> bool {
        self.load.interrupts >= DRIVER_SHARE
            || self
                .threads
                .iter()
                .any(|(_, _, cause)| *cause == Cause::Measured)
    }
}

pub fn full_cores(report: &Report) -> Vec<FullCore> {
    let places: Vec<Where> = report
        .threads
        .iter()
        .map(|thread| place(report, thread))
        .collect();
    report
        .cores
        .iter()
        .enumerate()
        .filter(|(_, core)| core.busy >= FULL_CORE)
        .map(|(index, core)| FullCore {
            index,
            load: core.clone(),
            threads: places
                .iter()
                .enumerate()
                .filter_map(|(thread, place)| {
                    cause(place, index).map(|cause| (thread, place.clone(), cause))
                })
                .collect(),
        })
        .collect()
}

/// Counts threads using nearly one processor without a confirmed link to a saturated processor.
pub fn unplaced_whole_core_threads(report: &Report, full: &[FullCore]) -> usize {
    report
        .threads
        .iter()
        .enumerate()
        .filter(|(index, thread)| {
            thread.percent >= WHOLE_CORE
                && !full.iter().any(|core| {
                    core.threads
                        .iter()
                        .any(|(placed, _, cause)| placed == index && *cause == Cause::Measured)
                })
        })
        .count()
}

pub fn whole_core_threads(report: &Report) -> usize {
    report
        .threads
        .iter()
        .filter(|thread| thread.percent >= WHOLE_CORE)
        .count()
}

/// Identifies a thread throughout sampling by process and thread ID.
type ThreadId = (ProcKey, u32);

/// Processor observations during sampling, where available from the OS.
#[derive(Default)]
struct Seen {
    previous: HashMap<ThreadId, u64>,
    on: HashMap<ThreadId, HashMap<u32, u32>>,
}

impl Seen {
    fn new(first: &CpuDetail) -> Self {
        Self {
            previous: times(first),
            on: HashMap::new(),
        }
    }

    /// Count a processor only if the thread used CPU time since the last sample.
    fn observe(&mut self, detail: &CpuDetail) {
        for thread in &detail.threads {
            let id = (thread.process, thread.tid);
            let ran = self
                .previous
                .get(&id)
                .is_none_or(|&before| thread.cpu_ns > before);
            if ran && let Some(cpu) = thread.last_cpu {
                *self.on.entry(id).or_default().entry(cpu).or_default() += 1;
            }
        }
        self.previous = times(detail);
    }
}

fn times(detail: &CpuDetail) -> HashMap<ThreadId, u64> {
    detail
        .threads
        .iter()
        .map(|thread| ((thread.process, thread.tid), thread.cpu_ns))
        .collect()
}

fn evaluate(first: &CpuDetail, last: &CpuDetail, seconds: f32, seen: &Seen) -> Report {
    let percent = |part: u64, whole: u64| {
        if whole == 0 {
            0.0
        } else {
            (part as f64 / whole as f64 * 100.0) as f32
        }
    };
    let cores = last
        .cores
        .iter()
        .zip(&first.cores)
        .map(|(after, before)| {
            let total = after.total_ns.saturating_sub(before.total_ns);
            CoreLoad {
                busy: percent(after.busy_ns.saturating_sub(before.busy_ns), total),
                interrupts: percent(
                    after.interrupt_ns.saturating_sub(before.interrupt_ns),
                    total,
                ),
            }
        })
        .collect();
    let before = times(first);
    let span_ns = (f64::from(seconds) * 1e9).max(1.0) as u64;
    let mut used_ns: u64 = 0;
    let mut threads: Vec<HotThread> = last
        .threads
        .iter()
        .map(|thread| {
            let id = (thread.process, thread.tid);
            // All CPU time of a thread started during sampling falls inside the interval.
            let used = thread
                .cpu_ns
                .saturating_sub(before.get(&id).copied().unwrap_or(0));
            used_ns = used_ns.saturating_add(used);
            let mut seen_on: Vec<(u32, u32)> = seen
                .on
                .get(&id)
                .map(|on| on.iter().map(|(&cpu, &count)| (cpu, count)).collect())
                .unwrap_or_default();
            seen_on.sort_by(|left, right| right.1.cmp(&left.1).then(left.0.cmp(&right.0)));
            HotThread {
                process: thread.process,
                process_name: thread.process_name.clone(),
                tid: thread.tid,
                percent: percent(used, span_ns),
                seen_on,
                placement: ThreadPlacement::default(),
            }
        })
        .filter(|thread| thread.percent >= MIN_THREAD)
        .collect();
    threads.sort_by(|left, right| right.percent.total_cmp(&left.percent));
    let threads_total = percent(used_ns, span_ns) / last.cores.len().max(1) as f32;
    Report {
        seconds,
        finished_ms: 0,
        cores,
        threads,
        threads_total,
        own_cpu_ms: None,
    }
}

/// Samples on a worker thread. Returns `None` on cancellation.
fn measure(cancel: &AtomicBool) -> Option<Result<Report, String>> {
    let own_before = cpu_detail::own_thread_cpu_ns();
    let mut reader = cpu_detail::Reader::new();
    let first = match reader.read() {
        Ok(detail) => detail,
        Err(error) => return Some(Err(error)),
    };
    let started = Instant::now();
    let mut seen = Seen::new(&first);
    let mut last = None;
    let mut seconds = 0.0;
    for step in 1..=STEPS {
        let due = started + STEP * step;
        loop {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let now = Instant::now();
            if now >= due {
                break;
            }
            std::thread::sleep(POLL.min(due - now));
        }
        let detail = match reader.read() {
            Ok(detail) => detail,
            Err(error) => return Some(Err(error)),
        };
        seconds = started.elapsed().as_secs_f32();
        seen.observe(&detail);
        last = Some(detail);
    }
    let last = last?;
    let mut report = evaluate(&first, &last, seconds, &seen);
    for thread in &mut report.threads {
        thread.placement = cpu_detail::placement(thread.process.pid, thread.tid);
    }
    report.finished_ms = mon_runtime::now_ms();
    report.own_cpu_ms = own_before
        .zip(cpu_detail::own_thread_cpu_ns())
        .map(|(before, after)| after.saturating_sub(before) as f32 / 1e6);
    Some(Ok(report))
}

/// An ancestor as recorded by the collector.
#[derive(Clone, Debug, PartialEq)]
pub struct Starter {
    pub key: ProcKey,
    pub name: String,
    pub command: Option<String>,
    /// Found through the agent session. The programs in between are unknown.
    pub by_session: bool,
}

/// Process ancestry from the active capture, matched by PID and start time. Never infer missing
/// links from a name or PID alone. The chain is the one the process details show.
#[derive(Clone, Debug, PartialEq)]
pub struct Origin {
    pub command: Option<String>,
    pub directory: Option<String>,
    /// Ancestors, immediate parent first.
    pub chain: Vec<Starter>,
    /// PID of the parent missing from the catalog at the end of the chain.
    pub unknown_parent: Option<u32>,
    /// Process list row containing this process.
    pub belongs_to: Option<String>,
    /// Unix start time on platforms with wall-clock timestamps (Windows).
    pub started_ms: Option<u64>,
}

/// Limit the depth of the ancestor chain. External sources can report very long ones.
pub(crate) const MAX_CHAIN: usize = 16;
/// Number of ancestors to show individually. Count the rest.
const SHOWN_STARTERS: usize = 6;

pub fn origin_of(key: ProcKey, catalog: &Catalog) -> Option<Origin> {
    let meta = catalog.get(&key)?;
    let chain: Vec<Starter> = catalog
        .start_chain(&key)
        .take(MAX_CHAIN)
        .filter_map(|starter| {
            let meta = catalog.get(&starter.key)?;
            Some(Starter {
                key: starter.key,
                name: meta.name.clone(),
                command: meta.command.clone(),
                by_session: starter.by_session,
            })
        })
        .collect();
    // Keep an unknown parent's PID for reference only.
    let unknown_parent = chain
        .last()
        .map_or(Some(meta), |top| catalog.get(&top.key))
        .filter(|top| top.parent.is_none_or(|parent| !catalog.contains(&parent)))
        .map(|top| top.parent_pid)
        .filter(|pid| *pid != 0);
    let belongs_to = owner_of(key, catalog).map(|owner| match owner.kind {
        NodeKind::Agent => {
            agent_project(owner.key, catalog).map_or(owner.label, |(_, label)| label)
        }
        _ => owner.label,
    });
    let started_ms = (catalog.platform() == Platform::Windows)
        .then(|| (key.start_time / 10_000).checked_sub(crate::details::FILETIME_UNIX_OFFSET_MS))
        .flatten()
        .filter(|ms| *ms > 0);
    Some(Origin {
        command: meta.command.clone(),
        directory: meta.directory.clone(),
        chain,
        unknown_parent,
        belongs_to,
        started_ms,
    })
}

/// Current state of the sampled process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Now {
    Running,
    Ended,
    /// The process exited and another process now has its PID.
    Reused,
}

fn contains(nodes: &[Node], test: &impl Fn(&ProcKey) -> bool) -> bool {
    nodes
        .iter()
        .any(|node| node.members.iter().any(test) || contains(&node.children, test))
}

pub fn now(key: ProcKey, live: &[Node]) -> Now {
    if contains(live, &|member| *member == key) {
        Now::Running
    } else if contains(live, &|member| member.pid == key.pid) {
        Now::Reused
    } else {
        Now::Ended
    }
}

/// Finds the deepest row containing this exact process, falling back to its group.
pub fn process_node(nodes: &[Node], key: ProcKey) -> Option<&Node> {
    nodes.iter().find_map(|node| {
        node.members
            .contains(&key)
            .then(|| process_node(&node.children, key).unwrap_or(node))
    })
}

/// Measurement result with the origins of the sampled processes.
pub struct Finished {
    pub report: Report,
    origins: HashMap<ProcKey, Origin>,
    /// Data generation the origins were read from.
    read: Option<u64>,
    /// Selected thread table row.
    pub selected: usize,
}

impl Finished {
    pub fn new(report: Report) -> Self {
        Self {
            report,
            origins: HashMap::new(),
            read: None,
            selected: 0,
        }
    }

    pub fn origin(&self, key: &ProcKey) -> Option<&Origin> {
        self.origins.get(key)
    }

    /// Reads the origins from new data. A process may enter the catalog one tick late, and its
    /// agent can be found later still. Processes no longer in the catalog keep what was known.
    /// Matching both PID and start time makes retries safe.
    pub fn read_origins(&mut self, catalog: &Catalog, generation: u64) {
        if self.read.replace(generation) == Some(generation) {
            return;
        }
        let keys: HashSet<ProcKey> = self
            .report
            .threads
            .iter()
            .map(|thread| thread.process)
            .collect();
        for key in keys {
            if let Some(origin) = origin_of(key, catalog) {
                self.origins.insert(key, origin);
            }
        }
    }
}

pub struct Running {
    started: Instant,
    cancel: Arc<AtomicBool>,
    result: Receiver<Result<Report, String>>,
}

impl Drop for Running {
    /// Dropping the measurement stops it on cancellation, restart or close.
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

#[derive(Default)]
pub enum State {
    #[default]
    Idle,
    Running(Running),
    Done(Box<Finished>),
    Failed(String),
}

impl State {
    pub fn start(&mut self, context: &egui::Context) {
        let cancel = Arc::new(AtomicBool::new(false));
        let (sender, result) = channel();
        let flag = Arc::clone(&cancel);
        let context = context.clone();
        let spawned = std::thread::Builder::new()
            .name("load-analysis".into())
            .spawn(move || {
                if let Some(report) = measure(&flag) {
                    let _ = sender.send(report);
                    context.request_repaint();
                }
            });
        *self = match spawned {
            Ok(_) => Self::Running(Running {
                started: Instant::now(),
                cancel,
                result,
            }),
            Err(error) => Self::Failed(error.to_string()),
        };
    }

    pub fn is_running(&self) -> bool {
        matches!(self, Self::Running(_))
    }

    /// Start time of the active measurement. Tests use it to detect a second start.
    #[cfg(test)]
    pub fn started(&self) -> Option<Instant> {
        match self {
            Self::Running(running) => Some(running.started),
            _ => None,
        }
    }

    /// Whole seconds elapsed during sampling.
    pub fn progress(&self) -> Option<u32> {
        match self {
            Self::Running(running) => {
                Some((running.started.elapsed().as_secs_f32().floor() as u32).min(STEPS))
            }
            _ => None,
        }
    }

    /// Cancels active sampling and discards the result.
    pub fn close(&mut self) {
        *self = Self::Idle;
    }

    /// Collects a ready result. Returns `true` if sampling just finished.
    pub fn poll(&mut self) -> bool {
        let Self::Running(running) = self else {
            return false;
        };
        match running.result.try_recv() {
            Ok(Ok(report)) => *self = Self::Done(Box::new(Finished::new(report))),
            Ok(Err(error)) => *self = Self::Failed(error),
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => *self = Self::Failed(t("Measurement ended").into()),
        }
        true
    }
}

/// Returns the reason sampling is unavailable, if any. Analysis can only sample the local machine
/// while it is selected.
pub fn unavailable(app: &App) -> Option<&'static str> {
    if app.demo {
        Some("Not available with sample data")
    } else if !app.shows_local() {
        Some("Only for live data of this computer")
    } else {
        None
    }
}

/// Collect the result and save process origins while they are still in the catalog. Runs every
/// tick, even when this page is hidden.
pub fn update(app: &mut App) -> bool {
    let ended = app.load_analysis.poll();
    let mut state = std::mem::take(&mut app.load_analysis);
    if let State::Done(finished) = &mut state {
        // Use the local catalog even while displaying another machine.
        let data = app.local_data();
        finished.read_origins(&data.catalog, data.generation);
    }
    app.load_analysis = state;
    ended
}

fn cpu_label(index: u32) -> String {
    format!("CPU {:02}", index + 1)
}

fn cpu_list(cpus: &[u32]) -> String {
    cpus.iter()
        .map(|&cpu| cpu_label(cpu))
        .collect::<Vec<_>>()
        .join(", ")
}

fn where_text(place: &Where) -> String {
    match place {
        Where::Only(cpus) => tf("only {}", &[&cpu_list(cpus)]),
        Where::Mostly { cpu, checks, of } => tf(
            "{} ({} of {} checks)",
            &[&cpu_label(*cpu), &checks.to_string(), &of.to_string()],
        ),
        Where::Varies => t("changing").into(),
        Where::Prefers(cpu) => tf("probably {} (hint)", &[&cpu_label(*cpu)]),
        Where::Unknown => t("not visible").into(),
    }
}

fn thread_text(thread: &HotThread) -> String {
    match &thread.placement.name {
        Some(name) => format!("{} · {name}", thread.tid),
        None => thread.tid.to_string(),
    }
}

fn process_name(name: &str) -> &str {
    if name.is_empty() { "?" } else { name }
}

fn process_text(thread: &HotThread) -> String {
    format!(
        "{} ({})",
        process_name(&thread.process_name),
        thread.process.pid
    )
}

/// Summarizes measured causes and labels hints as possibilities.
fn summary(report: &Report, full: &[FullCore]) -> Vec<&'static str> {
    let whole = whole_core_threads(report);
    let measured = full.iter().filter(|core| core.has_measured_cause()).count();
    let mut sentences = vec![if full.is_empty() {
        if whole == 0 {
            "No logical processor was close to full load during the measurement."
        } else {
            "No logical processor stayed full, although single threads each used about a whole one."
        }
    } else if measured == full.len() {
        "A measured cause is shown for every full logical processor."
    } else if measured > 0 {
        "A measured cause is shown for some of the full logical processors; for the others only possible causes are known."
    } else if whole > 0 {
        "Which thread keeps the full logical processors busy is not measurable. Possible causes are the threads below that use about a whole processor."
    } else {
        "No single cause of the full logical processors is measurable. Possible are several threads together, threads that ended during the measurement, or drivers."
    }];
    if whole > 0 {
        sentences.push(
            "A thread runs on only one processor at a time, so a thread working without pause can keep one processor busy.",
        );
    }
    sentences
}

#[cfg(windows)]
const LIMITS: &str = "Windows does not report on which processor a thread runs. Measured are the times of each thread and processor and fixed processor assignments; a preferred processor is only a hint. Nothing keeps measuring after the analysis.";
#[cfg(not(windows))]
const LIMITS: &str = "Measured are the times of each thread and processor and where a thread ran at each check. Between checks it can change processors. Nothing keeps measuring after the analysis.";

const ABOUT: &str = "Measures for 5 s which threads keep the logical processors busy and where their processes come from. Nothing keeps running afterwards.";

/// Defers click actions until rendering finishes.
enum Action {
    Start,
    Cancel,
    Select(usize),
    Details(ProcKey),
    /// Show the agent this process works for.
    Agent(ProcKey),
    Copied,
}

/// Opens Analysis on request and starts sampling unless a measurement is already running.
pub fn start(app: &mut App, context: &egui::Context) {
    if unavailable(app).is_none() && !app.load_analysis.is_running() {
        app.load_analysis.start(context);
    }
    app.open(Page::Analysis);
}

/// Renders the Analysis page.
pub fn show(app: &mut App, ui: &mut egui::Ui) {
    update(app);
    let blocked = unavailable(app);
    let mut action = None;
    let selected = match &app.load_analysis {
        State::Done(finished) => finished
            .report
            .threads
            .get(finished.selected)
            .map(|thread| thread.process),
        _ => None,
    };
    let work = selected
        .filter(|_| app.shows_local())
        .and_then(|key| crate::agents::work_of(app, key));
    header(app, ui, blocked, &mut action);
    ui.add_space(10.0);
    egui::ScrollArea::vertical()
        .id_salt("analysis")
        .auto_shrink([false, false])
        .show(ui, |ui| match &app.load_analysis {
            State::Idle => intro(ui, blocked, &mut action),
            State::Running(running) => measuring(ui, running),
            State::Failed(error) => {
                card(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(icon::WARNING)
                                .font(icons(15.0))
                                .color(colors(ui.ctx()).warning),
                        );
                        ui.label(
                            RichText::new(tf("Measurement failed: {}", &[error]))
                                .font(regular(13.0))
                                .color(colors(ui.ctx()).warning),
                        );
                    });
                });
            }
            State::Done(finished) => {
                let local = app.local_data();
                let storm = storm_during(&finished.report, &local.frames, &local.catalog);
                result(
                    ui,
                    finished,
                    storm.as_ref(),
                    &local.tree,
                    work.as_ref(),
                    &mut action,
                );
            }
        });
    match action {
        Some(Action::Start) => start(app, ui.ctx()),
        Some(Action::Cancel) => app.load_analysis.close(),
        Some(Action::Select(index)) => {
            if let State::Done(finished) = &mut app.load_analysis {
                finished.selected = index;
            }
        }
        Some(Action::Details(key)) => {
            let node = app
                .shows_local()
                .then(|| process_node(&app.data.tree, key))
                .flatten()
                .map(|node| app.data.pick(node));
            if let Some(node) = node {
                app.select(node);
            }
        }
        Some(Action::Agent(key)) => crate::agents::open(app, key),
        Some(Action::Copied) => app.set_status(t("Copied").to_string(), true),
        None => {}
    }
}

/// Action requested from the CPU page.
enum Entry {
    Measure,
    Open,
}

/// Entry point at the top of the CPU page. Open an existing result or start a measurement and show
/// Analysis.
pub fn cpu_entry(app: &mut App, ui: &mut egui::Ui) {
    let blocked = unavailable(app);
    let (state, has_result) = match &app.load_analysis {
        State::Idle => (
            t("Measures for 5 s on request, then stops.").to_string(),
            false,
        ),
        State::Running(_) => (
            tf(
                "Measuring … {} of {} s",
                &[
                    &app.load_analysis.progress().unwrap_or(0).to_string(),
                    &STEPS.to_string(),
                ],
            ),
            true,
        ),
        State::Done(finished) => (
            tf(
                "Last result from {}",
                &[&clock(finished.report.finished_ms)],
            ),
            true,
        ),
        State::Failed(_) => (t("The last measurement failed.").to_string(), true),
    };
    let running = app.load_analysis.is_running();
    let mut chosen = None;
    egui::Frame::new()
        .fill(colors(ui.ctx()).raised)
        .corner_radius(8)
        .inner_margin(egui::Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(icon::SEARCH)
                        .font(icons(14.0))
                        .color(colors(ui.ctx()).cpu),
                );
                ui.label(RichText::new(t("What is causing the load?")).font(semibold(13.5)));
                ui.label(
                    RichText::new(state)
                        .font(regular(12.5))
                        .color(colors(ui.ctx()).ink_soft),
                );
                ui.add_space(8.0);
                if !running {
                    let button = ui.add_enabled_ui(blocked.is_none(), |ui| {
                        kit::icon_button(ui, icon::SEARCH, "Analyze now", "")
                    });
                    if let Some(reason) = blocked {
                        button.response.on_disabled_hover_text(t(reason));
                    } else if button.inner.clicked() {
                        chosen = Some(Entry::Measure);
                    }
                }
                if has_result
                    && kit::icon_button(ui, icon::COLLAPSED, "Open analysis", "").clicked()
                {
                    chosen = Some(Entry::Open);
                }
            });
        });
    match chosen {
        Some(Entry::Measure) => start(app, ui.ctx()),
        Some(Entry::Open) => app.open(Page::Analysis),
        None => {}
    }
}

fn header(app: &App, ui: &mut egui::Ui, blocked: Option<&str>, action: &mut Option<Action>) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(icon::SEARCH)
                .font(icons(16.0))
                .color(colors(ui.ctx()).ink_soft),
        );
        ui.label(RichText::new(t("Analysis")).font(semibold(18.0)));
        ui.add_space(6.0);
        ui.label(
            RichText::new(t("What is causing the load?"))
                .font(regular(12.5))
                .color(colors(ui.ctx()).ink_faint),
        );
        ui.with_layout(
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| match &app.load_analysis {
                State::Running(_) => {
                    if kit::icon_button(ui, icon::STOP, "Cancel", "Stop measuring now").clicked() {
                        *action = Some(Action::Cancel);
                    }
                }
                State::Done(_) | State::Failed(_) => {
                    let button = ui.add_enabled_ui(blocked.is_none(), |ui| {
                        kit::icon_button(ui, icon::REFRESH, "Measure again", "")
                    });
                    if let Some(reason) = blocked {
                        button.response.on_disabled_hover_text(t(reason));
                        ui.label(
                            RichText::new(t(reason))
                                .font(regular(12.0))
                                .color(colors(ui.ctx()).ink_faint),
                        );
                    } else if button.inner.clicked() {
                        *action = Some(Action::Start);
                    }
                }
                State::Idle => {}
            },
        );
    });
}

/// Explain the measurement and results and offer a start button before the first run.
fn intro(ui: &mut egui::Ui, blocked: Option<&str>, action: &mut Option<Action>) {
    card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(icon::SEARCH)
                    .font(icons(30.0))
                    .color(colors(ui.ctx()).cpu),
            );
            ui.add_space(8.0);
            ui.vertical(|ui| {
                ui.set_max_width(ui.available_width());
                ui.label(RichText::new(t("What is causing the load?")).font(semibold(17.0)));
                soft(ui, t(ABOUT), 13.0);
            });
        });
        ui.add_space(10.0);
        for line in [
            "Busy logical processors and the threads that keep them busy",
            "For each busy process: who started it, its command line and working directory, as far as the capture knows",
            "What stays unexplained, marked as a hint or as not measurable",
        ] {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(icon::CHECK)
                        .font(icons(11.0))
                        .color(colors(ui.ctx()).ink_faint),
                );
                soft(ui, t(line), 12.5);
            });
        }
        ui.add_space(12.0);
        ui.horizontal_wrapped(|ui| {
            let button = ui.add_enabled_ui(blocked.is_none(), |ui| {
                kit::icon_button(ui, icon::SEARCH, "Analyze now", "")
            });
            if let Some(reason) = blocked {
                ui.label(
                    RichText::new(t(reason))
                        .font(regular(12.0))
                        .color(colors(ui.ctx()).ink_faint),
                );
            } else if button.inner.clicked() {
                *action = Some(Action::Start);
            }
        });
    });
}

fn measuring(ui: &mut egui::Ui, running: &Running) {
    let elapsed = running.started.elapsed().as_secs_f32();
    let total = (STEP * STEPS).as_secs_f32();
    card(ui, |ui| {
        ui.label(
            RichText::new(tf(
                "Measuring … {} of {} s",
                &[
                    &(elapsed.floor() as u32).min(STEPS).to_string(),
                    &STEPS.to_string(),
                ],
            ))
            .font(semibold(14.0)),
        );
        ui.add_space(8.0);
        ui.add(
            egui::ProgressBar::new((elapsed / total).clamp(0.0, 1.0))
                .fill(colors(ui.ctx()).cpu)
                .desired_height(6.0)
                .desired_width(ui.available_width()),
        );
        ui.add_space(8.0);
        soft(
            ui,
            t(
                "Other pages stay usable meanwhile; the result appears here. Cancel stops the measurement at once.",
            ),
            12.5,
        );
    });
    ui.ctx().request_repaint_after(Duration::from_millis(200));
}

/// Summarizes CPU accounting and any process storm during sampling.
fn balance_text(balance: &Balance, storm: Option<&Storm>) -> String {
    let percent = |value: f32| decimal(value, 0);
    let mut text = tf(
        "All logical processors together were {} % busy: {} % in threads still running at the end, {} % in drivers. {} % no running thread explains: time of threads and processes that ended during the measurement, and measurement deviation.",
        &[
            &percent(balance.busy),
            &percent(balance.threads),
            &percent(balance.drivers),
            &percent(balance.unattributed),
        ],
    );
    if let Some(storm) = storm {
        text.push(' ');
        text.push_str(&tf(
            "At the same time the capture counted about {} process starts per second.",
            &[&percent(storm.starts_per_s)],
        ));
        text.push(' ');
        text.push_str(&match &storm.starter {
            Some((starter, count)) => tf(
                "Of the {} starts it saw as processes, {} came from {}, more than from any other known starter.",
                &[&storm.seen.to_string(), &count.to_string(), starter],
            ),
            None if storm.seen > 0 => tf(
                "For the {} starts it saw as processes, the starter is not known.",
                &[&storm.seen.to_string()],
            ),
            None => t("It saw none of them as a process, so the starter is not known.").to_string(),
        });
        text.push(' ');
        text.push_str(t(
            "Short-lived processes are a possible source of the time not explained; that is a hint, not a measurement.",
        ));
    }
    text
}

/// Draws a single CPU time breakdown bar with a legend.
fn balance_bar(ui: &mut egui::Ui, balance: &Balance, finished_ms: u64) {
    let palette = colors(ui.ctx());
    let parts = [
        ("Threads", balance.threads, palette.cpu),
        ("Drivers", balance.drivers, palette.memory),
        ("Not attributed", balance.unattributed, palette.warning),
        ("Idle", (100.0 - balance.busy).max(0.0), palette.line),
    ]
    .map(|(name, value, color)| Share::new(t(name), value, color));
    kit::share_bar(
        ui,
        t("Where the processor time went"),
        format!("{} · {}", t("This computer"), clock(finished_ms)),
        &parts,
    );
}

fn result(
    ui: &mut egui::Ui,
    finished: &Finished,
    storm: Option<&Storm>,
    live: &[Node],
    work: Option<&(String, Option<String>)>,
    action: &mut Option<Action>,
) {
    let report = &finished.report;
    let full = full_cores(report);
    let whole = whole_core_threads(report);
    let unplaced = unplaced_whole_core_threads(report, &full);
    let balance = balance(report);
    let ago = mon_runtime::now_ms().saturating_sub(report.finished_ms) / 1000;
    ui.label(
        RichText::new(tf(
            "Measured for {} s until {} ({} ago)",
            &[
                &decimal(report.seconds, 1),
                &clock(report.finished_ms),
                &crate::theme::duration(ago),
            ],
        ))
        .font(regular(12.5))
        .color(colors(ui.ctx()).ink_soft),
    );
    ui.add_space(6.0);
    kit::stat_row(
        ui,
        &[
            Stat::warn(
                "Full logical processors",
                tf(
                    "{} of {}",
                    &[&full.len().to_string(), &report.cores.len().to_string()],
                ),
                !full.is_empty(),
            ),
            Stat::warn(
                "Threads with a whole processor",
                whole.to_string(),
                whole > 0,
            ),
            Stat::warn(
                "Not attributed",
                format!("{} %", decimal(balance.unattributed, 0)),
                balance.unattributed >= UNATTRIBUTED_SHARE,
            ),
            Stat::new(
                "Cost of the analysis",
                report
                    .own_cpu_ms
                    .map_or_else(|| "–".into(), |ms| tf("{} ms CPU", &[&decimal(ms, 0)])),
            ),
        ],
    );
    ui.add_space(14.0);
    kit::section_title(ui, "Result");
    ui.add_space(2.0);
    let sentences: Vec<&str> = summary(report, &full).into_iter().map(t).collect();
    ui.add(egui::Label::new(RichText::new(sentences.join(" ")).font(regular(13.0))).wrap());
    ui.add_space(10.0);
    kit::section_title(ui, "Where the processor time went");
    ui.add_space(4.0);
    balance_bar(ui, &balance, report.finished_ms);
    ui.add_space(2.0);
    soft(ui, &balance_text(&balance, storm), 12.5);
    if !full.is_empty() {
        ui.add_space(14.0);
        kit::section_title(ui, "Full logical processors");
        ui.add_space(2.0);
        for core in &full {
            full_core(ui, report, core, unplaced > 0);
        }
    }
    ui.add_space(14.0);
    kit::section_title(ui, "Busiest threads");
    if report.threads.is_empty() {
        soft(
            ui,
            t("No thread used 5 % of a logical processor or more."),
            12.5,
        );
    } else {
        faint(ui, t("Choose a process to see where it comes from."));
        ui.add_space(4.0);
        thread_table(ui, finished, action);
        let selected = finished.selected.min(report.threads.len() - 1);
        let thread = &report.threads[selected];
        ui.add_space(10.0);
        origin_card(
            ui,
            thread,
            finished.origin(&thread.process),
            work,
            now(thread.process, live),
            report.finished_ms,
            action,
        );
    }
    ui.add_space(10.0);
    faint(ui, t(LIMITS));
}

/// `unplaced` indicates threads using an entire processor whose placement is unknown.
fn full_core(ui: &mut egui::Ui, report: &Report, core: &FullCore, unplaced: bool) {
    let soft = colors(ui.ctx()).ink_soft;
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(cpu_label(core.index as u32)).font(semibold(12.5)));
        ui.label(
            RichText::new(format!("{} %", decimal(core.load.busy, 0)))
                .font(semibold(12.5))
                .color(colors(ui.ctx()).warning),
        );
        let mut causes = Vec::new();
        for (index, place, _) in &core.threads {
            let thread = &report.threads[*index];
            let reason = match place {
                Where::Only(cpus) if cpus.len() == 1 => {
                    t("may only run here (measured)").to_string()
                }
                Where::Only(cpus) => tf(
                    "may only run on {} (measured); on which of them is not visible",
                    &[&cpu_list(cpus)],
                ),
                Where::Mostly { checks, of, .. } => tf(
                    "ran here at {} of {} checks (measured)",
                    &[&checks.to_string(), &of.to_string()],
                ),
                Where::Prefers(_) => t("Windows prefers this processor for it (hint)").into(),
                Where::Varies | Where::Unknown => String::new(),
            };
            causes.push(format!(
                "{} · {} {}: {reason}",
                process_text(thread),
                t("thread"),
                thread_text(thread)
            ));
        }
        if core.load.interrupts >= DRIVER_SHARE {
            causes.push(tf(
                "{} % for drivers (DPC and interrupts, measured); which driver needs a kernel trace",
                &[&decimal(core.load.interrupts, 0)],
            ));
        }
        if causes.is_empty() {
            causes.push(
                t(if unplaced {
                    "possibly one of the threads below with a whole processor"
                } else {
                    "no single cause measurable"
                })
                .into(),
            );
        }
        ui.label(RichText::new(causes.join(" · ")).font(regular(12.5)).color(soft));
    });
}

fn thread_table(ui: &mut egui::Ui, finished: &Finished, action: &mut Option<Action>) {
    let report = &finished.report;
    let soft = colors(ui.ctx()).ink_soft;
    let header = |ui: &mut egui::Ui, text: &str| {
        ui.label(RichText::new(t(text)).font(regular(11.5)).color(soft));
    };
    // Allow horizontal scrolling in narrow windows to keep all columns accessible.
    egui::ScrollArea::horizontal()
        .id_salt("load-analysis-threads-scroll")
        .show(ui, |ui| {
            egui::Grid::new("load-analysis-threads")
                .num_columns(5)
                .spacing([18.0, 4.0])
                .striped(true)
                .show(ui, |ui| {
                    header(ui, "Process");
                    header(ui, "Thread");
                    header(ui, "Share of one logical processor");
                    header(ui, "Processor");
                    header(ui, "Belongs to");
                    ui.end_row();
                    for (index, thread) in report.threads.iter().enumerate().take(SHOWN_THREADS) {
                        let selected = index == finished.selected;
                        let name = RichText::new(process_text(thread)).font(if selected {
                            semibold(12.5)
                        } else {
                            regular(12.5)
                        });
                        if ui.selectable_label(selected, name).clicked() {
                            *action = Some(Action::Select(index));
                        }
                        ui.label(RichText::new(thread_text(thread)).font(regular(12.5)));
                        let color = if thread.percent >= WHOLE_CORE {
                            colors(ui.ctx()).warning
                        } else {
                            colors(ui.ctx()).ink
                        };
                        ui.label(
                            RichText::new(format!("{} %", decimal(thread.percent, 0)))
                                .font(semibold(12.5))
                                .color(color),
                        );
                        ui.label(
                            RichText::new(where_text(&place(report, thread))).font(regular(12.5)),
                        );
                        match finished
                            .origin(&thread.process)
                            .and_then(|origin| origin.belongs_to.as_deref())
                        {
                            Some(owner) => ui.label(RichText::new(owner).font(regular(12.5))),
                            None => ui.label(
                                RichText::new(t("not known"))
                                    .font(regular(12.5))
                                    .color(colors(ui.ctx()).ink_faint),
                            ),
                        };
                        ui.end_row();
                    }
                });
        });
    let hidden = report.threads.len().saturating_sub(SHOWN_THREADS);
    if hidden > 0 {
        ui.label(
            RichText::new(tf(
                "{} more threads with at least 5 % are counted but not listed",
                &[&hidden.to_string()],
            ))
            .font(regular(11.5))
            .color(soft),
        );
    }
}

/// Small heading above a process origin field.
fn caption(ui: &mut egui::Ui, text: &str) {
    ui.add_space(6.0);
    ui.label(
        RichText::new(t(text))
            .font(regular(11.5))
            .color(colors(ui.ctx()).ink_faint),
    );
}

/// Origin of the selected thread's process as known at the end of sampling, with the agent and task
/// it works for right now.
fn origin_card(
    ui: &mut egui::Ui,
    thread: &HotThread,
    origin: Option<&Origin>,
    work: Option<&(String, Option<String>)>,
    now: Now,
    finished_ms: u64,
    action: &mut Option<Action>,
) {
    card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(icon::PROCESS)
                    .font(icons(15.0))
                    .color(colors(ui.ctx()).ink_soft),
            );
            ui.label(RichText::new(process_name(&thread.process_name)).font(semibold(16.0)));
            ui.label(
                RichText::new(format!("PID {}", thread.process.pid))
                    .font(regular(12.5))
                    .color(colors(ui.ctx()).ink_faint),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if now == Now::Running
                    && kit::icon_button(
                        ui,
                        icon::INFO,
                        "Show details",
                        "Opens the details of this process beside the analysis",
                    )
                    .clicked()
                {
                    *action = Some(Action::Details(thread.process));
                }
                let (text, color) = match now {
                    Now::Running => (t("Still running").to_string(), colors(ui.ctx()).good),
                    Now::Ended => (
                        t("Ended since the measurement").to_string(),
                        colors(ui.ctx()).ink_soft,
                    ),
                    Now::Reused => (
                        tf(
                            "Ended; PID {} now belongs to another process",
                            &[&thread.process.pid.to_string()],
                        ),
                        colors(ui.ctx()).warning,
                    ),
                };
                ui.label(RichText::new(text).font(regular(12.0)).color(color));
            });
        });
        let Some(origin) = origin else {
            ui.add_space(6.0);
            soft(
                ui,
                t(
                    "Origin not known: the capture has no record of this process, so it cannot say who started it.",
                ),
                12.5,
            );
            return;
        };
        if let Some(owner) = &origin.belongs_to {
            caption(ui, "Belongs to");
            ui.label(RichText::new(owner).font(semibold(13.0)));
        }
        if let Some((title, task)) = work {
            caption(ui, "Works for");
            ui.horizontal(|ui| {
                ui.label(RichText::new(title).font(semibold(13.0)));
                if kit::glyph_button(ui, icon::BOLT, "Show agent").clicked() {
                    *action = Some(Action::Agent(thread.process));
                }
            });
            if let Some(task) = task {
                soft(ui, task, 12.0);
            }
        }
        caption(ui, "Started by");
        if origin.chain.is_empty() && origin.unknown_parent.is_none() {
            soft(ui, t("No parent process"), 12.5);
        }
        for starter in origin.chain.iter().take(SHOWN_STARTERS) {
            if starter.by_session {
                faint(
                    ui,
                    t("Programs in between not known. The agent session leads on to:"),
                );
            }
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("›")
                        .font(regular(12.5))
                        .color(colors(ui.ctx()).ink_faint),
                );
                ui.label(
                    RichText::new(format!(
                        "{} ({})",
                        process_name(&starter.name),
                        starter.key.pid
                    ))
                    .font(semibold(12.5)),
                );
                if let Some(command) = &starter.command {
                    ui.add(
                        egui::Label::new(
                            RichText::new(command)
                                .font(regular(11.5))
                                .color(colors(ui.ctx()).ink_soft),
                        )
                        .truncate(),
                    )
                    .on_hover_text(command);
                }
            });
        }
        let more = origin.chain.len().saturating_sub(SHOWN_STARTERS);
        if more > 0 {
            faint(ui, &tf("… {} more above", &[&more.to_string()]));
        }
        if let Some(pid) = origin.unknown_parent {
            faint(
                ui,
                &tf(
                    "Above that: PID {}, not known to the capture (ended or never seen)",
                    &[&pid.to_string()],
                ),
            );
        }
        if let Some(command) = &origin.command {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(t("Command line"))
                        .font(regular(11.5))
                        .color(colors(ui.ctx()).ink_faint),
                );
                if kit::glyph_button(ui, icon::COPY, "Copy").clicked() {
                    ui.ctx().copy_text(command.clone());
                    *action = Some(Action::Copied);
                }
            });
            soft(ui, command, 12.0);
        }
        if let Some(directory) = &origin.directory {
            caption(ui, "Working directory");
            soft(ui, directory, 12.0);
        }
        if let Some(started) = origin.started_ms {
            caption(ui, "Started");
            ui.label(
                RichText::new(tf(
                    "{} before the measurement ended",
                    &[&crate::theme::duration(
                        finished_ms.saturating_sub(started) / 1000,
                    )],
                ))
                .font(regular(12.5)),
            );
        }
        ui.add_space(8.0);
        faint(
            ui,
            t(
                "Recorded for exactly this process (PID and start time). The start chain shows which processes started it; it does not prove which of them caused its load.",
            ),
        );
    });
}

#[cfg(test)]
mod tests {
    use mon_model::cpu_detail::{CoreTimes, ThreadTimes};

    use super::*;

    const SECOND: u64 = 1_000_000_000;

    fn core(busy: u64, interrupts: u64) -> CoreTimes {
        CoreTimes {
            total_ns: SECOND,
            busy_ns: busy,
            interrupt_ns: interrupts,
        }
    }

    fn thread(pid: u32, tid: u32, cpu_ns: u64, last_cpu: Option<u32>) -> ThreadTimes {
        ThreadTimes {
            process: ProcKey { pid, start_time: 7 },
            process_name: format!("app{pid}.exe"),
            tid,
            cpu_ns,
            last_cpu,
        }
    }

    /// One thread saturates CPU 3, drivers use 40% of CPU 1 and the rest are idle.
    fn measured() -> Report {
        let first = CpuDetail {
            cores: vec![CoreTimes::default(); 4],
            threads: vec![thread(10, 100, 0, None), thread(20, 200, 0, None)],
        };
        let last = CpuDetail {
            cores: vec![
                core(SECOND / 10, 0),
                core(SECOND / 2, SECOND * 2 / 5),
                core(0, 0),
                core(SECOND * 99 / 100, 0),
            ],
            threads: vec![
                thread(10, 100, SECOND * 98 / 100, None),
                thread(20, 200, SECOND / 50, None),
                thread(30, 300, SECOND / 10, None),
            ],
        };
        evaluate(&first, &last, 1.0, &Seen::new(&first))
    }

    #[test]
    fn shares_are_per_logical_processor_and_small_threads_are_left_out() {
        let report = measured();
        assert_eq!(report.cores.len(), 4);
        assert!((report.cores[3].busy - 99.0).abs() < 0.01);
        assert!((report.cores[1].interrupts - 40.0).abs() < 0.01);
        let shown: Vec<(u32, u32)> = report
            .threads
            .iter()
            .map(|thread| (thread.tid, thread.percent.round() as u32))
            .collect();
        // Thread 300 started during sampling. Thread 200 used only 2%.
        assert_eq!(shown, vec![(100, 98), (300, 10)]);
        assert_eq!(whole_core_threads(&report), 1);
    }

    #[test]
    fn a_full_processor_is_explained_only_by_what_is_measured_or_marked_as_hint() {
        let mut report = measured();
        let full = full_cores(&report);
        assert_eq!(full.len(), 1);
        assert_eq!(full[0].index, 3);
        assert!(
            full[0].threads.is_empty(),
            "Gesamtprozente allein ordnen nichts zu"
        );
        assert_eq!(place(&report, &report.threads[0]), Where::Unknown);

        report.threads[0].placement.ideal = Some(3);
        assert_eq!(place(&report, &report.threads[0]), Where::Prefers(3));
        // A preferred processor is a clue only when saturated.
        report.threads[0].placement.ideal = Some(2);
        assert_eq!(place(&report, &report.threads[0]), Where::Unknown);

        report.threads[0].placement.allowed = Some(vec![3]);
        assert_eq!(place(&report, &report.threads[0]), Where::Only(vec![3]));
        assert_eq!(
            full_cores(&report)[0].threads,
            vec![(0, Where::Only(vec![3]), Cause::Measured)]
        );
        assert_eq!(
            unplaced_whole_core_threads(&report, &full_cores(&report)),
            0
        );
        // Allowing all processors leaves placement unrestricted.
        report.threads[0].placement.allowed = Some(vec![0, 1, 2, 3]);
        assert_eq!(place(&report, &report.threads[0]), Where::Unknown);
    }

    #[test]
    fn unknown_placement_and_hints_name_only_possible_causes() {
        let mut report = measured();
        let full = full_cores(&report);
        assert!(!full[0].has_measured_cause());
        let unknown = summary(&report, &full);
        assert!(unknown[0].starts_with("Which thread keeps"), "{unknown:?}");

        // A hint identifies only a possible cause.
        report.threads[0].placement.ideal = Some(3);
        let full = full_cores(&report);
        assert_eq!(
            full[0].threads,
            vec![(0, Where::Prefers(3), Cause::Possible)]
        );
        assert!(!full[0].has_measured_cause());
        assert_eq!(summary(&report, &full), unknown);
        assert_eq!(unplaced_whole_core_threads(&report, &full), 1);

        // Without a thread using a full processor, the cause remains unknown.
        report.threads[0].percent = 50.0;
        let open = summary(&report, &full_cores(&report));
        assert_eq!(open.len(), 1);
        assert!(open[0].starts_with("No single cause"), "{open:?}");

        report.threads[0].percent = 98.0;
        report.threads[0].placement.allowed = Some(vec![3]);
        let full = full_cores(&report);
        assert!(full[0].has_measured_cause());
        assert!(summary(&report, &full)[0].starts_with("A measured cause is shown for every"));
    }

    #[test]
    fn two_allowed_processors_are_only_a_possible_cause_of_each() {
        let mut report = measured();
        report.cores[2].busy = 99.0;
        report.threads[0].placement.allowed = Some(vec![2, 3]);
        let full = full_cores(&report);
        assert_eq!(full.len(), 2);
        for core in &full {
            assert_eq!(
                core.threads,
                vec![(0, Where::Only(vec![2, 3]), Cause::Possible)]
            );
            assert!(!core.has_measured_cause());
        }
        assert_eq!(unplaced_whole_core_threads(&report, &full), 1);
    }

    #[test]
    fn balance_counts_every_running_thread_and_leaves_the_rest_open() {
        let report = measured();
        let balance = balance(&report);
        // Average load is (10 + 50 + 0 + 99) / 4, including 40 / 4 for drivers.
        assert!((balance.busy - 39.75).abs() < 0.01, "{balance:?}");
        assert!((balance.drivers - 10.0).abs() < 0.01, "{balance:?}");
        // Include thread 200's 2% even though the table omits it, giving (98 + 2 + 10) / 4.
        assert!((balance.threads - 27.5).abs() < 0.01, "{balance:?}");
        assert!((balance.unattributed - 2.25).abs() < 0.01, "{balance:?}");
    }

    #[test]
    fn time_of_an_ended_thread_is_not_attributed_to_anyone() {
        let first = CpuDetail {
            cores: vec![CoreTimes::default(); 2],
            threads: vec![thread(10, 100, 0, None), thread(20, 200, 0, None)],
        };
        // Thread 200 ran for one second and exited before the last sample.
        let last = CpuDetail {
            cores: vec![core(SECOND, 0); 2],
            threads: vec![thread(10, 100, SECOND, None)],
        };
        let report = evaluate(&first, &last, 1.0, &Seen::new(&first));
        let balance = balance(&report);
        assert!((balance.threads - 50.0).abs() < 0.01, "{balance:?}");
        assert!((balance.unattributed - 50.0).abs() < 0.01, "{balance:?}");
        // Attribute none of that time to surviving threads.
        assert!((report.threads[0].percent - 100.0).abs() < 0.01);
        let text = balance_text(&balance, None);
        assert!(text.contains("50 % no running thread explains"), "{text}");
    }

    #[test]
    fn a_process_storm_during_the_measurement_is_only_a_hint() {
        let report = Report {
            seconds: 5.0,
            finished_ms: 20_000,
            cores: Vec::new(),
            threads: Vec::new(),
            threads_total: 0.0,
            own_cpu_ms: None,
        };
        let mut catalog = Catalog::default();
        for (pid, directory) in [
            (40, r"C:\examples\shop\.worktrees\task-1"),
            (50, r"C:\examples\shop"),
        ] {
            catalog.insert(mon_model::ProcMeta {
                key: ProcKey { pid, start_time: 7 },
                parent: None,
                parent_pid: 0,
                name: "claude.exe".into(),
                session: 1,
                command: None,
                directory: Some(directory.into()),
                inherited: Default::default(),
            });
        }
        let group = |parent: Option<u32>, name: &str, count: u32| mon_model::ChurnGroup {
            parent: parent.map(|pid| ProcKey { pid, start_time: 7 }),
            name: name.into(),
            count,
            cpu_percent: 0.0,
        };
        // Of 150 starts per second system-wide, the collector sees only three. Two come from
        // sessions in one project and one has an unknown parent.
        let frame = |time_ms: u64, storm: bool, known: bool| {
            let mut frame = Frame {
                time_ms,
                interval_s: 1.0,
                ..Frame::default()
            };
            if storm {
                frame.system.process_starts_per_s = 150.0;
                frame.churn = vec![group(None, "bash.exe", 1)];
                if known {
                    frame.churn.push(group(Some(40), "node.exe", 1));
                    frame.churn.push(group(Some(50), "node.exe", 1));
                }
            }
            frame
        };
        let series = |storm: &dyn Fn(u64) -> bool, known: bool| -> Vec<Frame> {
            (5..=21)
                .map(|second| frame(second * 1000, storm(second), known))
                .collect()
        };

        // Exclude a storm before sampling.
        assert_eq!(
            storm_during(&report, &series(&|second| second < 14, true), &catalog),
            None
        );

        let storm =
            storm_during(&report, &series(&|second| second > 15, true), &catalog).expect("Sturm");
        assert!((storm.starts_per_s - 150.0).abs() < 0.01, "{storm:?}");
        // Six frames contain 18 observed starts, 12 from the project.
        assert_eq!(storm.seen, 18);
        assert_eq!(storm.starter, Some(("claude · shop".to_string(), 12)));
        let text = balance_text(&balance(&report), Some(&storm));
        assert!(
            text.contains("about 150 process starts per second"),
            "{text}"
        );
        assert!(
            text.contains("Of the 18 starts it saw as processes, 12 came from claude · shop"),
            "{text}"
        );
        assert!(!text.contains("most of them"), "{text}");
        assert!(text.contains("a hint, not a measurement"), "{text}");

        // When all parents are unknown, never use a child's name as the parent.
        let storm =
            storm_during(&report, &series(&|second| second > 15, false), &catalog).expect("Sturm");
        assert_eq!((storm.seen, storm.starter.clone()), (6, None));
        let text = balance_text(&balance(&report), Some(&storm));
        assert!(
            text.contains("For the 6 starts it saw as processes, the starter is not known."),
            "{text}"
        );
        assert!(!text.contains("bash"), "{text}");
    }

    #[test]
    fn every_busy_thread_counts_even_beyond_the_listed_rows() {
        let first = CpuDetail {
            cores: vec![CoreTimes::default(); 16],
            threads: Vec::new(),
        };
        let last = CpuDetail {
            cores: vec![core(SECOND, 0); 16],
            threads: (0..12)
                .map(|index| thread(10, 100 + index, SECOND, None))
                .collect(),
        };
        let mut report = evaluate(&first, &last, 1.0, &Seen::new(&first));
        assert_eq!(report.threads.len(), 12);
        assert_eq!(whole_core_threads(&report), 12);
        // Thread 11 is pinned to CPU 11. Its placement is confirmed even without a visible row.
        report.threads[10].placement.allowed = Some(vec![10]);
        let full = full_cores(&report);
        assert_eq!(full.len(), 16);
        assert_eq!(
            full[10].threads,
            vec![(10, Where::Only(vec![10]), Cause::Measured)]
        );
        assert_eq!(
            full.iter().filter(|core| core.has_measured_cause()).count(),
            1
        );
    }

    #[test]
    fn checks_count_only_where_a_thread_ran() {
        let first = CpuDetail {
            cores: vec![CoreTimes::default(); 4],
            threads: vec![thread(10, 100, 0, Some(0)), thread(20, 200, 0, Some(1))],
        };
        let mut seen = Seen::new(&first);
        let mut last = first.clone();
        for (step, cpu) in [3, 3, 2, 3].into_iter().enumerate() {
            last = CpuDetail {
                cores: vec![core(SECOND * (step as u64 + 1), 0); 4],
                threads: vec![
                    thread(10, 100, SECOND * (step as u64 + 1), Some(cpu)),
                    // A waiting thread's last processor tells us nothing about load.
                    thread(20, 200, SECOND / 2, Some(1)),
                ],
            };
            seen.observe(&last);
        }
        let report = evaluate(&first, &last, 4.0, &seen);
        assert_eq!(report.threads[0].seen_on, vec![(3, 3), (2, 1)]);
        assert_eq!(
            place(&report, &report.threads[0]),
            Where::Mostly {
                cpu: 3,
                checks: 3,
                of: 4
            }
        );
        assert_eq!(report.threads[1].seen_on, vec![(1, 1)]);
    }

    #[test]
    fn origin_follows_the_known_start_chain_and_names_where_it_ends() {
        let mut catalog = Catalog::default();
        let mut add =
            |pid: u32, parent: Option<u32>, parent_pid: u32, name: &str, command: &str| {
                catalog.insert(mon_model::ProcMeta {
                    key: ProcKey { pid, start_time: 7 },
                    parent: parent.map(|pid| ProcKey { pid, start_time: 7 }),
                    parent_pid,
                    name: name.into(),
                    session: 1,
                    command: Some(command.into()),
                    directory: (name == "claude.exe")
                        .then(|| r"C:\examples\shop\.worktrees\task-1".into()),
                    inherited: Default::default(),
                });
            };
        // The terminal's parent exited before the collector saw it.
        add(10, None, 4711, "WindowsTerminal.exe", "wt");
        add(20, Some(10), 10, "claude.exe", "claude");
        add(30, Some(20), 20, "bash.exe", "bash -c npm run dev");
        add(40, Some(30), 30, "node.exe", "node server.js");
        let node = ProcKey {
            pid: 40,
            start_time: 7,
        };
        let origin = origin_of(node, &catalog).expect("bekannt");
        let chain: Vec<(&str, u32)> = origin
            .chain
            .iter()
            .map(|starter| (starter.name.as_str(), starter.key.pid))
            .collect();
        assert_eq!(
            chain,
            vec![
                ("bash.exe", 30),
                ("claude.exe", 20),
                ("WindowsTerminal.exe", 10)
            ]
        );
        assert_eq!(
            origin.chain[0].command.as_deref(),
            Some("bash -c npm run dev")
        );
        assert_eq!(origin.unknown_parent, Some(4711));
        assert_eq!(origin.belongs_to.as_deref(), Some("claude · shop"));
        assert_eq!(origin.command.as_deref(), Some("node server.js"));

        // A reused PID identifies a different process.
        assert_eq!(
            origin_of(
                ProcKey {
                    pid: 40,
                    start_time: 8
                },
                &catalog
            ),
            None
        );
    }

    /// The parent ended before the capture saw it. The agent session still leads to the agent, and
    /// an agent found after the measurement completes the origin.
    #[test]
    fn origin_leads_on_to_the_agent_after_the_parent_ended() {
        let key = |pid: u32| ProcKey { pid, start_time: 7 };
        let meta = |pid: u32, parent: Option<u32>, parent_pid: u32, name: &str, carries: bool| {
            mon_model::ProcMeta {
                key: key(pid),
                parent: parent.map(key),
                parent_pid,
                name: name.into(),
                session: 1,
                command: None,
                directory: None,
                inherited: mon_model::Inherited {
                    sessions: carries
                        .then(|| mon_model::AgentSession {
                            agent: "claude".into(),
                            id: "session-0001".into(),
                        })
                        .into_iter()
                        .collect(),
                    partial: false,
                },
            }
        };
        let mut catalog = Catalog::default();
        catalog.insert(meta(40, None, 4711, "node.exe", true));
        catalog.insert(meta(41, Some(40), 40, "esbuild.exe", true));
        let report = Report {
            threads: vec![HotThread {
                process: key(41),
                process_name: "esbuild.exe".into(),
                tid: 1,
                percent: 50.0,
                seen_on: Vec::new(),
                placement: ThreadPlacement::default(),
            }],
            seconds: 5.0,
            finished_ms: 0,
            cores: Vec::new(),
            threads_total: 50.0,
            own_cpu_ms: None,
        };
        let mut finished = Finished::new(report);
        finished.read_origins(&catalog, 1);
        let origin = finished.origin(&key(41)).expect("bekannt");
        assert_eq!(origin.unknown_parent, Some(4711));
        assert_eq!(origin.belongs_to.as_deref(), Some("claude · session-"));

        catalog.insert(meta(20, None, 0, "claude.exe", false));
        catalog.insert(meta(21, Some(20), 20, "bash.exe", true));
        finished.read_origins(&catalog, 2);
        let origin = finished.origin(&key(41)).expect("bekannt");
        let chain: Vec<(&str, bool)> = origin
            .chain
            .iter()
            .map(|starter| (starter.name.as_str(), starter.by_session))
            .collect();
        assert_eq!(chain, [("node.exe", false), ("claude.exe", true)]);
        assert_eq!(origin.unknown_parent, None);
        assert_eq!(origin.belongs_to.as_deref(), Some("claude"));

        // Once the process is gone, its origin stays.
        finished.read_origins(&Catalog::default(), 3);
        assert!(finished.origin(&key(41)).is_some());
    }

    #[test]
    fn closing_a_running_analysis_stops_its_thread() {
        let context = egui::Context::default();
        let mut state = State::default();
        state.start(&context);
        let State::Running(running) = &state else {
            panic!("läuft nicht");
        };
        let cancel = Arc::clone(&running.cancel);
        state.close();
        assert!(cancel.load(Ordering::Relaxed));
        assert!(matches!(state, State::Idle));
        // The sampling thread holds the other reference to the cancellation flag until it exits.
        let deadline = Instant::now() + Duration::from_secs(2);
        while Arc::strong_count(&cancel) > 1 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(Arc::strong_count(&cancel), 1, "Mess-Thread läuft noch");

        // A failed measurement can still be dismissed.
        let mut state = State::Failed("kaputt".into());
        state.close();
        assert!(matches!(state, State::Idle));
    }
}
