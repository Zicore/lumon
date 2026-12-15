//! Directory tree sizes, incremental aggregation, saved snapshots for comparison and a
//! cross-platform `std::fs` walker.
//!
//! Fold entries below the size threshold into their parents to keep the tree compact. Windows has a
//! faster walker in `mon-platform-windows` that uses the same types.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const PUBLISH_EVERY: Duration = Duration::from_millis(750);
/// Divide drive capacity by this value to set the entry threshold, with a floor of 16 MiB.
const MIN_SHARE: u64 = 40_000;
const MIN_ENTRY_BYTES: u64 = 16 * 1024 * 1024;
pub const MAX_DEPTH: usize = 512;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScanNode {
    pub name: String,
    pub size: u64,
    pub files: u64,
    pub is_dir: bool,
    pub parent: u32,
    pub children: Vec<u32>,
    /// Size at the previous scan, if known.
    pub previous: Option<u64>,
}

#[derive(Clone, Debug, Default)]
pub struct ScanState {
    pub nodes: Vec<ScanNode>,
    pub root: PathBuf,
    pub files: u64,
    pub bytes: u64,
    pub unreadable: u64,
    pub current: String,
    pub done: bool,
    pub finished_at_ms: Option<u64>,
    pub previous_at_ms: Option<u64>,
}

impl ScanState {
    /// Reconstructs the node's path from the scan root.
    pub fn path_of(&self, index: u32) -> PathBuf {
        let mut parts = Vec::new();
        let mut current = index as usize;
        while current != 0 {
            let node = &self.nodes[current];
            parts.push(node.name.as_str());
            current = node.parent as usize;
        }
        let mut path = self.root.clone();
        for part in parts.iter().rev() {
            path.push(part);
        }
        path
    }
}

/// Traverses a directory tree independently of the data source so tests can exercise aggregation
/// without a filesystem.
pub struct Builder {
    pub state: ScanState,
    min_entry: u64,
    /// Nodes on the current path.
    stack: Vec<u32>,
    last_publish: Instant,
}

impl Builder {
    pub fn new(root: PathBuf, total_bytes: u64) -> Self {
        let name = root.to_string_lossy().into_owned();
        Self {
            state: ScanState {
                nodes: vec![ScanNode {
                    name,
                    size: 0,
                    files: 0,
                    is_dir: true,
                    parent: 0,
                    children: Vec::new(),
                    previous: None,
                }],
                root,
                ..ScanState::default()
            },
            min_entry: (total_bytes / MIN_SHARE).max(MIN_ENTRY_BYTES),
            stack: vec![0],
            last_publish: Instant::now(),
        }
    }

    fn top(&self) -> usize {
        *self.stack.last().expect("Wurzel") as usize
    }

    pub fn enter_dir(&mut self, name: &str) {
        let parent = self.top() as u32;
        let index = self.state.nodes.len() as u32;
        self.state.nodes.push(ScanNode {
            name: name.to_string(),
            size: 0,
            files: 0,
            is_dir: true,
            parent,
            children: Vec::new(),
            previous: None,
        });
        self.state.nodes[parent as usize].children.push(index);
        self.stack.push(index);
    }

    pub fn file(&mut self, name: &str, size: u64) {
        self.state.files += 1;
        self.state.bytes += size;
        let top = self.top();
        self.state.nodes[top].size += size;
        self.state.nodes[top].files += 1;
        if size >= self.min_entry {
            let index = self.state.nodes.len() as u32;
            self.state.nodes.push(ScanNode {
                name: name.to_string(),
                size,
                files: 1,
                is_dir: false,
                parent: top as u32,
                children: Vec::new(),
                previous: None,
            });
            self.state.nodes[top].children.push(index);
        }
    }

    /// Finishes the current directory. Small directories disappear from the tree but still
    /// contribute to their parent's size.
    pub fn leave_dir(&mut self) {
        let index = self.stack.pop().expect("Stapel");
        let parent = self.top();
        let (size, files) = {
            let node = &self.state.nodes[index as usize];
            (node.size, node.files)
        };
        self.state.nodes[parent].size += size;
        self.state.nodes[parent].files += files;
        // Only the most recent subtree can be removed in full because it occupies the tail.
        if size < self.min_entry {
            self.state.nodes[parent]
                .children
                .retain(|child| *child != index);
            self.state.nodes.truncate(index as usize);
        }
    }

    /// Include sizes along the current path when displaying a scan in progress.
    fn snapshot(&self) -> ScanState {
        let mut state = self.state.clone();
        for window in (1..self.stack.len()).rev() {
            let child = self.stack[window] as usize;
            let parent = self.stack[window - 1] as usize;
            let (size, files) = (state.nodes[child].size, state.nodes[child].files);
            state.nodes[parent].size += size;
            state.nodes[parent].files += files;
        }
        state
    }

    /// Show progress at most once every 750 ms.
    pub fn publish_if_due(&mut self, shared: &Mutex<ScanState>, path: &Path) {
        if self.last_publish.elapsed() >= PUBLISH_EVERY {
            self.last_publish = Instant::now();
            self.state.current = path.to_string_lossy().into_owned();
            let snapshot = self.snapshot();
            if let Ok(mut target) = shared.lock() {
                *target = snapshot;
            }
        }
    }
}

/// Sorts children by descending size across all views.
pub fn sort_by_size(state: &mut ScanState) {
    let sizes: Vec<u64> = state.nodes.iter().map(|node| node.size).collect();
    for node in &mut state.nodes {
        node.children
            .sort_by_key(|child| std::cmp::Reverse(sizes[*child as usize]));
    }
}

/// Visits `dir` and its descendants and reports them to the [`Builder`].
pub type Walk = fn(&Path, &mut Builder, &Mutex<ScanState>, &AtomicBool, usize);

/// Walks with `std::fs`. Skips links and, on Unix, stays on the root filesystem to avoid double
/// counting.
pub fn walk_std(
    dir: &Path,
    builder: &mut Builder,
    shared: &Mutex<ScanState>,
    stop: &AtomicBool,
    depth: usize,
) {
    let device = device_of(&builder.state.root);
    walk_on(dir, builder, shared, stop, depth, device);
}

#[cfg(unix)]
fn device_of(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(path)
        .map(|metadata| metadata.dev())
        .ok()
}

#[cfg(not(unix))]
fn device_of(_: &Path) -> Option<u64> {
    None
}

#[cfg(unix)]
fn same_device(metadata: &std::fs::Metadata, device: Option<u64>) -> bool {
    use std::os::unix::fs::MetadataExt;
    device.is_none_or(|device| metadata.dev() == device)
}

#[cfg(not(unix))]
fn same_device(_: &std::fs::Metadata, _: Option<u64>) -> bool {
    true
}

fn walk_on(
    dir: &Path,
    builder: &mut Builder,
    shared: &Mutex<ScanState>,
    stop: &AtomicBool,
    depth: usize,
    device: Option<u64>,
) {
    if stop.load(Ordering::Relaxed) || depth > MAX_DEPTH {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        builder.state.unreadable += 1;
        return;
    };
    let mut subdirs: Vec<String> = Vec::new();
    for entry in entries.flatten() {
        // `DirEntry::metadata` does not follow links.
        let Ok(metadata) = entry.metadata() else {
            builder.state.unreadable += 1;
            continue;
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        if metadata.file_type().is_symlink() {
            continue;
        }
        if metadata.is_dir() {
            // Other mounted filesystems have their own rows.
            if same_device(&metadata, device) {
                subdirs.push(name);
            }
        } else if metadata.is_file() {
            builder.file(&name, metadata.len());
        }
    }
    builder.publish_if_due(shared, dir);
    for name in subdirs {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        builder.enter_dir(&name);
        walk_on(&dir.join(&name), builder, shared, stop, depth + 1, device);
        builder.leave_dir();
    }
}

pub struct Scan {
    pub state: Arc<Mutex<ScanState>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Scan {
    /// Scans `root` with [`walk_std`] on a background thread.
    pub fn start(
        root: PathBuf,
        total_bytes: u64,
        on_done: impl FnOnce(&ScanState) + Send + 'static,
    ) -> Self {
        Self::start_with(root, total_bytes, walk_std, || {}, on_done)
    }

    /// Like [`Scan::start`] with a custom walker and thread setup before scanning, e.g. to lower
    /// priority.
    pub fn start_with(
        root: PathBuf,
        total_bytes: u64,
        walk: Walk,
        prepare: impl FnOnce() + Send + 'static,
        on_done: impl FnOnce(&ScanState) + Send + 'static,
    ) -> Self {
        let state = Arc::new(Mutex::new(ScanState {
            root: root.clone(),
            ..ScanState::default()
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let state = Arc::clone(&state);
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                prepare();
                let mut builder = Builder::new(root.clone(), total_bytes);
                walk(&root, &mut builder, &state, &stop, 0);
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                let mut finished = std::mem::take(&mut builder.state);
                sort_by_size(&mut finished);
                finished.done = true;
                finished.current = String::new();
                on_done(&finished);
                if let Ok(mut target) = state.lock() {
                    *target = finished;
                }
            })
        };
        Self {
            state,
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for Scan {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Saves a scan to track changes on the next run.
pub fn save_snapshot(path: &Path, state: &ScanState, time_ms: u64) -> std::io::Result<()> {
    use std::fmt::Write as _;
    let mut text = format!("{time_ms}\n");
    for node in &state.nodes {
        let _ = writeln!(
            text,
            "{}\t{}\t{}\t{}\t{}",
            node.parent,
            u8::from(node.is_dir),
            node.size,
            node.files,
            node.name.replace(['\t', '\n'], " ")
        );
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, text)
}

/// Loads a saved scan for immediate display at startup.
pub fn load_snapshot(path: &Path, root: PathBuf) -> Option<ScanState> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut lines = text.lines();
    let time: u64 = lines.next()?.parse().ok()?;
    let mut nodes: Vec<ScanNode> = Vec::new();
    for line in lines {
        let mut parts = line.splitn(5, '\t');
        let parent: u32 = parts.next()?.parse().ok()?;
        let is_dir = parts.next()? == "1";
        let size: u64 = parts.next()?.parse().ok()?;
        let files: u64 = parts.next()?.parse().ok()?;
        let name = parts.next()?.to_string();
        let index = nodes.len() as u32;
        if index > 0 {
            nodes.get_mut(parent as usize)?.children.push(index);
        }
        nodes.push(ScanNode {
            name,
            size,
            files,
            is_dir,
            parent,
            children: Vec::new(),
            previous: None,
        });
    }
    if nodes.is_empty() {
        return None;
    }
    let (files, bytes) = (nodes[0].files, nodes[0].size);
    let mut state = ScanState {
        nodes,
        root,
        files,
        bytes,
        done: true,
        finished_at_ms: Some(time),
        ..ScanState::default()
    };
    sort_by_size(&mut state);
    Some(state)
}

/// Adds sizes from a previous scan to show growth.
pub fn apply_previous(state: &mut ScanState, previous: &ScanState) {
    state.previous_at_ms = previous.finished_at_ms;
    let mut pairs = vec![(0usize, 0usize)];
    while let Some((current, old)) = pairs.pop() {
        state.nodes[current].previous = Some(previous.nodes[old].size);
        for child in state.nodes[current].children.clone() {
            let name = &state.nodes[child as usize].name;
            if let Some(found) = previous.nodes[old]
                .children
                .iter()
                .find(|candidate| previous.nodes[**candidate as usize].name == *name)
            {
                pairs.push((child as usize, *found as usize));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Builder, ScanState, apply_previous, load_snapshot, save_snapshot, sort_by_size};
    use std::path::PathBuf;

    const MB: u64 = 1024 * 1024;

    fn sample() -> ScanState {
        // Minimum size is 16 MiB.
        let mut builder = Builder::new(PathBuf::from("C:\\"), 1024 * MB);
        builder.file("root.bin", 2 * MB);
        builder.enter_dir("big");
        builder.file("a.iso", 100 * MB);
        builder.enter_dir("nested");
        builder.file("b.bin", 40 * MB);
        builder.leave_dir();
        builder.enter_dir("tiny");
        builder.file("c.txt", MB);
        builder.leave_dir();
        builder.leave_dir();
        builder.enter_dir("small");
        builder.file("d.txt", 3 * MB);
        builder.leave_dir();
        let mut state = builder.state;
        sort_by_size(&mut state);
        state
    }

    #[test]
    fn totals_are_kept_when_small_entries_collapse() {
        let state = sample();
        assert_eq!(state.nodes[0].size, 146 * MB, "alles zählt für die Wurzel");
        assert_eq!(state.files, 5);
        assert_eq!(state.nodes[0].files, 5);

        let names: Vec<&str> = state.nodes.iter().map(|node| node.name.as_str()).collect();
        assert!(names.contains(&"big"));
        assert!(names.contains(&"a.iso"));
        assert!(names.contains(&"nested"));
        assert!(!names.contains(&"tiny"), "unter der Mindestgröße");
        assert!(!names.contains(&"small"), "unter der Mindestgröße");
        assert!(!names.contains(&"root.bin"));
    }

    #[test]
    fn children_are_sorted_and_paths_resolve() {
        let state = sample();
        let big = state.nodes[0].children[0];
        assert_eq!(state.nodes[big as usize].name, "big");
        let children = &state.nodes[big as usize].children;
        assert_eq!(state.nodes[children[0] as usize].name, "a.iso");
        assert_eq!(state.nodes[children[1] as usize].name, "nested");
        let root = PathBuf::from("C:\\");
        assert_eq!(state.path_of(children[0]), root.join("big").join("a.iso"));
    }

    #[test]
    fn snapshot_round_trip_and_growth() {
        let dir = std::env::temp_dir().join(format!("mon-scan-{}", std::process::id()));
        let path = dir.join("c.txt");
        let state = sample();
        save_snapshot(&path, &state, 1234).expect("speichern");
        let loaded = load_snapshot(&path, PathBuf::from("C:\\")).expect("laden");
        assert_eq!(loaded.finished_at_ms, Some(1234));
        assert_eq!(loaded.nodes[0].size, state.nodes[0].size);
        assert_eq!(loaded.nodes.len(), state.nodes.len());

        let mut newer = sample();
        let big = newer.nodes[0].children[0] as usize;
        newer.nodes[big].size += 50 * MB;
        apply_previous(&mut newer, &loaded);
        assert_eq!(newer.nodes[big].previous, Some(141 * MB));
        assert_eq!(newer.previous_at_ms, Some(1234));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn walks_a_real_directory_tree() {
        use super::Scan;
        let root = std::env::temp_dir().join(format!("mon-scan-walk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("a").join("b")).unwrap();
        std::fs::write(
            root.join("a").join("b").join("big.bin"),
            vec![0u8; 3 * 1024 * 1024],
        )
        .unwrap();
        std::fs::write(root.join("small.txt"), b"x").unwrap();
        let (sender, receiver) = std::sync::mpsc::channel();
        // At a 16 MiB threshold, all entries contribute to the total but none appear separately.
        let scan = Scan::start(root.clone(), 1024 * MB, move |finished| {
            let _ = sender.send((finished.files, finished.bytes));
        });
        let (files, bytes) = receiver
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("fertig");
        assert_eq!((files, bytes), (2, 3 * MB + 1));
        drop(scan);
        let _ = std::fs::remove_dir_all(root);
    }
}
