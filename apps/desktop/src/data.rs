//! Local copy of measurements. Hold the engine lock only while copying so slow rendering never
//! blocks capture.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};

use mon_collect::Mode;
use mon_collect::catalog::Catalog;
use mon_collect::tree::{Node, build_flat, build_process_tree, build_tree};
use mon_diagnose::{Report, analyze};
use mon_model::TcpUse;
use mon_model::{Frame, ProcKey, ProcUsage};
use mon_runtime::Shared;

const MAX_FRAMES: usize = 3600;
const ANALYSIS_FRAMES: usize = 130;
const CATALOG_CLEANUP_GENERATIONS: u64 = 300;
pub const SPARK_FRAMES: usize = 60;

/// Interval under review from a previous recording.
pub struct Review {
    pub frames: Vec<Frame>,
    pub catalog: Catalog,
    /// Start of the incident or interval used for relative time labels.
    pub start_ms: u64,
    /// Keep the reason for missing ticks visible throughout review of this interval.
    pub note: Option<String>,
}

/// Recent CPU usage per process for fast sparklines.
struct SparkIndex {
    generation: u64,
    end: usize,
    points: HashMap<ProcKey, Vec<(u16, f32)>>,
    length: usize,
}

#[derive(Default)]
pub struct Data {
    /// Local receipt time of a new frame, independent of the source clock.
    pub received_at: Option<std::time::Instant>,
    pub frames: Vec<Frame>,
    pub catalog: Catalog,
    pub tree: Vec<Node>,
    pub report: Report,
    pub tcp: HashMap<u32, TcpUse>,
    pub mode: Option<Mode>,
    pub elevated: bool,
    pub error: Option<String>,
    pub recorder_error: Option<String>,
    pub tick_ms: f32,
    /// Whether the app collects data itself or follows another process.
    pub role: mon_runtime::Role,
    pub review: Option<Review>,
    last_time: u64,
    backlog_taken: bool,
    /// Advance on each new frame to avoid redundant computation.
    pub generation: u64,
    cursor_cache: Option<(u64, u64)>,
    pub cursor_report: Report,
    pub cursor_tree: Vec<Node>,
    spark_index: Option<SparkIndex>,
    /// Live processes with individual metrics for tree and flat views.
    pub live: Vec<ProcKey>,
    pub live_usage: HashMap<ProcKey, ProcUsage>,
    /// Last alternative view, keyed by generation, time and layout.
    view_cache: Option<(ViewKey, Vec<Node>)>,
    /// Machine that supplied the data. Nodes without a source cannot trigger actions.
    origin: Option<crate::source::Origin>,
}

/// Generation, time and grouping used to build a view.
type ViewKey = (u64, Option<u64>, ProcessView);

/// Process list grouping.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProcessView {
    /// Group similar processes under applications, agents and system.
    #[default]
    Grouped,
    /// Actual parent-child hierarchy.
    Tree,
    /// One row per process.
    Single,
}

impl Data {
    pub fn origin(&self) -> Option<crate::source::Origin> {
        self.origin
    }

    /// Binds data to its machine. Only [`crate::source`] can create a source identity.
    pub fn bind(&mut self, origin: crate::source::Origin) {
        self.origin = Some(origin);
    }

    /// Fetch new frames and return `true` if anything changed.
    pub fn sync(&mut self, shared: &Arc<RwLock<Shared>>) -> bool {
        let took_backlog = self.take_backlog(shared);
        let Ok(state) = shared.try_read() else {
            return took_backlog;
        };
        let newest = state.history.last().map_or(0, |frame| frame.time_ms);
        let role_changed = self.role != state.role;
        self.role.clone_from(&state.role);
        if newest == self.last_time {
            self.error.clone_from(&state.error);
            return took_backlog || role_changed;
        }
        let start = state
            .history
            .partition_point(|frame| frame.time_ms <= self.last_time);
        self.frames.extend_from_slice(&state.history[start..]);
        self.last_time = newest;
        self.received_at = Some(std::time::Instant::now());
        self.catalog.set_platform(state.catalog.platform());
        for meta in state.catalog.iter() {
            if !self.catalog.contains(&meta.key) {
                self.catalog.insert(meta.clone());
            }
        }
        self.tree.clone_from(&state.tree);
        self.report.clone_from(&state.report);
        self.tcp.clone_from(&state.tcp);
        self.mode.clone_from(&state.mode);
        self.elevated = state.elevated;
        self.error.clone_from(&state.error);
        self.recorder_error.clone_from(&state.recorder_error);
        self.tick_ms = state.tick_ms;
        self.live.clone_from(&state.live);
        self.live_usage.clone_from(&state.live_usage);
        let live = self
            .generation
            .is_multiple_of(CATALOG_CLEANUP_GENERATIONS)
            .then(|| state.live.clone());
        drop(state);

        if self.frames.len() > MAX_FRAMES + 300 {
            let excess = self.frames.len() - MAX_FRAMES;
            self.frames.drain(..excess);
        }
        if let Some(live) = live {
            self.clean_catalog(&live);
        }
        self.generation += 1;
        true
    }

    /// Apply the loaded recording once.
    fn take_backlog(&mut self, shared: &Arc<RwLock<Shared>>) -> bool {
        if self.backlog_taken {
            return false;
        }
        let Ok(mut state) = shared.try_write() else {
            return false;
        };
        if !state.backlog_ready {
            return false;
        }
        self.backlog_taken = true;
        self.frames = std::mem::take(&mut state.backlog);
        for meta in std::mem::take(&mut state.backlog_metas) {
            self.catalog.insert(meta);
        }
        self.last_time = self.frames.last().map_or(0, |frame| frame.time_ms);
        self.generation += 1;
        true
    }

    /// Keep live and historical processes and their ancestors. Otherwise the catalog would grow
    /// with every process for as long as the window stays open.
    fn clean_catalog(&mut self, live: &[ProcKey]) {
        let mut keep: HashSet<ProcKey> = live.iter().copied().collect();
        for frame in &self.frames {
            keep.extend(frame.usage.iter().map(|(key, _)| *key));
            keep.extend(frame.churn.iter().filter_map(|group| group.parent));
        }
        let mut pending: Vec<ProcKey> = keep.iter().copied().collect();
        while let Some(key) = pending.pop() {
            if let Some(parent) = self.catalog.get(&key).and_then(|meta| meta.parent)
                && keep.insert(parent)
            {
                pending.push(parent);
            }
        }
        self.catalog.retain(|key| keep.contains(key));
    }

    pub fn source_frames(&self) -> &[Frame] {
        self.review
            .as_ref()
            .map_or(self.frames.as_slice(), |review| review.frames.as_slice())
    }

    pub fn source_catalog(&self) -> &Catalog {
        self.review
            .as_ref()
            .map_or(&self.catalog, |review| &review.catalog)
    }

    /// Last frame at or before the requested time.
    pub fn index_at(&self, time_ms: Option<u64>) -> Option<usize> {
        let frames = self.source_frames();
        if frames.is_empty() {
            return None;
        }
        match time_ms {
            None => Some(frames.len() - 1),
            Some(time) => Some(
                frames
                    .partition_point(|frame| frame.time_ms <= time)
                    .saturating_sub(1),
            ),
        }
    }

    /// Prepare the diagnosis and tree for a past moment.
    pub fn prepare_cursor(&mut self, time_ms: Option<u64>) {
        let Some(time) = time_ms else {
            self.cursor_cache = None;
            return;
        };
        let key = (time, self.generation);
        if self.cursor_cache == Some(key) {
            return;
        }
        self.cursor_cache = Some(key);
        let Some(index) = self.index_at(Some(time)) else {
            return;
        };
        let frames = self.source_frames();
        let start = (index + 1).saturating_sub(ANALYSIS_FRAMES);
        let report = analyze(&frames[start..=index], self.source_catalog());

        let frame = &frames[index];
        let usage: HashMap<ProcKey, ProcUsage> = frame.usage.iter().copied().collect();
        // Include ancestors to keep load attributed to the right application.
        let mut live: HashSet<ProcKey> = usage.keys().copied().collect();
        let mut pending: Vec<ProcKey> = live.iter().copied().collect();
        while let Some(key) = pending.pop() {
            if let Some(parent) = self.source_catalog().get(&key).and_then(|meta| meta.parent)
                && live.insert(parent)
            {
                pending.push(parent);
            }
        }
        let live: Vec<ProcKey> = live.into_iter().collect();
        let tree = build_tree(&live, self.source_catalog(), &usage);
        self.cursor_report = report;
        self.cursor_tree = tree;
    }

    /// Build the selected layout if it changed since the previous frame.
    pub fn prepare_view(&mut self, cursor: Option<u64>, view: ProcessView) {
        if view == ProcessView::Grouped {
            return;
        }
        let key = (self.generation, cursor, view);
        if self
            .view_cache
            .as_ref()
            .is_some_and(|(cached, _)| *cached == key)
        {
            return;
        }
        // Use processes in the selected frame and their ancestors for the tree.
        let (live, usage) = match cursor.and_then(|time| self.index_at(Some(time))) {
            Some(index) => {
                let usage: HashMap<ProcKey, ProcUsage> =
                    self.source_frames()[index].usage.iter().copied().collect();
                let mut live: HashSet<ProcKey> = usage.keys().copied().collect();
                let mut pending: Vec<ProcKey> = live.iter().copied().collect();
                while let Some(key) = pending.pop() {
                    if let Some(parent) =
                        self.source_catalog().get(&key).and_then(|meta| meta.parent)
                        && live.insert(parent)
                    {
                        pending.push(parent);
                    }
                }
                (live.into_iter().collect::<Vec<_>>(), usage)
            }
            None => (self.live.clone(), self.live_usage.clone()),
        };
        let nodes = match view {
            ProcessView::Tree => build_process_tree(&live, self.source_catalog(), &usage),
            ProcessView::Single => build_flat(&live, self.source_catalog(), &usage),
            ProcessView::Grouped => Vec::new(),
        };
        self.view_cache = Some((key, nodes));
    }

    /// Nodes in the selected layout. Call `prepare_view` first.
    pub fn view_nodes(&self, cursor: Option<u64>, view: ProcessView) -> &[Node] {
        match (view, &self.view_cache) {
            (ProcessView::Grouped, _) | (_, None) => self.active_tree(cursor),
            (_, Some((_, nodes))) => nodes,
        }
    }

    pub fn active_tree(&self, cursor: Option<u64>) -> &[Node] {
        if cursor.is_some() {
            &self.cursor_tree
        } else {
            &self.tree
        }
    }

    pub fn active_report(&self, cursor: Option<u64>) -> &Report {
        if cursor.is_some() {
            &self.cursor_report
        } else {
            &self.report
        }
    }

    /// Called once per UI frame before drawing sparklines.
    pub fn prepare_sparks(&mut self, cursor: Option<u64>) {
        let Some(end) = self.index_at(cursor) else {
            self.spark_index = None;
            return;
        };
        if self
            .spark_index
            .as_ref()
            .is_some_and(|index| index.generation == self.generation && index.end == end)
        {
            return;
        }
        let frames = self.source_frames();
        let start = (end + 1).saturating_sub(SPARK_FRAMES);
        let mut points: HashMap<ProcKey, Vec<(u16, f32)>> = HashMap::new();
        for (position, frame) in frames[start..=end].iter().enumerate() {
            for (key, usage) in &frame.usage {
                points
                    .entry(*key)
                    .or_default()
                    .push((position as u16, usage.cpu_percent));
            }
        }
        let length = end + 1 - start;
        self.spark_index = Some(SparkIndex {
            generation: self.generation,
            end,
            points,
            length,
        });
    }

    /// CPU history for the given members.
    pub fn cpu_series(&self, members: &[ProcKey]) -> Vec<f32> {
        let Some(index) = &self.spark_index else {
            return Vec::new();
        };
        let mut series = vec![0.0; index.length];
        for member in members {
            if let Some(points) = index.points.get(member) {
                for (position, value) in points {
                    series[*position as usize] += *value;
                }
            }
        }
        series
    }
}
