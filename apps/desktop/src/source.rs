//! Machines whose measurements the app displays.
//!
//! Pages read `app.data` and the other view fields on `App` for the selected machine. Store
//! inactive views here and swap them on selection changes. This isolates selections, timestamps and
//! caches without requiring every page to track a source.
//!
//! Process actions and local file access require [`Local`], available only while viewing this
//! machine. Only this module calls process APIs.

use std::collections::{HashMap, HashSet};

use crate::platform::{actions, procinfo};
use mon_collect::tree::Node;
use mon_model::{BootId, Capabilities, ProcKey, SourceId, SourceInfo};

use crate::app::{App, Page};
use crate::data::Data;
use crate::history::IncidentState;
use crate::processes::RowOrder;

/// Proof that the current view shows the local machine. Required for local process and file access.
/// Only this module can create it.
///
/// The proof borrows the app, preventing machine switches during its lifetime. It cannot be copied
/// or saved for later.
pub struct Local<'a> {
    app: &'a App,
}

/// Machine and boot that produced the data. Only this module can create this identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Origin {
    source: SourceId,
    boot: BootId,
}

impl Origin {
    fn of(info: &SourceInfo) -> Self {
        Self {
            source: info.id,
            boot: info.boot,
        }
    }
}

/// A node paired with its source by [`Data::pick`] when it leaves its dataset. Selections, context
/// menus and deferred commands carry only these nodes. Only nodes from the displayed data can be
/// selected or targeted. Callers must pass `pick` a node from its own dataset. The type cannot
/// enforce this.
#[derive(Clone, Debug)]
pub struct Picked {
    origin: Option<Origin>,
    node: Node,
}

impl std::ops::Deref for Picked {
    type Target = Node;

    fn deref(&self) -> &Node {
        &self.node
    }
}

impl Data {
    /// Attach this dataset's origin to a node just read from it. Never pass a node from another
    /// dataset.
    pub fn pick(&self, node: &Node) -> Picked {
        Picked {
            origin: self.origin(),
            node: node.clone(),
        }
    }
}

/// Process targeted by an action, including the machine and boot where it was displayed. Only
/// [`App::targets_of`] can create a target from a [`Picked`] node. The target retains that origin
/// across machine switches.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Target {
    source: SourceId,
    boot: BootId,
    key: ProcKey,
}

impl Target {
    pub fn key(&self) -> ProcKey {
        self.key
    }
}

/// A local process eligible for actions. Only [`Local::process`] can create it. Its lifetime is
/// bound to the proof, so it cannot survive a machine switch.
pub struct LocalProcess<'a> {
    key: ProcKey,
    _local: std::marker::PhantomData<&'a App>,
}

/// Local process key for icon and file metadata caches. Insufficient for process actions.
pub struct LocalKey<'a> {
    key: ProcKey,
    _local: std::marker::PhantomData<&'a App>,
}

impl LocalKey<'_> {
    pub fn key(&self) -> ProcKey {
        self.key
    }

    /// Executable path, available only while the PID still identifies this exact process.
    pub fn image_path(&self) -> Option<String> {
        procinfo::is_same_process(self.key)
            .then(|| procinfo::image_path(self.key.pid))
            .flatten()
    }
}

impl<'a> Local<'a> {
    fn knows(&self, key: ProcKey) -> bool {
        let data = &self.app.data;
        data.live_usage.contains_key(&key)
            || data.live.contains(&key)
            || data.source_catalog().contains(&key)
    }

    /// Return the process only if the target was selected on this machine during this boot and
    /// still exists here. PID and start time alone cannot establish origin. Check the target's
    /// source stamp and ask the OS to verify identity.
    pub fn process(&self, target: &Target) -> Option<LocalProcess<'a>> {
        let from_here = target.source.is_local() && target.boot == self.app.source().boot;
        (from_here && self.knows(target.key) && procinfo::is_same_process(target.key)).then_some(
            LocalProcess {
                key: target.key,
                _local: std::marker::PhantomData,
            },
        )
    }

    /// Create icon and file metadata cache keys only for processes from local data.
    pub fn cache_key(&self, key: ProcKey) -> Option<LocalKey<'a>> {
        self.knows(key).then_some(LocalKey {
            key,
            _local: std::marker::PhantomData,
        })
    }

    /// Background processes in this session, for older versions that ignore shutdown requests.
    #[cfg(windows)]
    pub fn background_recorders(&self) -> BackgroundRecorders {
        let session = mon_ipc::session_of(std::process::id());
        let catalog = self.app.data.source_catalog();
        let keys = self
            .app
            .data
            .live
            .iter()
            .filter(|key| {
                catalog.get(key).is_some_and(|meta| {
                    meta.name.eq_ignore_ascii_case("collectord.exe") && meta.session == session
                })
            })
            .copied()
            .collect();
        BackgroundRecorders(keys)
    }

    /// Open the directory or a file's parent directory in the file manager.
    #[cfg(target_os = "linux")]
    pub fn show_in_explorer(&self, path: &str, select: bool) {
        let path = std::path::Path::new(path);
        let folder = if select || path.is_file() {
            path.parent().unwrap_or(path)
        } else {
            path
        };
        let _ = std::process::Command::new("xdg-open")
            .arg(folder)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }

    /// Show a local directory or file in Explorer.
    #[cfg(windows)]
    pub fn show_in_explorer(&self, path: &str, select: bool) {
        use std::os::windows::process::CommandExt;
        let mut command = std::process::Command::new("explorer.exe");
        if select {
            // Explorer requires this exact syntax with no space after the comma.
            command.raw_arg(format!("/select,\"{path}\""));
        } else {
            command.arg(path);
        }
        let _ = command.spawn();
    }
}

/// Local background processes that may need termination during restart. Can move to a worker
/// thread. Verify each process again before terminating it.
#[cfg(windows)]
pub struct BackgroundRecorders(Vec<ProcKey>);

#[cfg(windows)]
impl BackgroundRecorders {
    /// Request a buffer flush, then terminate any remaining processes. Return whether any were
    /// terminated.
    pub fn end(self) -> bool {
        crate::platform::instance::request_flush();
        std::thread::sleep(std::time::Duration::from_secs(1));
        let mut ended = false;
        for key in self.0 {
            if procinfo::is_same_process(key) && actions::terminate(key).is_ok() {
                ended = true;
            }
        }
        ended
    }
}

/// Throttling is Windows-only. Linux lacks priority changes through a stable process handle and
/// requires root to restore priority.
pub const CAN_THROTTLE: bool = cfg!(windows);

/// Action on a local process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Throttle,
    Unthrottle,
    Suspend,
    Resume,
    Terminate,
}

impl LocalProcess<'_> {
    pub fn apply(&self, action: Action) -> Result<(), String> {
        match action {
            Action::Throttle => actions::throttle(self.key),
            Action::Unthrottle => actions::unthrottle(self.key),
            Action::Suspend => actions::suspend(self.key),
            Action::Resume => actions::resume(self.key),
            Action::Terminate => actions::terminate(self.key),
        }
    }
}

/// State that travels with each machine when switching views.
#[derive(Default)]
pub struct View {
    pub data: Data,
    pub selection: Option<Picked>,
    pub selection_path: Option<(ProcKey, Option<String>)>,
    pub cursor_ms: Option<u64>,
    pub frozen_end_ms: Option<u64>,
    pub incidents: IncidentState,
    pub top_orders: HashMap<Page, RowOrder>,
    pub expanded: HashSet<String>,
    pub drive: Option<String>,
    pub gpu: Option<usize>,
    pub throttled: HashSet<ProcKey>,
    pub suspended: HashSet<ProcKey>,
    pub filter: String,
    pub order: RowOrder,
}

impl View {
    /// View of another machine. Derive incidents only from its in-memory data. Never use local
    /// recordings.
    fn remote(info: &SourceInfo, mut data: Data) -> Self {
        data.bind(Origin::of(info));
        let mut view = Self {
            data,
            ..Self::default()
        };
        view.incidents.use_demo(&view.data);
        view
    }
}

pub struct Sources {
    infos: Vec<SourceInfo>,
    active: SourceId,
    parked: HashMap<SourceId, View>,
}

impl Sources {
    pub fn new(local: SourceInfo) -> Self {
        debug_assert!(local.is_local());
        Self {
            infos: vec![local],
            active: SourceId::LOCAL,
            parked: HashMap::new(),
        }
    }

    pub fn infos(&self) -> &[SourceInfo] {
        &self.infos
    }

    pub fn active(&self) -> &SourceInfo {
        self.info(self.active).unwrap_or(&self.infos[0])
    }

    pub fn info(&self, id: SourceId) -> Option<&SourceInfo> {
        self.infos.iter().find(|info| info.id == id)
    }

    /// Replace the description without changing the view to simulate reboots.
    #[cfg(test)]
    pub fn replace_for_test(&mut self, info: SourceInfo) {
        if let Some(known) = self.infos.iter_mut().find(|known| known.id == info.id) {
            *known = info;
        }
    }

    /// Update a known source's description. Return `true` on reboot because previous PIDs and start
    /// times are now invalid.
    fn update(&mut self, info: SourceInfo) -> bool {
        match self.infos.iter_mut().find(|known| known.id == info.id) {
            Some(known) => {
                let rebooted = known.boot != info.boot;
                *known = info;
                rebooted
            }
            None => false,
        }
    }
}

/// Local machine description. Tests skip slow device name lookups.
#[cfg(target_os = "linux")]
pub fn local_info(hardware: bool) -> SourceInfo {
    use crate::platform::system;
    let now_s = mon_runtime::now_ms() / 1000;
    let boot_s = now_s.saturating_sub(system::uptime_seconds());
    let gpu_names: Vec<String> = hardware
        .then(system::gpu_name)
        .flatten()
        .into_iter()
        .collect();
    SourceInfo {
        id: SourceId::LOCAL,
        name: system::host_name().unwrap_or_else(|| "This computer".to_string()),
        os: system::os_name(),
        boot: BootId(boot_s / 10 * 10),
        capabilities: Capabilities {
            gpu: !gpu_names.is_empty(),
            sensors: hardware && system::has_sensors(),
            // The app performs storage analysis itself.
            storage_scan: true,
            ..mon_platform_linux::snapshot::CAPABILITIES
        },
        cpu_name: hardware.then(system::cpu_name).flatten(),
        gpu_names,
    }
}

/// Local machine description. Tests skip slow device name lookups.
#[cfg(windows)]
pub fn local_info(hardware: bool) -> SourceInfo {
    let now_s = mon_runtime::now_ms() / 1000;
    let boot_s = now_s.saturating_sub(crate::platform::system::uptime_seconds());
    SourceInfo {
        id: SourceId::LOCAL,
        name: std::env::var("COMPUTERNAME").unwrap_or_else(|_| "This computer".to_string()),
        os: "Windows".to_string(),
        // Round down to ten seconds to reduce false reboot detections from timing jitter.
        boot: BootId(boot_s / 10 * 10),
        capabilities: Capabilities::ALL,
        cpu_name: hardware.then(crate::platform::system::cpu_name).flatten(),
        // Use the same order as the collector's values.
        gpu_names: if hardware {
            crate::platform::gpu::Adapters::open().names()
        } else {
            Vec::new()
        },
    }
}

impl App {
    /// Proof of local access while this machine is displayed.
    pub fn local(&self) -> Option<Local<'_>> {
        self.shows_local().then_some(Local { app: self })
    }

    /// Allow reading local recordings and drives only when displaying the local source. Check
    /// source identity independently of capabilities reported by other machines.
    pub fn shows_local(&self) -> bool {
        self.sources.active.is_local()
    }

    pub fn source(&self) -> &SourceInfo {
        self.sources.active()
    }

    /// Only nodes from the displayed machine and boot can be selected, refreshed in details or
    /// targeted.
    pub fn shows_origin_of(&self, picked: &Picked) -> bool {
        picked.origin.is_some_and(|origin| {
            origin == Origin::of(self.source()) && self.data.origin() == Some(origin)
        })
    }

    /// Bind the local data to this machine once at startup.
    pub(crate) fn bind_local(&mut self) {
        let origin = Origin::of(&self.sources.infos[0]);
        self.local_data_mut().bind(origin);
    }

    /// Build targets from a node's members only while viewing their source machine. Exclude
    /// protected system processes and return their count.
    pub fn targets_of(&self, picked: &Picked) -> (Vec<Target>, usize) {
        let Some(origin) = picked.origin.filter(|_| self.shows_origin_of(picked)) else {
            return (Vec::new(), 0);
        };
        let catalog = self.data.source_catalog();
        let mut allowed = Vec::new();
        let mut blocked = 0;
        for key in &picked.members {
            let name = catalog.get(key).map_or("", |meta| meta.name.as_str());
            if actions::is_protected(name, key.pid) {
                blocked += 1;
            } else {
                allowed.push(Target {
                    source: origin.source,
                    boot: origin.boot,
                    key: *key,
                });
            }
        }
        (allowed, blocked)
    }

    /// Register a source with its data. For an existing source, update only the description.
    pub fn add_source(&mut self, info: SourceInfo, data: Data) {
        if self.sources.info(info.id).is_some() {
            self.update_source(info);
            return;
        }
        let id = info.id;
        let view = View::remote(&info, data);
        self.sources.infos.push(info);
        self.sources.parked.insert(id, view);
    }

    /// Update a known source's description, for example after a reboot.
    pub fn update_source(&mut self, info: SourceInfo) {
        let id = info.id;
        // The local machine cannot reboot within this app session.
        if !id.is_local() && self.sources.update(info.clone()) {
            self.replace_view(&info);
        }
    }

    /// Discard a remote source's displayed snapshot, for example after a new baseline.
    pub fn reset_source(&mut self, id: SourceId) {
        if let Some(info) = self
            .sources
            .info(id)
            .filter(|info| !info.is_local())
            .cloned()
        {
            self.replace_view(&info);
        }
    }

    fn replace_view(&mut self, info: &SourceInfo) {
        let fresh = View::remote(info, Data::default());
        if info.id == self.sources.active {
            self.restore(fresh);
            self.kill_request = None;
        } else {
            self.sources.parked.insert(info.id, fresh);
        }
    }

    /// Switch machines and dismiss pending prompts to prevent actions on the wrong machine.
    pub fn switch_source(&mut self, id: SourceId) {
        if id == self.sources.active || self.sources.info(id).is_none() {
            return;
        }
        let current = self.park();
        let previous = std::mem::replace(&mut self.sources.active, id);
        self.sources.parked.insert(previous, current);
        let next = self.sources.parked.remove(&id).unwrap_or_default();
        self.restore(next);
        self.kill_request = None;
        self.palette = None;
        self.recordings.selected = false;
    }

    /// Local data even while another machine is displayed. Capture and local settings always use
    /// this dataset.
    pub fn local_data(&self) -> &Data {
        if self.sources.active.is_local() {
            &self.data
        } else {
            self.sources
                .parked
                .get(&SourceId::LOCAL)
                .map_or(&self.data, |view| &view.data)
        }
    }

    /// Read a machine's data whether its view is active or stored.
    pub fn data_of(&self, id: SourceId) -> Option<&Data> {
        if id == self.sources.active {
            Some(&self.data)
        } else {
            self.sources.parked.get(&id).map(|view| &view.data)
        }
    }

    /// Access a machine's data whether its view is active or stored.
    pub fn data_of_mut(&mut self, id: SourceId) -> Option<&mut Data> {
        if id == self.sources.active {
            Some(&mut self.data)
        } else {
            self.sources.parked.get_mut(&id).map(|view| &mut view.data)
        }
    }

    pub fn local_data_mut(&mut self) -> &mut Data {
        if self.sources.active.is_local() {
            &mut self.data
        } else {
            &mut self.sources.parked.entry(SourceId::LOCAL).or_default().data
        }
    }

    fn park(&mut self) -> View {
        View {
            data: std::mem::take(&mut self.data),
            selection: self.selection.take(),
            selection_path: self.selection_path.take(),
            cursor_ms: self.cursor_ms.take(),
            frozen_end_ms: self.frozen_end_ms.take(),
            incidents: std::mem::take(&mut self.incidents),
            top_orders: std::mem::take(&mut self.top_orders),
            expanded: std::mem::take(&mut self.expanded),
            drive: self.drive.take(),
            gpu: self.gpu.take(),
            throttled: std::mem::take(&mut self.throttled),
            suspended: std::mem::take(&mut self.suspended),
            filter: std::mem::take(&mut self.filter),
            order: std::mem::take(&mut self.order),
        }
    }

    fn restore(&mut self, view: View) {
        self.data = view.data;
        self.selection = view.selection;
        self.selection_path = view.selection_path;
        self.cursor_ms = view.cursor_ms;
        self.frozen_end_ms = view.frozen_end_ms;
        self.incidents = view.incidents;
        self.top_orders = view.top_orders;
        self.expanded = view.expanded;
        self.drive = view.drive;
        self.gpu = view.gpu;
        self.throttled = view.throttled;
        self.suspended = view.suspended;
        self.filter = view.filter;
        self.order = view.order;
    }
}

/// Second demo machine with the same PIDs as the local demo. Tests that selections, caches and
/// actions stay isolated.
pub fn demo_remote() -> (SourceInfo, Data) {
    let mut data = Data::default();
    crate::demo::fill(&mut data);
    let info = SourceInfo {
        id: SourceId(1),
        name: "build-server".to_string(),
        os: "Ubuntu 24.04".to_string(),
        boot: BootId(1),
        capabilities: Capabilities {
            response_time: false,
            gpu: false,
            sensors: false,
            net_per_process: false,
            private_working_set: false,
            storage_scan: false,
            recordings: false,
        },
        cpu_name: Some("Demo CPU, 16 threads".to_string()),
        gpu_names: Vec::new(),
    };
    (info, data)
}
