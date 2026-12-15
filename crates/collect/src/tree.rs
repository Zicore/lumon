//! Groups a flat process list into agents, programs and services.

use std::collections::{HashMap, HashSet};

use mon_model::{ProcKey, ProcMeta, ProcUsage};

use crate::catalog::{Catalog, agent_name, display_name};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NodeKind {
    Agent,
    Application,
    System,
    /// The process outlived its parent or its parent is unknown.
    Orphan,
    /// One process or a group of similar processes under a root.
    Process,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub kind: NodeKind,
    pub label: String,
    /// Number of siblings grouped together, or 1 for a single process.
    pub count: u32,
    /// Representative process for details and actions.
    pub key: ProcKey,
    /// All processes in this subtree, including the node itself.
    pub members: Vec<ProcKey>,
    /// Total usage across all members.
    pub usage: ProcUsage,
    pub children: Vec<Node>,
}

/// Ignore small values when sorting to keep rows from jumping around.
fn sort_weight(usage: &ProcUsage) -> f32 {
    usage.cpu_percent + usage.private_bytes as f32 / (64.0 * 1024.0 * 1024.0 * 1024.0)
}

fn add_usage(total: &mut ProcUsage, other: &ProcUsage) {
    total.cpu_percent += other.cpu_percent;
    total.read_bytes_per_s += other.read_bytes_per_s;
    total.write_bytes_per_s += other.write_bytes_per_s;
    total.hard_faults_per_s += other.hard_faults_per_s;
    total.private_bytes += other.private_bytes;
    total.private_working_set += other.private_working_set;
    total.ready_threads += other.ready_threads;
    total.threads += other.threads;
    total.gpu_percent += other.gpu_percent;
    total.gpu_memory_bytes += other.gpu_memory_bytes;
    total.net_received_per_s += other.net_received_per_s;
    total.net_sent_per_s += other.net_sent_per_s;
}

/// Maximum depth for separate child rows. Fold deeper descendants into the node so arbitrarily long
/// parent chains from external sources cannot exhaust the stack.
const MAX_DEPTH: usize = 64;

struct Builder<'a> {
    catalog: &'a Catalog,
    usage: &'a HashMap<ProcKey, ProcUsage>,
    children: HashMap<ProcKey, Vec<ProcKey>>,
}

impl Builder<'_> {
    fn usage_of(&self, key: &ProcKey) -> ProcUsage {
        self.usage.get(key).copied().unwrap_or_default()
    }

    fn name_of(&self, key: &ProcKey) -> &str {
        self.catalog
            .get(key)
            .map_or("", |meta| display_name(&meta.name))
    }

    /// Collect all remaining descendants without recursion or separate nodes.
    fn descendants(&self, key: ProcKey, members: &mut Vec<ProcKey>, usage: &mut ProcUsage) {
        let mut pending: Vec<ProcKey> = self.children.get(&key).cloned().unwrap_or_default();
        while let Some(child) = pending.pop() {
            members.push(child);
            add_usage(usage, &self.usage_of(&child));
            pending.extend(self.children.get(&child).into_iter().flatten());
        }
    }

    fn build(&self, key: ProcKey, kind: NodeKind, label: String, depth: usize) -> Node {
        let mut members = vec![key];
        let mut usage = self.usage_of(&key);
        if depth >= MAX_DEPTH {
            self.descendants(key, &mut members, &mut usage);
            usage.cpu_percent = usage.cpu_percent.min(100.0);
            return Node {
                kind,
                label,
                count: 1,
                key,
                members,
                usage,
                children: Vec::new(),
            };
        }
        let mut raw_children: Vec<Node> = self
            .children
            .get(&key)
            .into_iter()
            .flatten()
            .map(|child| {
                self.build(
                    *child,
                    NodeKind::Process,
                    self.name_of(child).to_string(),
                    depth + 1,
                )
            })
            .collect();
        for child in &raw_children {
            members.extend_from_slice(&child.members);
            add_usage(&mut usage, &child.usage);
        }
        raw_children.sort_by(|left, right| left.label.cmp(&right.label));
        let mut children = group_siblings(raw_children);
        children.sort_by(|left, right| {
            sort_weight(&right.usage)
                .total_cmp(&sort_weight(&left.usage))
                .then_with(|| left.label.cmp(&right.label))
        });
        // Counter noise can push the total slightly above 100%.
        usage.cpu_percent = usage.cpu_percent.min(100.0);
        Node {
            kind,
            label,
            count: 1,
            key,
            members,
            usage,
            children,
        }
    }
}

/// Combines siblings with the same name into one row, e.g. `node ×23`.
fn group_siblings(sorted: Vec<Node>) -> Vec<Node> {
    let mut output: Vec<Node> = Vec::with_capacity(sorted.len());
    for node in sorted {
        match output.last_mut() {
            Some(last) if last.label == node.label => {
                last.count += node.count;
                last.members.extend_from_slice(&node.members);
                add_usage(&mut last.usage, &node.usage);
                last.children.extend(node.children);
            }
            _ => output.push(node),
        }
    }
    output
}

/// Builds roots in descending order of usage. Each process appears at most once even if `live`
/// contains duplicates. Work scales with the process count regardless of the shape of the parent
/// chains.
pub fn build_tree(
    live: &[ProcKey],
    catalog: &Catalog,
    usage: &HashMap<ProcKey, ProcUsage>,
) -> Vec<Node> {
    let live_set: HashSet<ProcKey> = live.iter().copied().collect();
    let mut children: HashMap<ProcKey, Vec<ProcKey>> = HashMap::new();
    let mut roots = Vec::new();
    let mut placed = HashSet::with_capacity(live_set.len());

    for key in live {
        if !placed.insert(*key) {
            continue;
        }
        let Some(meta) = catalog.get(key) else {
            continue;
        };
        match classify(meta, catalog, &live_set) {
            Placement::Child(parent) => children.entry(parent).or_default().push(*key),
            Placement::Root(kind) => roots.push((*key, kind)),
        }
    }

    let builder = Builder {
        catalog,
        usage,
        children,
    };
    let nodes: Vec<Node> = roots
        .into_iter()
        .map(|(key, kind)| {
            let label = root_label(key, kind, catalog);
            builder.build(key, kind, label, 0)
        })
        .collect();
    let mut nodes = group_sessions(nodes, catalog);
    distinguish_sessions(&mut nodes);

    nodes.sort_by(|left, right| {
        rank(left.kind)
            .cmp(&rank(right.kind))
            .then_with(|| sort_weight(&right.usage).total_cmp(&sort_weight(&left.usage)))
            .then_with(|| left.label.cmp(&right.label))
    });
    merge_system_roots(nodes)
}

/// Sort programs by load and put the operating system in its own row at the end.
fn rank(kind: NodeKind) -> u8 {
    match kind {
        NodeKind::System => 1,
        _ => 0,
    }
}

enum Placement {
    Child(ProcKey),
    Root(NodeKind),
}

fn classify(meta: &ProcMeta, catalog: &Catalog, live: &HashSet<ProcKey>) -> Placement {
    if catalog.is_system(meta) {
        return Placement::Root(NodeKind::System);
    }
    if agent_name(&meta.name, meta.command.as_deref()).is_some() && !under_agent(meta, catalog) {
        return Placement::Root(NodeKind::Agent);
    }
    if catalog.is_shell(meta) {
        return Placement::Root(NodeKind::System);
    }
    let Some(parent) = meta.parent else {
        // Unknown parent. This may be a program with an unknown launcher or an orphan.
        return Placement::Root(if had_agent_parent(meta, catalog) {
            NodeKind::Orphan
        } else {
            NodeKind::Application
        });
    };
    let Some(parent_meta) = catalog.get(&parent) else {
        return Placement::Root(NodeKind::Application);
    };
    if !live.contains(&parent) {
        return Placement::Root(if chain_has_agent(parent_meta, catalog) {
            NodeKind::Orphan
        } else {
            NodeKind::Application
        });
    }
    // Programs launched directly by a shell or system process stand alone, including services
    // started by systemd on Linux.
    if catalog.starts_programs(parent_meta) {
        return Placement::Root(NodeKind::Application);
    }
    Placement::Child(parent)
}

fn had_agent_parent(meta: &ProcMeta, catalog: &Catalog) -> bool {
    meta.parent
        .and_then(|parent| catalog.get(&parent))
        .is_some_and(|parent| chain_has_agent(parent, catalog))
}

fn under_agent(meta: &ProcMeta, catalog: &Catalog) -> bool {
    had_agent_parent(meta, catalog)
}

/// Searches ancestors for an agent, following links through processes that have exited.
fn chain_has_agent(meta: &ProcMeta, catalog: &Catalog) -> bool {
    let mut current = Some(meta);
    let mut steps = 0;
    while let Some(item) = current {
        if agent_name(&item.name, item.command.as_deref()).is_some() {
            return true;
        }
        steps += 1;
        if steps > 64 {
            return false;
        }
        current = item.parent.and_then(|parent| catalog.get(&parent));
    }
    false
}

fn root_label(key: ProcKey, kind: NodeKind, catalog: &Catalog) -> String {
    let Some(meta) = catalog.get(&key) else {
        return format!("PID {}", key.pid);
    };
    match kind {
        NodeKind::Agent => {
            let agent = agent_name(&meta.name, meta.command.as_deref())
                .map_or_else(|| program_label(key, &meta.name), str::to_string);
            // The working directory only hints at the project.
            match meta.directory.as_deref().and_then(project_name) {
                Some(project) => format!("{agent} · {project}"),
                None => agent,
            }
        }
        _ => program_label(key, &meta.name),
    }
}

/// Last path component, e.g. `api-service` in `C:\dev\api-service`.
pub fn project_name(directory: &str) -> Option<&str> {
    directory
        .trim_end_matches(['\\', '/'])
        .rsplit(['\\', '/'])
        .next()
        .filter(|name| !name.is_empty() && !name.ends_with(':'))
}

/// Infers the project directory from the working directory. Git worktrees under
/// `<project>/.worktrees/<name>` or `<project>/.claude/worktrees/<name>` belong to the project.
/// Skip hidden directories between the project and `worktrees`.
pub fn project_root(directory: &str) -> &str {
    let trimmed = directory.trim_end_matches(['\\', '/']);
    let parts: Vec<(usize, &str)> = trimmed
        .split(['\\', '/'])
        .scan(0, |offset, part| {
            let start = *offset;
            *offset += part.len() + 1;
            Some((start, part))
        })
        .collect();
    let Some(worktrees) = parts.iter().rposition(|(_, part)| {
        part.eq_ignore_ascii_case("worktrees") || part.eq_ignore_ascii_case(".worktrees")
    }) else {
        return trimmed;
    };
    parts[..worktrees]
        .iter()
        .rev()
        .find(|(_, part)| !part.is_empty() && !part.starts_with('.') && !part.ends_with(':'))
        .map_or(trimmed, |(start, part)| &trimmed[..start + part.len()])
}

/// Derives a grouping key and label such as `claude · api-service` from the session's working
/// directory. This is a hint about the project. Projects with identical names in different
/// locations remain separate.
pub fn agent_project(key: ProcKey, catalog: &Catalog) -> Option<(String, String)> {
    let meta = catalog.get(&key)?;
    let agent = agent_name(&meta.name, meta.command.as_deref())?;
    let root = project_root(meta.directory.as_deref()?);
    let name = project_name(root)?;
    // Windows paths are case-insensitive.
    let path = if root.contains('\\') || root.contains(':') {
        root.replace('\\', "/").to_lowercase()
    } else {
        root.to_string()
    };
    Some((format!("{agent}\n{path}"), format!("{agent} · {name}")))
}

/// One agent session with its working directory and PID, e.g. `claude · example · PID 4711`.
pub fn session_label(key: ProcKey, catalog: &Catalog) -> String {
    format!(
        "{} · PID {}",
        root_label(key, NodeKind::Agent, catalog),
        key.pid
    )
}

/// Groups sessions of the same agent in one project, including its worktrees, into a row such as
/// `claude · api-service ×3`. Each session retains its own processes and metrics below the row. The
/// oldest session represents the group even as load shifts between sessions.
fn group_sessions(nodes: Vec<Node>, catalog: &Catalog) -> Vec<Node> {
    let mut output = Vec::with_capacity(nodes.len());
    let mut order: Vec<String> = Vec::new();
    let mut projects: HashMap<String, (String, Vec<Node>)> = HashMap::new();
    for node in nodes {
        let project = (node.kind == NodeKind::Agent)
            .then(|| agent_project(node.key, catalog))
            .flatten();
        let Some((key, label)) = project else {
            output.push(node);
            continue;
        };
        projects
            .entry(key.clone())
            .or_insert_with(|| {
                order.push(key);
                (label, Vec::new())
            })
            .1
            .push(node);
    }
    for key in order {
        let Some((label, mut sessions)) = projects.remove(&key) else {
            continue;
        };
        if sessions.len() == 1 {
            output.append(&mut sessions);
            continue;
        }
        // Include the PID for every session, even one in the project root that would otherwise
        // share the group label.
        for session in &mut sessions {
            session.label = format!("{} · PID {}", session.label, session.key.pid);
        }
        sessions.sort_by(|left, right| {
            sort_weight(&right.usage)
                .total_cmp(&sort_weight(&left.usage))
                .then_with(|| left.label.cmp(&right.label))
        });
        let mut members = Vec::new();
        let mut usage = ProcUsage::default();
        for session in &sessions {
            members.extend_from_slice(&session.members);
            add_usage(&mut usage, &session.usage);
        }
        usage.cpu_percent = usage.cpu_percent.min(100.0);
        let representative = sessions
            .iter()
            .map(|session| session.key)
            .min_by_key(|key| (key.start_time, key.pid))
            .unwrap_or(sessions[0].key);
        output.push(Node {
            kind: NodeKind::Agent,
            label,
            count: sessions.len() as u32,
            key: representative,
            members,
            usage,
            children: sessions,
        });
    }
    output
}

/// Add PIDs to distinguish sessions with identical labels.
fn distinguish_sessions(nodes: &mut [Node]) {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for node in nodes.iter().filter(|node| node.kind == NodeKind::Agent) {
        *counts.entry(node.label.clone()).or_default() += 1;
    }
    for node in nodes.iter_mut() {
        if node.kind == NodeKind::Agent && counts.get(&node.label).is_some_and(|count| *count > 1) {
            node.label = format!("{} · PID {}", node.label, node.key.pid);
        }
    }
}

/// Processes that exited before capture may lack a name.
fn program_label(key: ProcKey, name: &str) -> String {
    if name.is_empty() {
        format!("PID {}", key.pid)
    } else {
        display_name(name).to_string()
    }
}

/// Show OS processes in one row with details underneath.
fn merge_system_roots(nodes: Vec<Node>) -> Vec<Node> {
    let (system, mut rest): (Vec<Node>, Vec<Node>) = nodes
        .into_iter()
        .partition(|node| node.kind == NodeKind::System);
    let Some(first) = system.first() else {
        return rest;
    };
    let mut merged = Node {
        kind: NodeKind::System,
        label: "System".to_string(),
        count: 1,
        key: first.key,
        members: Vec::new(),
        usage: ProcUsage::default(),
        children: Vec::new(),
    };
    let mut children: Vec<Node> = system;
    for node in &children {
        merged.members.extend_from_slice(&node.members);
        add_usage(&mut merged.usage, &node.usage);
    }
    children.sort_by(|left, right| left.label.cmp(&right.label));
    let mut grouped = group_siblings(children);
    grouped.sort_by(|left, right| {
        sort_weight(&right.usage)
            .total_cmp(&sort_weight(&left.usage))
            .then_with(|| left.label.cmp(&right.label))
    });
    merged.children = grouped;
    rest.push(merged);
    rest
}

/// Owner to which a process's usage is attributed, even after exit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Owner {
    pub key: ProcKey,
    pub label: String,
    pub kind: NodeKind,
}

/// Treat the operating system as a single owner.
pub const SYSTEM_OWNER: ProcKey = ProcKey {
    pid: 0,
    start_time: 0,
};

impl Owner {
    /// Owner for an exited process whose origin is unknown.
    pub fn unknown(name: &str) -> Self {
        // Derive a stable ID from the name to group processes with the same name.
        let hash = name.bytes().fold(0xcbf2_9ce4_8422_2325u64, |value, byte| {
            (value ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        });
        Self {
            key: ProcKey {
                pid: 0,
                start_time: hash,
            },
            label: display_name(name).to_string(),
            kind: NodeKind::Application,
        }
    }
}

/// Walk up the parent chain and choose the outermost agent, falling back to the highest program
/// below the shell or OS.
pub fn owner_of(key: ProcKey, catalog: &Catalog) -> Option<Owner> {
    let meta = catalog.get(&key)?;
    if catalog.is_system_owner(meta) {
        return Some(Owner {
            key: SYSTEM_OWNER,
            label: "System".to_string(),
            kind: NodeKind::System,
        });
    }
    let mut program = meta;
    let mut agent = agent_name(&meta.name, meta.command.as_deref()).map(|name| (key, name));
    let mut current = meta;
    let mut steps = 0;
    while let Some(parent) = current.parent.and_then(|parent| catalog.get(&parent)) {
        steps += 1;
        if steps > 64 || catalog.starts_programs(parent) {
            break;
        }
        if let Some(name) = agent_name(&parent.name, parent.command.as_deref()) {
            agent = Some((parent.key, name));
        }
        program = parent;
        current = parent;
    }
    if let Some((agent_key, name)) = agent {
        return Some(Owner {
            key: agent_key,
            label: name.to_string(),
            kind: NodeKind::Agent,
        });
    }
    Some(Owner {
        key: program.key,
        label: program_label(program.key, &program.name),
        kind: NodeKind::Application,
    })
}

/// Root process to which diagnostics attribute this process's usage.
pub fn root_index(nodes: &[Node]) -> HashMap<ProcKey, usize> {
    let mut index = HashMap::new();
    for (position, node) in nodes.iter().enumerate() {
        for member in &node.members {
            index.insert(*member, position);
        }
    }
    index
}

/// Include the PID to distinguish processes with the same name.
fn process_label(key: ProcKey, catalog: &Catalog) -> String {
    match catalog.get(&key) {
        Some(meta) if !display_name(&meta.name).is_empty() => {
            format!("{} · {}", display_name(&meta.name), key.pid)
        }
        _ => format!("PID {}", key.pid),
    }
}

fn process_kind(key: ProcKey, catalog: &Catalog) -> NodeKind {
    match catalog.get(&key) {
        Some(meta) if agent_name(&meta.name, meta.command.as_deref()).is_some() => NodeKind::Agent,
        Some(meta) if catalog.is_system(meta) => NodeKind::System,
        _ => NodeKind::Process,
    }
}

/// Ungrouped process tree with one row per process under its parent. Usage includes descendants. As
/// in [`build_tree`], each process appears at most once. Descendants beyond `MAX_DEPTH` contribute
/// to totals without separate rows.
pub fn build_process_tree(
    live: &[ProcKey],
    catalog: &Catalog,
    usage: &HashMap<ProcKey, ProcUsage>,
) -> Vec<Node> {
    let live_set: HashSet<ProcKey> = live.iter().copied().collect();
    let mut children: HashMap<ProcKey, Vec<ProcKey>> = HashMap::new();
    let mut roots = Vec::new();
    let mut placed = HashSet::with_capacity(live_set.len());
    for key in live {
        if !placed.insert(*key) {
            continue;
        }
        match catalog
            .get(key)
            .and_then(|meta| meta.parent)
            .filter(|parent| live_set.contains(parent) && parent != key)
        {
            Some(parent) => children.entry(parent).or_default().push(*key),
            None => roots.push(*key),
        }
    }
    let mut visited = HashSet::new();
    let mut nodes: Vec<Node> = roots
        .into_iter()
        .filter_map(|key| raw_node(key, catalog, usage, &children, &mut visited, 0))
        .collect();
    nodes.sort_by(|left, right| {
        sort_weight(&right.usage)
            .total_cmp(&sort_weight(&left.usage))
            .then_with(|| left.label.cmp(&right.label))
    });
    nodes
}

fn raw_node(
    key: ProcKey,
    catalog: &Catalog,
    usage: &HashMap<ProcKey, ProcUsage>,
    children: &HashMap<ProcKey, Vec<ProcKey>>,
    visited: &mut HashSet<ProcKey>,
    depth: usize,
) -> Option<Node> {
    // Guard against cycles caused by PID reuse.
    if !visited.insert(key) {
        return None;
    }
    let mut total = usage.get(&key).copied().unwrap_or_default();
    let mut members = vec![key];
    if depth >= MAX_DEPTH {
        // Include deeper descendants in totals without recursion or additional rows.
        let mut pending: Vec<ProcKey> = children.get(&key).cloned().unwrap_or_default();
        while let Some(child) = pending.pop() {
            if !visited.insert(child) {
                continue;
            }
            members.push(child);
            add_usage(&mut total, &usage.get(&child).copied().unwrap_or_default());
            pending.extend(children.get(&child).into_iter().flatten());
        }
        return Some(Node {
            kind: process_kind(key, catalog),
            label: process_label(key, catalog),
            count: 1,
            key,
            members,
            usage: total,
            children: Vec::new(),
        });
    }
    let mut nodes: Vec<Node> = children
        .get(&key)
        .into_iter()
        .flatten()
        .filter_map(|child| raw_node(*child, catalog, usage, children, visited, depth + 1))
        .collect();
    for node in &nodes {
        members.extend_from_slice(&node.members);
        add_usage(&mut total, &node.usage);
    }
    nodes.sort_by(|left, right| {
        sort_weight(&right.usage)
            .total_cmp(&sort_weight(&left.usage))
            .then_with(|| left.label.cmp(&right.label))
    });
    Some(Node {
        kind: process_kind(key, catalog),
        label: process_label(key, catalog),
        count: 1,
        key,
        members,
        usage: total,
        children: nodes,
    })
}

/// Flat list of individual processes, each shown at most once with its own usage.
pub fn build_flat(
    live: &[ProcKey],
    catalog: &Catalog,
    usage: &HashMap<ProcKey, ProcUsage>,
) -> Vec<Node> {
    let mut seen = HashSet::with_capacity(live.len());
    let mut nodes: Vec<Node> = live
        .iter()
        .filter(|key| seen.insert(**key))
        .map(|key| Node {
            kind: process_kind(*key, catalog),
            label: process_label(*key, catalog),
            count: 1,
            key: *key,
            members: vec![*key],
            usage: usage.get(key).copied().unwrap_or_default(),
            children: Vec::new(),
        })
        .collect();
    nodes.sort_by(|left, right| {
        sort_weight(&right.usage)
            .total_cmp(&sort_weight(&left.usage))
            .then_with(|| left.label.cmp(&right.label))
    });
    nodes
}

#[cfg(test)]
mod tests {
    use super::{NodeKind, build_tree, root_index};
    use crate::catalog::Catalog;
    use mon_model::{ProcKey, ProcMeta, ProcUsage};
    use std::collections::HashMap;

    fn key(pid: u32) -> ProcKey {
        ProcKey {
            pid,
            start_time: u64::from(pid),
        }
    }

    fn add(catalog: &mut Catalog, pid: u32, parent: Option<u32>, name: &str) {
        catalog.insert(ProcMeta {
            key: key(pid),
            parent: parent.map(key),
            parent_pid: parent.unwrap_or(0),
            name: name.to_string(),
            session: 1,
            command: None,
            directory: None,
        });
    }

    fn usage(pairs: &[(u32, f32)]) -> HashMap<ProcKey, ProcUsage> {
        pairs
            .iter()
            .map(|(pid, cpu)| {
                (
                    key(*pid),
                    ProcUsage {
                        cpu_percent: *cpu,
                        ..ProcUsage::default()
                    },
                )
            })
            .collect()
    }

    #[test]
    fn agent_sessions_show_their_project_and_stay_distinct() {
        let mut catalog = Catalog::default();
        for (pid, directory) in [
            (10, Some(r"C:\dev\api-service\")),
            (20, Some(r"D:\work\api-service")),
            (30, Some(r"C:\dev\docs-site")),
            (40, None),
        ] {
            catalog.insert(ProcMeta {
                key: key(pid),
                parent: None,
                parent_pid: 0,
                name: "claude.exe".to_string(),
                session: 1,
                command: None,
                directory: directory.map(str::to_string),
            });
        }
        let live = [10, 20, 30, 40].map(key);
        let tree = build_tree(&live, &catalog, &usage(&[]));
        let mut labels: Vec<&str> = tree.iter().map(|node| node.label.as_str()).collect();
        labels.sort_unstable();
        assert_eq!(
            labels,
            [
                "claude",
                "claude · api-service · PID 10",
                "claude · api-service · PID 20",
                "claude · docs-site",
            ]
        );
        assert!(tree.iter().all(|node| node.kind == NodeKind::Agent));
    }

    /// Group sessions from a project and its worktrees into one row with each session underneath.
    #[test]
    fn agent_sessions_of_one_project_are_one_row_with_each_session_below() {
        let mut catalog = Catalog::default();
        for (pid, name, directory) in [
            (10, "claude.exe", r"C:\examples\shop"),
            (20, "claude.exe", r"C:\examples\shop\.worktrees\task-12"),
            (
                30,
                "claude.exe",
                r"c:\Examples\Shop\.claude\worktrees\task-13\",
            ),
            (40, "claude.exe", r"C:\examples\shop\.worktrees\task-12"),
            (50, "codex.exe", r"C:\examples\shop"),
            (60, "claude.exe", r"C:\examples\docs"),
        ] {
            catalog.insert(ProcMeta {
                key: key(pid),
                parent: None,
                parent_pid: 0,
                name: name.to_string(),
                session: 1,
                command: None,
                directory: Some(directory.to_string()),
            });
        }
        add(&mut catalog, 21, Some(20), "node.exe");
        let live = [10, 20, 21, 30, 40, 50, 60].map(key);
        let tree = build_tree(
            &live,
            &catalog,
            &usage(&[(10, 1.0), (21, 30.0), (30, 4.0), (40, 2.0), (50, 8.0)]),
        );
        let labels: Vec<&str> = tree.iter().map(|node| node.label.as_str()).collect();
        assert_eq!(labels, ["claude · shop", "codex · shop", "claude · docs"]);
        let shop = &tree[0];
        assert_eq!((shop.kind, shop.count), (NodeKind::Agent, 4));
        assert!((shop.usage.cpu_percent - 37.0).abs() < 0.01);
        assert_eq!(shop.members.len(), 5);
        // The oldest session represents the group regardless of load.
        assert_eq!(shop.key, key(10));
        let sessions: Vec<(&str, f32)> = shop
            .children
            .iter()
            .map(|node| (node.label.as_str(), node.usage.cpu_percent))
            .collect();
        assert_eq!(
            sessions,
            [
                ("claude · task-12 · PID 20", 30.0),
                ("claude · task-13 · PID 30", 4.0),
                ("claude · task-12 · PID 40", 2.0),
                ("claude · shop · PID 10", 1.0),
            ]
        );
        // Each session keeps its processes beneath it.
        assert_eq!(shop.children[0].children[0].label, "node");
        assert_eq!(
            super::session_label(key(30), &catalog),
            "claude · task-13 · PID 30"
        );
    }

    #[test]
    fn worktrees_belong_to_their_project() {
        use super::project_root;
        assert_eq!(project_root(r"C:\dev\app\.worktrees\task-4"), r"C:\dev\app");
        assert_eq!(
            project_root(r"C:\dev\app\.claude\worktrees\x\"),
            r"C:\dev\app"
        );
        assert_eq!(project_root("/home/me/app/worktrees/fix"), "/home/me/app");
        assert_eq!(project_root(r"C:\dev\app\"), r"C:\dev\app");
        // Keep the directory as is if there is no enclosing project.
        assert_eq!(project_root(r"C:\.worktrees\x"), r"C:\.worktrees\x");
    }

    #[test]
    fn project_name_is_the_last_folder() {
        assert_eq!(
            super::project_name(r"C:\dev\api-service\"),
            Some("api-service")
        );
        assert_eq!(super::project_name("/home/me/app"), Some("app"));
        assert_eq!(super::project_name(r"C:\"), None);
        assert_eq!(super::project_name(""), None);
    }

    #[test]
    fn process_tree_keeps_every_process_and_flat_list_has_no_children() {
        let mut catalog = Catalog::default();
        add(&mut catalog, 1, None, "explorer.exe");
        add(&mut catalog, 2, Some(1), "node.exe");
        add(&mut catalog, 3, Some(1), "node.exe");
        add(&mut catalog, 4, Some(3), "node.exe");
        let live = [1, 2, 3, 4].map(key);
        let load = usage(&[(2, 10.0), (3, 5.0), (4, 1.0)]);

        let tree = super::build_process_tree(&live, &catalog, &load);
        assert_eq!(tree.len(), 1);
        let explorer = &tree[0];
        assert_eq!(explorer.label, "explorer · 1");
        assert_eq!(explorer.members.len(), 4);
        assert!((explorer.usage.cpu_percent - 16.0).abs() < 0.01);
        // Keep siblings with identical names separate and sort by descending usage.
        let labels: Vec<&str> = explorer
            .children
            .iter()
            .map(|node| node.label.as_str())
            .collect();
        assert_eq!(labels, ["node · 2", "node · 3"]);
        assert_eq!(explorer.children[1].children[0].label, "node · 4");

        let flat = super::build_flat(&live, &catalog, &load);
        assert_eq!(flat.len(), 4);
        assert!(flat.iter().all(|node| node.children.is_empty()));
        assert_eq!(flat[0].label, "node · 2");
    }

    #[test]
    fn rolls_up_agent_trees_and_groups_siblings() {
        let mut catalog = Catalog::default();
        add(&mut catalog, 1, None, "explorer.exe");
        add(&mut catalog, 10, Some(1), "codex.exe");
        add(&mut catalog, 11, Some(10), "python.exe");
        for pid in 12..16 {
            add(&mut catalog, pid, Some(11), "pytest.exe");
        }
        add(&mut catalog, 20, Some(1), "firefox.exe");

        let live: Vec<ProcKey> = [1, 10, 11, 12, 13, 14, 15, 20].map(key).to_vec();
        let usage = usage(&[
            (10, 1.0),
            (11, 2.0),
            (12, 10.0),
            (13, 10.0),
            (14, 10.0),
            (15, 10.0),
            (20, 50.0),
        ]);
        let tree = build_tree(&live, &catalog, &usage);

        assert_eq!(tree[0].label, "firefox", "Sortiert wird nach Last");
        let codex = &tree[1];
        assert_eq!(codex.kind, NodeKind::Agent);
        assert_eq!(codex.label, "codex");
        assert_eq!(codex.usage.cpu_percent, 43.0, "Summe über den Baum");
        assert_eq!(codex.members.len(), 6);

        let python = &codex.children[0];
        assert_eq!(python.label, "python");
        assert_eq!(python.children[0].label, "pytest");
        assert_eq!(python.children[0].count, 4);
        assert_eq!(python.children[0].usage.cpu_percent, 40.0);

        let firefox = tree
            .iter()
            .find(|node| node.label == "firefox")
            .expect("firefox");
        assert_eq!(firefox.kind, NodeKind::Application);
    }

    #[test]
    fn detects_orphans_whose_agent_ended() {
        let mut catalog = Catalog::default();
        add(&mut catalog, 10, None, "claude.exe");
        add(&mut catalog, 11, Some(10), "node.exe");
        add(&mut catalog, 12, Some(11), "esbuild.exe");

        // The agent has exited but node and esbuild are still running.
        let live = [11, 12].map(key).to_vec();
        let tree = build_tree(&live, &catalog, &HashMap::new());

        assert_eq!(tree[0].kind, NodeKind::Orphan);
        assert_eq!(tree[0].label, "node");
        assert_eq!(tree[0].children[0].label, "esbuild");
    }

    #[test]
    fn nested_agents_stay_inside_their_parent_agent() {
        let mut catalog = Catalog::default();
        add(&mut catalog, 10, None, "claude.exe");
        add(&mut catalog, 11, Some(10), "codex.exe");
        let live = [10, 11].map(key).to_vec();
        let tree = build_tree(&live, &catalog, &HashMap::new());
        assert_eq!(tree.len(), 1);
        assert_eq!(tree[0].label, "claude");
        assert_eq!(tree[0].children[0].label, "codex");
    }

    #[test]
    fn merges_operating_system_into_one_line_at_the_end() {
        let mut catalog = Catalog::default();
        add(&mut catalog, 5, None, "svchost.exe");
        add(&mut catalog, 6, None, "svchost.exe");
        add(&mut catalog, 7, None, "csrss.exe");
        add(&mut catalog, 20, None, "firefox.exe");
        let live = [5, 6, 7, 20].map(key).to_vec();
        let tree = build_tree(&live, &catalog, &usage(&[(5, 1.0), (6, 2.0), (7, 3.0)]));
        let system = tree.last().expect("System");
        assert_eq!(system.label, "System");
        assert_eq!(system.usage.cpu_percent, 6.0);
        assert_eq!(system.members.len(), 3);
        let svchost = system
            .children
            .iter()
            .find(|node| node.label == "svchost")
            .expect("svchost");
        assert_eq!(svchost.count, 2);
    }

    #[test]
    fn owner_is_the_topmost_agent_even_if_processes_ended() {
        use super::owner_of;
        let mut catalog = Catalog::default();
        add(&mut catalog, 1, None, "explorer.exe");
        add(&mut catalog, 10, Some(1), "claude.exe");
        add(&mut catalog, 11, Some(10), "codex.exe");
        add(&mut catalog, 12, Some(11), "pytest.exe");
        add(&mut catalog, 20, Some(1), "firefox.exe");
        add(&mut catalog, 21, Some(20), "firefox.exe");
        add(&mut catalog, 30, None, "svchost.exe");

        let owner = owner_of(key(12), &catalog).expect("Besitzer");
        assert_eq!(owner.key, key(10));
        assert_eq!(owner.label, "claude");
        assert_eq!(owner.kind, NodeKind::Agent);

        let owner = owner_of(key(21), &catalog).expect("Besitzer");
        assert_eq!(owner.key, key(20));
        assert_eq!(owner.label, "firefox");

        assert_eq!(
            owner_of(key(30), &catalog).expect("Besitzer").label,
            "System"
        );
        assert_eq!(owner_of(key(999), &catalog), None);
    }

    #[test]
    fn root_index_finds_the_owner_of_each_process() {
        let mut catalog = Catalog::default();
        add(&mut catalog, 10, None, "codex.exe");
        add(&mut catalog, 11, Some(10), "node.exe");
        let live = [10, 11].map(key).to_vec();
        let tree = build_tree(&live, &catalog, &HashMap::new());
        assert_eq!(root_index(&tree).get(&key(11)), Some(&0));
    }

    /// Simulate a Linux server with all processes in session 0, kernel threads under `kthreadd`,
    /// services under systemd and a login shell running a program and an agent.
    fn linux() -> (Catalog, Vec<ProcKey>) {
        let mut catalog = Catalog::for_platform(crate::catalog::Platform::Linux);
        let mut live = Vec::new();
        let mut add = |pid: u32, parent: Option<u32>, name: &str, command: Option<&str>| {
            catalog.insert(ProcMeta {
                key: key(pid),
                parent: parent.map(key),
                parent_pid: parent.unwrap_or(0),
                name: name.to_string(),
                session: 0,
                command: command.map(str::to_string),
                directory: None,
            });
            live.push(key(pid));
        };
        add(1, None, "systemd", None);
        add(2, None, "kthreadd", None);
        add(50, Some(2), "kworker/0:1", None);
        add(300, Some(1), "systemd-journal", None);
        add(700, Some(1), "sshd", None);
        add(800, Some(700), "sshd-session", None);
        add(810, Some(800), "bash", None);
        add(820, Some(810), "python3", Some("python3 train.py"));
        add(
            830,
            Some(810),
            "node",
            Some("node /usr/lib/claude-code/cli.js"),
        );
        add(831, Some(830), "git", None);
        add(900, Some(1), "postgres", None);
        add(901, Some(900), "postgres", None);
        add(950, Some(1), "containerd", None);
        add(951, Some(950), "containerd-shim", None);
        (catalog, live)
    }

    #[test]
    fn linux_services_and_programs_are_not_swallowed_by_the_system() {
        let (catalog, live) = linux();
        let load = usage(&[(820, 40.0), (901, 5.0), (831, 1.0), (50, 0.5)]);
        let tree = build_tree(&live, &catalog, &load);
        let find = |label: &str| {
            tree.iter()
                .find(|node| node.label.starts_with(label))
                .unwrap_or_else(|| {
                    panic!(
                        "{label}: {:?}",
                        tree.iter().map(|node| &node.label).collect::<Vec<_>>()
                    )
                })
        };
        let python = find("python3");
        assert_eq!(python.kind, NodeKind::Application);
        let postgres = find("postgres");
        assert_eq!(postgres.kind, NodeKind::Application);
        assert_eq!(postgres.members.len(), 2, "Dienst mit seinem Kind");
        assert_eq!(find("containerd").members.len(), 2);
        let agent = find("claude");
        assert_eq!(agent.kind, NodeKind::Agent);
        assert!(agent.members.contains(&key(831)));
        let system = tree.last().unwrap();
        assert_eq!(system.kind, NodeKind::System);
        for pid in [1, 2, 50, 300, 700, 800, 810] {
            assert!(system.members.contains(&key(pid)), "{pid} im System");
        }
        // Count every process once and preserve all totals.
        let mut members: Vec<ProcKey> = tree.iter().flat_map(|node| node.members.clone()).collect();
        members.sort();
        let mut expected = live.clone();
        expected.sort();
        assert_eq!(members, expected);
        let total: f32 = tree.iter().map(|node| node.usage.cpu_percent).sum();
        assert!((total - 46.5).abs() < 0.01, "{total}");
    }

    #[test]
    fn linux_owners_match_the_groups_and_windows_rules_stay_on_windows() {
        use super::{SYSTEM_OWNER, owner_of};
        let (catalog, _) = linux();
        assert_eq!(owner_of(key(901), &catalog).unwrap().key, key(900));
        assert_eq!(owner_of(key(820), &catalog).unwrap().key, key(820));
        let agent = owner_of(key(831), &catalog).unwrap();
        assert_eq!((agent.key, agent.kind), (key(830), NodeKind::Agent));
        assert_eq!(owner_of(key(50), &catalog).unwrap().key, SYSTEM_OWNER);
        assert_eq!(owner_of(key(810), &catalog).unwrap().key, SYSTEM_OWNER);
        let raw =
            super::build_process_tree(&[key(1), key(900), key(901)], &catalog, &HashMap::new());
        assert_eq!(raw.len(), 1);
        assert_eq!(raw[0].kind, NodeKind::System);
        assert_eq!(
            raw[0].children[0].kind,
            NodeKind::Process,
            "Dienst ist kein Systemprozess"
        );

        // Only Windows treats all processes in session 0 as services.
        let mut windows = Catalog::default();
        for meta in catalog.iter() {
            windows.insert(meta.clone());
        }
        assert_eq!(owner_of(key(901), &windows).unwrap().key, SYSTEM_OWNER);
    }

    #[test]
    fn a_shell_started_by_an_agent_or_program_stays_in_its_group() {
        use super::owner_of;
        let mut catalog = Catalog::for_platform(crate::catalog::Platform::Linux);
        let mut add = |pid: u32, parent: Option<u32>, name: &str, command: Option<&str>| {
            catalog.insert(ProcMeta {
                key: key(pid),
                parent: parent.map(key),
                parent_pid: parent.unwrap_or(0),
                name: name.to_string(),
                session: 0,
                command: command.map(str::to_string),
                directory: None,
            });
        };
        add(1, None, "systemd", None);
        // A login shell and any nested shells mark boundaries between programs.
        add(800, Some(1), "sshd-session", None);
        add(810, Some(800), "bash", None);
        add(811, Some(810), "bash", None);
        add(812, Some(811), "htop", None);
        // The agent starts bash, which starts sh, which starts the worker.
        add(830, Some(810), "claude", None);
        add(831, Some(830), "bash", None);
        add(832, Some(831), "sh", None);
        add(833, Some(832), "python3", None);
        // A service that starts a shell.
        add(900, Some(1), "backup", None);
        add(901, Some(900), "sh", None);
        add(902, Some(901), "tar", None);
        let live: Vec<ProcKey> = [1, 800, 810, 811, 812, 830, 831, 832, 833, 900, 901, 902]
            .into_iter()
            .map(key)
            .collect();
        let tree = build_tree(&live, &catalog, &usage(&[(833, 40.0), (902, 7.0)]));
        let root_of = |pid| {
            tree.iter()
                .find(|node| node.members.contains(&key(pid)))
                .map(|node| (node.kind, node.key.pid))
                .unwrap()
        };
        for pid in [831, 832, 833] {
            assert_eq!(root_of(pid), (NodeKind::Agent, 830), "{pid}");
        }
        assert_eq!(root_of(902), (NodeKind::Application, 900));
        assert_eq!(root_of(901), (NodeKind::Application, 900));
        assert_eq!(root_of(812), (NodeKind::Application, 812));
        assert_eq!(root_of(811), (NodeKind::System, root_of(810).1));
        let agent = tree
            .iter()
            .find(|node| node.kind == NodeKind::Agent)
            .unwrap();
        assert!((agent.usage.cpu_percent - 40.0).abs() < 0.01);
        assert_eq!(owner_of(key(833), &catalog).unwrap().key, key(830));
        assert_eq!(owner_of(key(902), &catalog).unwrap().key, key(900));
        assert_eq!(owner_of(key(812), &catalog).unwrap().key, key(812));
        assert_eq!(
            owner_of(key(811), &catalog).unwrap().key,
            super::SYSTEM_OWNER
        );
        // Treat a shell with an unknown launcher as a program boundary.
        let mut lone = Catalog::for_platform(crate::catalog::Platform::Linux);
        lone.insert(ProcMeta {
            key: key(5),
            parent: None,
            parent_pid: 0,
            name: "bash".to_string(),
            session: 0,
            command: None,
            directory: None,
        });
        assert_eq!(owner_of(key(5), &lone).unwrap().key, super::SYSTEM_OWNER);
    }
}
