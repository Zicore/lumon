//! The runner stores each boot in a separate directory with a description of the measurements. PIDs
//! and start times can recur after a reboot. Separate directories prevent new processes from
//! overwriting older metadata.
//!
//! ```text
//! DIR/<boot>/context.txt   Format, boot ID, system and measurement definitions
//! DIR/<boot>/*.monrec      Frames in the app's recording format
//! ```

use std::fs;
#[cfg(any(target_os = "linux", test))]
use std::io;
#[cfg(any(target_os = "linux", test))]
use std::ops::ControlFlow;
use std::path::Path;
#[cfg(any(target_os = "linux", test))]
use std::path::PathBuf;

use mon_model::Capabilities;
#[cfg(any(target_os = "linux", test))]
use mon_recorder::Recorder;
use mon_recorder::Recording;

pub const CONTEXT_FILE: &str = "context.txt";
const CONTEXT_FORMAT: u32 = 1;

/// Context shared by all frames from one boot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Context {
    pub boot_id: String,
    pub boot_time_s: Option<u64>,
    /// System display name, such as “Ubuntu 26.04 LTS”.
    pub os: String,
    pub clock_ticks: u64,
    pub page_size: u64,
    pub capabilities: Capabilities,
}

/// Capability names in the recording context. An absent capability means the runner took no
/// measurement. Its values are missing in the frames and must be distinguished from zero.
const CAPABILITY_NAMES: [&str; 7] = [
    "response_time",
    "gpu",
    "sensors",
    "net_per_process",
    "private_working_set",
    "storage_scan",
    "recordings",
];

fn capability_flags(capabilities: &Capabilities) -> [bool; 7] {
    [
        capabilities.response_time,
        capabilities.gpu,
        capabilities.sensors,
        capabilities.net_per_process,
        capabilities.private_working_set,
        capabilities.storage_scan,
        capabilities.recordings,
    ]
}

/// Names of measurements unavailable on this system.
pub fn missing(capabilities: &Capabilities) -> Vec<&'static str> {
    CAPABILITY_NAMES
        .iter()
        .zip(capability_flags(capabilities))
        .filter(|(_, present)| !present)
        .map(|(name, _)| *name)
        .collect()
}

impl Context {
    #[cfg(any(target_os = "linux", test))]
    pub fn to_text(&self) -> String {
        let present: Vec<&str> = CAPABILITY_NAMES
            .iter()
            .zip(capability_flags(&self.capabilities))
            .filter(|(_, present)| *present)
            .map(|(name, _)| *name)
            .collect();
        format!(
            "format={CONTEXT_FORMAT}\n\
             source=linux\n\
             boot_id={}\n\
             boot_time_s={}\n\
             os={}\n\
             clock_ticks={}\n\
             page_size={}\n\
             capabilities={}\n\
             private_bytes=anonymous resident (RSS without file-backed and shared pages)\n\
             starts_exact=false\n",
            self.boot_id,
            self.boot_time_s
                .map(|time| time.to_string())
                .unwrap_or_default(),
            self.os.replace('\n', " "),
            self.clock_ticks,
            self.page_size,
            present.join(","),
        )
    }

    /// Accept only the known format version.
    pub fn parse(text: &str) -> Option<Self> {
        let value = |name: &str| {
            text.lines()
                .find_map(|line| line.strip_prefix(name)?.strip_prefix('='))
        };
        if value("format")?.parse::<u32>().ok()? != CONTEXT_FORMAT {
            return None;
        }
        let present: Vec<&str> = value("capabilities")?.split(',').collect();
        let has = |name: &str| present.contains(&name);
        Some(Self {
            boot_id: value("boot_id")?.to_string(),
            boot_time_s: value("boot_time_s").and_then(|time| time.parse().ok()),
            os: value("os").unwrap_or_default().to_string(),
            clock_ticks: value("clock_ticks")?.parse().ok()?,
            page_size: value("page_size")?.parse().ok()?,
            capabilities: Capabilities {
                response_time: has("response_time"),
                gpu: has("gpu"),
                sensors: has("sensors"),
                net_per_process: has("net_per_process"),
                private_working_set: has("private_working_set"),
                storage_scan: has("storage_scan"),
                recordings: has("recordings"),
            },
        })
    }
}

/// Builds a safe directory name from the kernel's boot ID.
#[cfg(any(target_os = "linux", test))]
fn boot_dir(root: &Path, boot_id: &str) -> PathBuf {
    let name: String = boot_id
        .chars()
        .filter(|char| char.is_ascii_alphanumeric() || *char == '-')
        .take(64)
        .collect();
    root.join(if name.is_empty() {
        "unknown".to_string()
    } else {
        name
    })
}

/// Disk space used and most recent hour in a boot directory.
#[cfg(any(target_os = "linux", test))]
fn usage_of(dir: &Path) -> (u64, u64) {
    let files = mon_recorder::list_recordings(dir).unwrap_or_default();
    let size = files.iter().map(|file| file.size_bytes).sum();
    let newest = files
        .first()
        .and_then(|file| file.path.file_stem()?.to_str()?.parse().ok())
        .unwrap_or(0);
    (size, newest)
}

/// Drops expired boots, then the oldest remaining boots until previous boots use at most half of
/// `max_bytes`. Returns their remaining size.
#[cfg(any(target_os = "linux", test))]
fn prune_others(
    root: &Path,
    current: &Path,
    now_ms: u64,
    retention_ms: u64,
    max_bytes: u64,
) -> io::Result<u64> {
    let oldest_hour = now_ms.saturating_sub(retention_ms) / (3600 * 1000);
    let mut others = Vec::new();
    for entry in fs::read_dir(root)?.flatten() {
        let path = entry.path();
        if path == current || !path.join(CONTEXT_FILE).is_file() {
            continue;
        }
        let (size, newest) = usage_of(&path);
        if newest < oldest_hour {
            fs::remove_dir_all(&path)?;
        } else {
            others.push((newest, size, path));
        }
    }
    others.sort();
    let mut total: u64 = others.iter().map(|(_, size, _)| size).sum();
    for (_, size, path) in &others {
        if total <= max_bytes / 2 {
            break;
        }
        fs::remove_dir_all(path)?;
        total -= size;
    }
    Ok(total)
}

/// Records the current boot within the space left under `max_bytes`. On opening and at each new
/// hour, remove expired boots, then drop the oldest until previous boots occupy at most half the
/// budget.
#[cfg(any(target_os = "linux", test))]
pub struct BootRecorder {
    recorder: Recorder,
    root: PathBuf,
    current: PathBuf,
    retention_ms: u64,
    max_bytes: u64,
    pruned_hour: u64,
}

#[cfg(any(target_os = "linux", test))]
impl BootRecorder {
    pub fn open(
        root: &Path,
        context: &Context,
        now_ms: u64,
        retention_ms: u64,
        max_bytes: u64,
    ) -> io::Result<Self> {
        let current = boot_dir(root, &context.boot_id);
        fs::create_dir_all(&current)?;
        fs::write(current.join(CONTEXT_FILE), context.to_text())?;
        let others = prune_others(root, &current, now_ms, retention_ms, max_bytes)?;
        Ok(Self {
            recorder: Recorder::with_limits(&current, retention_ms, max_bytes - others)?,
            root: root.to_path_buf(),
            current,
            retention_ms,
            max_bytes,
            pruned_hour: now_ms / (3600 * 1000),
        })
    }

    pub fn record(
        &mut self,
        frame: &mon_model::Frame,
        meta: impl FnMut(&mon_model::ProcKey) -> Option<mon_model::ProcMeta>,
        evidence: impl FnMut(&mon_model::ProcKey) -> Vec<mon_model::ProcKey>,
    ) -> io::Result<()> {
        // Previous boots can expire while the runner stays up for days.
        let hour = frame.time_ms / (3600 * 1000);
        if hour != self.pruned_hour {
            self.pruned_hour = hour;
            prune_others(
                &self.root,
                &self.current,
                frame.time_ms,
                self.retention_ms,
                self.max_bytes,
            )?;
        }
        self.recorder.record_with(frame, meta, evidence)
    }

    pub fn flush(&mut self) -> io::Result<()> {
        self.recorder.flush()
    }
}

/// Summarizes each boot's time range, tick count and missing measurements.
pub fn overview(root: &Path) -> Vec<String> {
    load(root, 0, u64::MAX)
        .iter()
        .map(|(context, recording)| {
            let first = recording
                .frames
                .first()
                .map_or(0, |frame| frame.time_ms / 1000);
            let last = recording
                .frames
                .last()
                .map_or(0, |frame| frame.time_ms / 1000);
            format!(
                "boot {} | {} | {} frames from {first} to {last} (Unix seconds) | not measured: {}",
                context.boot_id,
                context.os,
                recording.frames.len(),
                missing(&context.capabilities).join(", "),
            )
        })
        .collect()
}

#[cfg(any(target_os = "linux", test))]
/// Boot directories and their recording contexts.
fn boots(root: &Path) -> Vec<(Context, std::path::PathBuf)> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let dir = entry.path();
            let context = Context::parse(&fs::read_to_string(dir.join(CONTEXT_FILE)).ok()?)?;
            Some((context, dir))
        })
        .collect()
}

#[cfg(any(target_os = "linux", test))]
const MINUTE_MS: u64 = 60_000;

#[cfg(any(target_os = "linux", test))]
/// Computes per-minute values one tick at a time so even a full day fits in memory.
fn buckets(
    dir: &Path,
    from_ms: u64,
    to_ms: u64,
    go_on: &dyn Fn() -> bool,
) -> Vec<mon_wire::convert::HistoryBucket> {
    #[derive(Default)]
    struct Sum {
        cpu: f64,
        cpu_count: u32,
        memory: f64,
        memory_count: u32,
    }
    let mut minutes: std::collections::BTreeMap<u64, Sum> = std::collections::BTreeMap::new();
    mon_recorder::scan(dir, from_ms, to_ms, |item| {
        if !go_on() {
            return ControlFlow::Break(());
        }
        let mon_recorder::Item::Frame(frame) = item else {
            return ControlFlow::Continue(());
        };
        let sum = minutes.entry(frame.time_ms / MINUTE_MS).or_default();
        sum.cpu += f64::from(frame.system.cpu_percent);
        sum.cpu_count += 1;
        if frame.system.memory_total_bytes > 0 {
            sum.memory += f64::from(frame.system.memory_used_percent());
            sum.memory_count += 1;
        }
        ControlFlow::Continue(())
    });
    minutes
        .into_iter()
        .map(|(minute, sum)| mon_wire::convert::HistoryBucket {
            time_ms: minute * MINUTE_MS,
            cpu_percent: (sum.cpu_count > 0).then(|| (sum.cpu / f64::from(sum.cpu_count)) as f32),
            memory_percent: (sum.memory_count > 0)
                .then(|| (sum.memory / f64::from(sum.memory_count)) as f32),
        })
        .collect()
}

#[cfg(any(target_os = "linux", test))]
/// Maximum ticks per chunk from the reader.
const CHUNK_FRAMES: usize = 20;
#[cfg(any(target_os = "linux", test))]
/// Decoded size limit per chunk, applied separately to ticks and metadata. One tick may use up to
/// [`mon_wire::convert::MAX_PART_FOOTPRINT`]. This bounds the queue between the reader and uplink
/// even with many processes.
const CHUNK_BYTES: usize = 512 * 1024;
#[cfg(any(target_os = "linux", test))]
/// Metadata budget for looking up process names and ancestors over one interval. Exceeding it ends
/// the response with a note.
const META_BUDGET: usize = 8 * 1024 * 1024;

#[cfg(any(target_os = "linux", test))]
/// Callback for each response chunk. Returning `Break` stops the reader.
pub type Send<'a> = &'a mut dyn FnMut(mon_wire::convert::HistoryChunk) -> ControlFlow<()>;

#[cfg(any(target_os = "linux", test))]
/// Streams read-only history to the host computer in separate chunks per boot. Keeps at most one
/// recording block, [`CHUNK_FRAMES`] ticks and the interval's metadata in memory. `overview`
/// requests minute summaries. Otherwise, each chunk carries ticks and any unsent metadata for their
/// processes, their ancestors and what proves their agent. Checks `go_on` periodically for cancellation.
pub fn history(
    root: &Path,
    from_ms: u64,
    to_ms: u64,
    overview: bool,
    send: Send,
    go_on: &dyn Fn() -> bool,
) {
    let mut boots = boots(root);
    boots.sort_by(|(left, left_dir), (right, right_dir)| {
        (left.boot_time_s, left_dir).cmp(&(right.boot_time_s, right_dir))
    });
    for (context, dir) in boots {
        let ended = if overview {
            let buckets = buckets(&dir, from_ms, to_ms, go_on);
            if buckets.is_empty() {
                ControlFlow::Continue(())
            } else {
                send(mon_wire::convert::HistoryChunk {
                    boot_id: context.boot_id,
                    buckets,
                    ..Default::default()
                })
            }
        } else {
            period(&dir, &context.boot_id, (from_ms, to_ms), send, go_on)
        };
        if ended.is_break() || !go_on() {
            return;
        }
    }
}

#[cfg(any(target_os = "linux", test))]
/// Reads ticks for one boot in the requested interval in chunks of up to [`CHUNK_FRAMES`].
fn period(
    dir: &Path,
    boot_id: &str,
    (from_ms, to_ms): (u64, u64),
    send: Send,
    go_on: &dyn Fn() -> bool,
) -> ControlFlow<()> {
    use std::collections::HashSet;

    use mon_collect::catalog::{Catalog, Platform};
    use mon_model::{Frame, ProcKey};

    /// Sends missing metadata in chunks of up to [`CHUNK_BYTES`], then the ticks and note.
    fn chunk(
        boot_id: &str,
        frames: Vec<Frame>,
        metas: &Catalog,
        sent: &mut HashSet<ProcKey>,
        note: String,
        send: &mut dyn FnMut(mon_wire::convert::HistoryChunk) -> ControlFlow<()>,
    ) -> ControlFlow<()> {
        let part = |frames, metas, note| mon_wire::convert::HistoryChunk {
            boot_id: boot_id.to_string(),
            frames,
            metas,
            note,
            ..Default::default()
        };
        let shown = frames.iter().flat_map(|frame| {
            frame
                .usage
                .iter()
                .map(|(key, _)| *key)
                .chain(frame.churn.iter().filter_map(|group| group.parent))
        });
        // Evidence can turn up after a process was sent, so look at those again.
        let mut wanted: Vec<ProcKey> = metas
            .with_evidence(sent.iter().copied().chain(shown).collect())
            .into_iter()
            .filter(|key| !sent.contains(key))
            .collect();
        wanted.sort_unstable();
        let mut chosen = Vec::new();
        let mut chosen_bytes = 0;
        for key in wanted {
            let Some(meta) = metas.get(&key) else {
                continue;
            };
            sent.insert(key);
            let bytes = mon_wire::convert::metas_footprint(std::slice::from_ref(meta));
            if chosen_bytes + bytes > CHUNK_BYTES && !chosen.is_empty() {
                send(part(Vec::new(), std::mem::take(&mut chosen), String::new()))?;
                chosen_bytes = 0;
            }
            chosen.push(meta.clone());
            chosen_bytes += bytes;
        }
        // Include metadata with the ticks only if the combined chunk fits.
        let with_frames = part(frames, chosen, note);
        if mon_wire::convert::history_footprint(&with_frames)
            <= mon_wire::convert::MAX_PART_FOOTPRINT
            || with_frames.metas.is_empty()
        {
            return send(with_frames);
        }
        let mon_wire::convert::HistoryChunk {
            frames,
            metas,
            note,
            ..
        } = with_frames;
        send(part(Vec::new(), metas, String::new()))?;
        send(part(frames, Vec::new(), note))
    }

    let mut metas = Catalog::for_platform(Platform::Linux);
    let mut meta_bytes = 0usize;
    let mut sent: HashSet<ProcKey> = HashSet::new();
    let mut frames = Vec::new();
    let mut frame_bytes = 0usize;
    let mut notes = Vec::new();
    let mut ended = ControlFlow::Continue(());
    mon_recorder::scan(dir, from_ms, to_ms, |item| {
        if !go_on() {
            ended = ControlFlow::Break(());
            return ended;
        }
        match item {
            mon_recorder::Item::Meta(meta) => {
                if !metas.contains(&meta.key) {
                    meta_bytes += mon_wire::convert::metas_footprint(std::slice::from_ref(&meta));
                }
                metas.insert(meta);
                if meta_bytes > META_BUDGET {
                    notes.push("too many processes in this period; the rest is missing");
                    return ControlFlow::Break(());
                }
            }
            mon_recorder::Item::Frame(frame) => {
                let bytes = mon_wire::convert::frames_footprint(std::slice::from_ref(&frame));
                // Include the envelope overhead. Larger entries cannot fit in any chunk.
                let envelope =
                    std::mem::size_of::<mon_wire::convert::HistoryChunk>() + boot_id.len();
                if envelope + bytes > mon_wire::convert::MAX_PART_FOOTPRINT {
                    // Omit the oversized entry and report it in a note to avoid filling the queue.
                    if !notes.contains(&"some entries were too large to send") {
                        notes.push("some entries were too large to send");
                    }
                    return ControlFlow::Continue(());
                }
                if !frames.is_empty()
                    && (frames.len() >= CHUNK_FRAMES || frame_bytes + bytes > CHUNK_BYTES)
                {
                    let full = std::mem::take(&mut frames);
                    frame_bytes = 0;
                    ended = chunk(boot_id, full, &metas, &mut sent, String::new(), send);
                    if ended.is_break() {
                        return ended;
                    }
                }
                frames.push(*frame);
                frame_bytes += bytes;
            }
        }
        ControlFlow::Continue(())
    });
    if ended.is_break() || (frames.is_empty() && notes.is_empty()) {
        return ended;
    }
    let cut = notes.contains(&"too many processes in this period; the rest is missing");
    let ended = chunk(boot_id, frames, &metas, &mut sent, notes.join("; "), send);
    if cut { ControlFlow::Break(()) } else { ended }
}

/// All boots in the interval, each with its own context and process metadata.
pub fn load(root: &Path, from_ms: u64, to_ms: u64) -> Vec<(Context, Recording)> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut boots: Vec<(Context, Recording)> = entries
        .flatten()
        .filter_map(|entry| {
            let dir = entry.path();
            let context = Context::parse(&fs::read_to_string(dir.join(CONTEXT_FILE)).ok()?)?;
            let recording = mon_recorder::load(&dir, from_ms, to_ms);
            (!recording.frames.is_empty()).then_some((context, recording))
        })
        .collect();
    boots.sort_by_key(|(_, recording)| recording.frames.first().map_or(0, |frame| frame.time_ms));
    boots
}

#[cfg(test)]
mod tests {
    use mon_model::{Frame, ProcKey, ProcMeta, ProcUsage};

    use super::*;

    fn context(boot: &str) -> Context {
        Context {
            boot_id: boot.to_string(),
            boot_time_s: Some(1_700_000_000),
            os: "Ubuntu 26.04 LTS".to_string(),
            clock_ticks: 100,
            page_size: 4096,
            capabilities: mon_platform_linux::snapshot::CAPABILITIES,
        }
    }

    fn temp(tag: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("mon-runner-rec-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        root
    }

    fn record(recorder: &mut BootRecorder, time_ms: u64, name: &str) {
        let key = ProcKey {
            pid: 200,
            start_time: 500,
        };
        let frame = Frame {
            time_ms,
            interval_s: 1.0,
            usage: vec![(
                key,
                ProcUsage {
                    cpu_percent: 50.0,
                    ..ProcUsage::default()
                },
            )],
            ..Frame::default()
        };
        recorder
            .record(
                &frame,
                |_| {
                    Some(ProcMeta {
                        key,
                        parent: None,
                        parent_pid: 1,
                        name: name.to_string(),
                        session: 0,
                        command: None,
                        directory: None,
                        inherited: Default::default(),
                    })
                },
                |_| Vec::new(),
            )
            .unwrap();
    }

    #[test]
    fn the_context_round_trips_and_names_what_is_missing() {
        let context = context("6f1c3d1e-0000-4000-8000-000000000001");
        assert_eq!(Context::parse(&context.to_text()), Some(context.clone()));
        assert!(missing(&context.capabilities).contains(&"response_time"));
        assert!(!missing(&context.capabilities).contains(&"recordings"));
        assert_eq!(
            Context::parse(&context.to_text().replace("format=1", "format=2")),
            None
        );
    }

    #[test]
    fn two_boots_with_the_same_process_key_stay_apart() {
        let root = temp("boots");
        let hour = 3600 * 1000;
        let now = 1000 * hour;
        {
            let mut first =
                BootRecorder::open(&root, &context("boot-a"), now, 24 * hour, u64::MAX).unwrap();
            record(&mut first, now, "first-boot");
        }
        {
            let mut second =
                BootRecorder::open(&root, &context("boot-b"), now + hour, 24 * hour, u64::MAX)
                    .unwrap();
            record(&mut second, now + hour, "second-boot");
        }
        let boots = load(&root, now - hour, now + 2 * hour);
        assert_eq!(boots.len(), 2);
        let name_in = |index: usize| {
            let (context, recording) = &boots[index];
            let key = recording.frames[0].usage[0].0;
            (context.boot_id.clone(), recording.metas[&key].name.clone())
        };
        assert_eq!(name_in(0), ("boot-a".to_string(), "first-boot".to_string()));
        assert_eq!(
            name_in(1),
            ("boot-b".to_string(), "second-boot".to_string())
        );
        let overview = overview(&root);
        assert_eq!(overview.len(), 2);
        assert!(overview[0].starts_with("boot boot-a | Ubuntu 26.04 LTS | 1 frames"));
        // Expired boots disappear on the next open.
        let _third = BootRecorder::open(
            &root,
            &context("boot-c"),
            now + 30 * hour,
            24 * hour,
            u64::MAX,
        )
        .unwrap();
        assert!(!root.join("boot-a").exists() && !root.join("boot-b").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_earlier_boot_expires_while_the_runner_keeps_running() {
        let root = temp("boot-expiry");
        let hour = 3600 * 1000;
        let now = 1000 * hour;
        {
            let mut first =
                BootRecorder::open(&root, &context("boot-a"), now, 24 * hour, u64::MAX).unwrap();
            record(&mut first, now, "first-boot");
        }
        let mut second =
            BootRecorder::open(&root, &context("boot-b"), now + hour, 24 * hour, u64::MAX).unwrap();
        record(&mut second, now + hour, "second-boot");
        assert!(
            root.join("boot-a").exists(),
            "noch innerhalb der Aufbewahrung"
        );
        // The same run, 26 hours later.
        record(&mut second, now + 26 * hour, "second-boot");
        assert!(
            !root.join("boot-a").exists(),
            "verfällt im laufenden Betrieb"
        );
        assert!(root.join("boot-b").exists());
        second.flush().unwrap();
        drop(second);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn earlier_boots_count_against_the_size_limit() {
        let root = temp("boot-size");
        let hour = 3600 * 1000;
        let now = 1000 * hour;
        fs::create_dir_all(root.join("old")).unwrap();
        fs::write(
            root.join("old").join(CONTEXT_FILE),
            context("old").to_text(),
        )
        .unwrap();
        fs::write(
            root.join("old").join(format!("{:010}.monrec", now / hour)),
            vec![0; 6000],
        )
        .unwrap();
        // The previous boot exceeds half the 8,000-byte budget and must go.
        let _recorder = BootRecorder::open(&root, &context("new"), now, 24 * hour, 8000).unwrap();
        assert!(!root.join("old").exists());
        assert!(root.join("new").join(CONTEXT_FILE).is_file());
        // A boot ID containing path separators must stay under the root directory.
        assert_eq!(boot_dir(&root, "../../etc"), root.join("etc"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_full_period_is_read_in_small_chunks() {
        let root = temp("history-budget");
        let base = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64
            / 3_600_000
            * 3_600_000;
        {
            let mut recorder = BootRecorder::open(
                &root,
                &context("boot-budget"),
                base,
                24 * 3_600_000,
                1 << 30,
            )
            .unwrap();
            let mut frame = Frame {
                interval_s: 1.0,
                usage: (0..500)
                    .map(|pid| (ProcKey { pid, start_time: 1 }, ProcUsage::default()))
                    .collect(),
                ..Frame::default()
            };
            for second in 0..1800 {
                frame.time_ms = base + second * 1000;
                recorder.record(&frame, |_| None, |_| Vec::new()).unwrap();
            }
            recorder.flush().unwrap();
        }
        let (mut frames, mut largest) = (0, 0);
        history(
            &root,
            base,
            base + 1_800_000,
            false,
            &mut |chunk| {
                frames += chunk.frames.len();
                largest = largest.max(mon_wire::convert::history_footprint(&chunk));
                ControlFlow::Continue(())
            },
            &|| true,
        );
        fs::remove_dir_all(root).unwrap();
        assert_eq!(frames, 1800);
        // Thirty minutes with 500 processes exceed 70 MB in total, but each chunk stays small.
        assert!(largest < 2 * 1024 * 1024, "ein Teil hat {largest} Bytes");
    }

    /// With many processes per tick, both byte and tick limits apply.
    /// The programs that prove an agent are idle or gone, so no tick names them. One of them is
    /// recorded only after the first chunk was sent.
    #[test]
    fn history_brings_what_proves_the_agent_of_a_program() {
        use mon_collect::catalog::{Catalog, Platform};
        use mon_collect::tree::owner_of;

        let root = temp("evidence");
        let key = |pid: u32| ProcKey {
            pid,
            start_time: u64::from(pid),
        };
        let meta = |pid: u32, parent: Option<u32>, name: &str, session: bool| ProcMeta {
            key: key(pid),
            parent: parent.map(key),
            parent_pid: parent.unwrap_or(0),
            name: name.to_string(),
            session: 0,
            command: None,
            directory: None,
            inherited: mon_model::Inherited {
                sessions: session
                    .then(|| mon_model::AgentSession {
                        agent: "claude".to_string(),
                        id: "session-0001".to_string(),
                    })
                    .into_iter()
                    .collect(),
                partial: false,
            },
        };
        let mut catalog = Catalog::for_platform(Platform::Linux);
        catalog.insert(meta(1, None, "systemd", false));
        catalog.insert(meta(20, Some(1), "node", true));
        let start = 500 * 3600 * 1000;
        let mut recorder =
            BootRecorder::open(&root, &context("boot"), start, u64::MAX / 2, u64::MAX).unwrap();
        for tick in 0..50 {
            if tick == 30 {
                catalog.insert(meta(10, Some(1), "claude", false));
                catalog.insert(meta(11, Some(10), "bash", true));
            }
            let frame = Frame {
                time_ms: start + tick * 1000,
                interval_s: 1.0,
                usage: vec![(key(20), ProcUsage::default())],
                ..Frame::default()
            };
            recorder
                .record(
                    &frame,
                    |key| catalog.get(key).cloned(),
                    |key| catalog.evidence(key),
                )
                .unwrap();
        }
        recorder.flush().unwrap();

        let mut received = Catalog::for_platform(Platform::Linux);
        let mut count = 0;
        history(
            &root,
            start,
            start + 60_000,
            false,
            &mut |chunk| {
                for meta in chunk.metas {
                    count += 1;
                    received.insert(meta);
                }
                ControlFlow::Continue(())
            },
            &|| true,
        );
        assert_eq!(count, 4, "jeder Prozess einmal");
        assert_eq!(owner_of(key(20), &received).unwrap().key, key(10));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn chunks_are_bounded_in_bytes_with_many_processes() {
        let root = temp("history-wide");
        let base = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64
            / 3_600_000
            * 3_600_000;
        {
            let mut recorder =
                BootRecorder::open(&root, &context("boot-wide"), base, 24 * 3_600_000, 1 << 30)
                    .unwrap();
            let mut frame = Frame {
                interval_s: 1.0,
                // Each tick is just under the chunk limit.
                usage: (0..12_000)
                    .map(|pid| (ProcKey { pid, start_time: 1 }, ProcUsage::default()))
                    .collect(),
                ..Frame::default()
            };
            for second in 0..60 {
                frame.time_ms = base + second * 1000;
                recorder
                    .record(
                        &frame,
                        |key| {
                            Some(ProcMeta {
                                key: *key,
                                parent: None,
                                parent_pid: 1,
                                name: "worker".to_string(),
                                session: 0,
                                command: Some("x".repeat(200)),
                                directory: None,
                                inherited: Default::default(),
                            })
                        },
                        |_| Vec::new(),
                    )
                    .unwrap();
            }
            recorder.flush().unwrap();
        }
        let (mut frames, mut metas, mut largest) = (0, 0, 0);
        history(
            &root,
            base,
            base + 1_800_000,
            false,
            &mut |chunk| {
                frames += chunk.frames.len();
                metas += chunk.metas.len();
                largest = largest.max(mon_wire::convert::history_footprint(&chunk));
                ControlFlow::Continue(())
            },
            &|| true,
        );
        fs::remove_dir_all(root).unwrap();
        assert_eq!((frames, metas), (60, 12_000));
        assert!(
            largest <= mon_wire::convert::MAX_PART_FOOTPRINT,
            "ein Teil hat {largest} Bytes"
        );
    }

    #[test]
    fn history_answers_per_boot_with_minutes_or_ticks_and_their_names() {
        let root = temp("history");
        let base = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64
            / 3_600_000
            * 3_600_000;
        for (boot, offset) in [("boot-a", 0u64), ("boot-b", 120_000)] {
            let mut recorder =
                BootRecorder::open(&root, &context(boot), base, 24 * 3_600_000, 1 << 30).unwrap();
            for second in 0..30 {
                record(&mut recorder, base + offset + second * 1000, boot);
            }
            recorder.flush().unwrap();
        }
        let collect = |from, to, overview| {
            let mut chunks = Vec::new();
            history(
                &root,
                from,
                to,
                overview,
                &mut |chunk| {
                    chunks.push(chunk);
                    ControlFlow::Continue(())
                },
                &|| true,
            );
            chunks
        };
        let overview = collect(base, base + 3_600_000, true);
        assert_eq!(overview.len(), 2, "je Systemstart ein Teil");
        assert_eq!(overview[0].boot_id, "boot-a");
        assert_eq!(overview[1].boot_id, "boot-b");
        assert!(overview[0].frames.is_empty());
        assert_eq!(overview[0].buckets.len(), 1);
        assert_eq!(overview[1].buckets[0].time_ms, base + 120_000);
        let period = collect(base, base + 60_000, false);
        assert!(
            period.iter().all(|chunk| chunk.boot_id == "boot-a"),
            "boot-b liegt außerhalb"
        );
        assert_eq!(period.len(), 2, "Teile zu {CHUNK_FRAMES} Takten");
        assert_eq!(
            period.iter().map(|chunk| chunk.frames.len()).sum::<usize>(),
            30
        );
        // Send metadata only once, in the first chunk that needs it.
        assert_eq!(period[0].metas.len(), 1);
        assert_eq!(period[0].metas[0].name, "boot-a");
        assert!(period[1].metas.is_empty());
        assert!(collect(base + 7_200_000, base + 7_300_000, false).is_empty());
        let mut none = 0;
        history(
            &root.join("missing"),
            base,
            base + 1,
            true,
            &mut |_| {
                none += 1;
                ControlFlow::Continue(())
            },
            &|| true,
        );
        assert_eq!(none, 0);
        // Stop reading immediately if the receiver stops or cancels the request.
        for (stop, wanted, expected) in [(true, true, 1), (false, false, 0)] {
            let mut chunks = 0;
            history(
                &root,
                base,
                base + 3_600_000,
                false,
                &mut |_| {
                    chunks += 1;
                    if stop {
                        ControlFlow::Break(())
                    } else {
                        ControlFlow::Continue(())
                    }
                },
                &|| wanted,
            );
            assert_eq!(chunks, expected);
        }
        fs::remove_dir_all(root).unwrap();
    }
}
