//! Groups a flat process list into agents, programs and services.

use std::collections::{HashMap, HashSet};

use mon_model::{AgentSession, ProcKey, ProcMeta, ProcUsage};

use crate::catalog::{Catalog, agent_name, display_name};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NodeKind {
    Agent,
    Application,
    System,
    /// Programs an agent session started whose agent has exited or was never seen.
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
        let raw_children: Vec<Node> = self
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
        let children = arrange(raw_children);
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

impl Builder<'_> {
    /// One row for everything a missing agent left running. The oldest program represents it.
    fn build_left_over(&self, agent: &Gone, mut keys: Vec<ProcKey>) -> Node {
        keys.sort_by_key(|key| (key.start_time, key.pid));
        let mut members = Vec::new();
        let mut usage = ProcUsage::default();
        let mut children = Vec::with_capacity(keys.len());
        for key in &keys {
            let label = program_label(*key, self.name_of(key));
            let child = self.build(*key, NodeKind::Process, label, 1);
            members.extend_from_slice(&child.members);
            add_usage(&mut usage, &child.usage);
            children.push(child);
        }
        usage.cpu_percent = usage.cpu_percent.min(100.0);
        Node {
            kind: NodeKind::Orphan,
            label: match agent {
                Gone::Exited(agent) => agent_project(*agent, self.catalog).map_or_else(
                    || root_label(*agent, NodeKind::Agent, self.catalog),
                    |(_, label)| label,
                ),
                Gone::Unknown(session) => session.label(),
            },
            count: 1,
            key: keys[0],
            members,
            usage,
            children: arrange(children),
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

/// Groups similar siblings and sorts them by load.
fn arrange(mut children: Vec<Node>) -> Vec<Node> {
    children.sort_by(|left, right| left.label.cmp(&right.label));
    let mut children = group_siblings(children);
    children.sort_by(|left, right| {
        sort_weight(&right.usage)
            .total_cmp(&sort_weight(&left.usage))
            .then_with(|| left.label.cmp(&right.label))
    });
    children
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
    let mut left_over: HashMap<Gone, Vec<ProcKey>> = HashMap::new();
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
            Placement::LeftOver(agent) => left_over.entry(agent).or_default().push(*key),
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
    nodes.extend(
        left_over
            .into_iter()
            .map(|(agent, keys)| builder.build_left_over(&agent, keys)),
    );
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

/// Agent without a live process of its own.
#[derive(Clone, PartialEq, Eq, Hash)]
enum Gone {
    Exited(ProcKey),
    /// Only the session ID is known.
    Unknown(AgentSession),
}

enum Placement {
    Child(ProcKey),
    Root(NodeKind),
    LeftOver(Gone),
}

fn classify(meta: &ProcMeta, catalog: &Catalog, live: &HashSet<ProcKey>) -> Placement {
    if catalog.is_system(meta) {
        return Placement::Root(NodeKind::System);
    }
    let Some(origin) = catalog.origin(&meta.key) else {
        return Placement::Root(NodeKind::Application);
    };
    let above = live_starter(meta.key, catalog, live);
    let under_live_agent = above
        .and_then(|starter| catalog.origin(&starter))
        .is_some_and(|starter| starter.agent.is_some());
    if origin.name.is_some() && !under_live_agent {
        return Placement::Root(NodeKind::Agent);
    }
    if catalog.is_shell(meta) {
        return Placement::Root(NodeKind::System);
    }
    if let Some(starter) = above {
        return Placement::Child(starter);
    }
    if let Some((agent, _)) = origin.agent {
        return Placement::LeftOver(Gone::Exited(agent));
    }
    match &origin.session {
        Some(session) => Placement::LeftOver(Gone::Unknown(session.clone())),
        None => Placement::Root(NodeKind::Application),
    }
}

/// Live process this one belongs under. Within an agent's programs, skip those that have exited.
/// Programs launched directly by a shell or system process stand alone, including services started
/// by systemd on Linux.
fn live_starter(key: ProcKey, catalog: &Catalog, live: &HashSet<ProcKey>) -> Option<ProcKey> {
    let direct = catalog.origin(&key)?.starter?;
    let mut current = direct;
    loop {
        let origin = catalog.origin(&current)?;
        if origin.launches || (current != direct && origin.agent.is_none()) {
            return None;
        }
        if live.contains(&current) {
            return Some(current);
        }
        current = origin.starter?;
    }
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
    for node in &system {
        merged.members.extend_from_slice(&node.members);
        add_usage(&mut merged.usage, &node.usage);
    }
    merged.children = arrange(system);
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

/// Follow what started the process and choose the outermost agent, falling back to the highest
/// program below the shell or OS.
pub fn owner_of(key: ProcKey, catalog: &Catalog) -> Option<Owner> {
    let meta = catalog.get(&key)?;
    if catalog.is_system_owner(meta) {
        return Some(Owner {
            key: SYSTEM_OWNER,
            label: "System".to_string(),
            kind: NodeKind::System,
        });
    }
    let origin = catalog.origin(&key)?;
    if let Some((agent, name)) = origin.agent {
        return Some(Owner {
            key: agent,
            label: name.to_string(),
            kind: NodeKind::Agent,
        });
    }
    if let Some(session) = &origin.session {
        return Some(Owner {
            key: catalog.first_of_session(session).unwrap_or(origin.program),
            label: session.label(),
            kind: NodeKind::Orphan,
        });
    }
    let name = catalog
        .get(&origin.program)
        .map_or("", |program| program.name.as_str());
    Some(Owner {
        key: origin.program,
        label: program_label(origin.program, name),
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

/// Ungrouped process tree with one row per process under its parent, or under the agent whose
/// session it belongs to once the parent has exited. Usage includes descendants. As in
/// [`build_tree`], each process appears at most once. Descendants beyond `MAX_DEPTH` contribute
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
        let parent = catalog
            .get(key)
            .and_then(|meta| meta.parent)
            .filter(|parent| live_set.contains(parent) && parent != key);
        let starter = catalog
            .origin(key)
            .filter(|origin| origin.agent.is_some())
            .and_then(|_| live_starter(*key, catalog, &live_set));
        match starter.or(parent) {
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
    use crate::catalog::{Catalog, Platform};
    use mon_model::{AgentSession, Inherited, ProcKey, ProcMeta, ProcUsage};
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
            inherited: Default::default(),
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
                inherited: Default::default(),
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
                inherited: Default::default(),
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

        assert_eq!(tree.len(), 1);
        assert_eq!(tree[0].kind, NodeKind::Orphan);
        assert_eq!(tree[0].label, "claude", "der Agent bleibt erkennbar");
        assert_eq!(tree[0].members.len(), 2);
        assert_eq!(tree[0].children[0].label, "node");
        assert_eq!(tree[0].children[0].children[0].label, "esbuild");
    }

    const SESSION: &str = "11111111-2222-4333-8444-555555555555";

    /// One process as `(pid, parent, name, Windows session, environment)`. The environment is
    /// `Some(id)` for an inherited Claude session, `Some("")` if hidden.
    type Row = (u32, Option<u32>, &'static str, u32, Option<&'static str>);

    fn inherited(environment: Option<&str>) -> Inherited {
        Inherited {
            sessions: environment
                .filter(|id| !id.is_empty())
                .map(|id| AgentSession {
                    agent: "claude".to_string(),
                    id: id.to_string(),
                })
                .into_iter()
                .collect(),
            partial: environment == Some(""),
        }
    }

    fn catalog_of(platform: Platform, rows: &[Row]) -> Catalog {
        let mut catalog = Catalog::for_platform(platform);
        for (pid, parent, name, session, environment) in rows {
            catalog.insert(ProcMeta {
                key: key(*pid),
                parent: parent.map(key),
                parent_pid: parent.unwrap_or(9_999),
                name: (*name).to_string(),
                session: *session,
                command: None,
                directory: None,
                inherited: inherited(*environment),
            });
        }
        catalog
    }

    /// Root row of a process as `(kind, label)`.
    fn root_of(tree: &[super::Node], pid: u32) -> (NodeKind, &str) {
        let mut roots = tree.iter().filter(|node| node.members.contains(&key(pid)));
        let root = roots.next().unwrap_or_else(|| panic!("{pid} fehlt"));
        assert!(roots.next().is_none(), "{pid} doppelt");
        (root.kind, root.label.as_str())
    }

    #[test]
    fn agents_in_the_service_session_keep_their_load_out_of_the_system() {
        let catalog = catalog_of(
            Platform::Windows,
            &[
                (4, None, "services.exe", 0, None),
                (5, Some(4), "svchost.exe", 0, None),
                (6, Some(4), "backup.exe", 0, None),
                (7, Some(4), "node.exe", 0, None),
                (10, Some(7), "claude.exe", 0, None),
                (11, Some(10), "bash.exe", 0, Some(SESSION)),
                (12, Some(11), "cl.exe", 0, Some(SESSION)),
            ],
        );
        let live = [4, 5, 6, 7, 10, 11, 12].map(key);
        let tree = build_tree(&live, &catalog, &usage(&[(6, 2.0), (12, 40.0)]));
        for pid in [10, 11, 12] {
            assert_eq!(root_of(&tree, pid), (NodeKind::Agent, "claude"), "{pid}");
        }
        for pid in [4, 5, 6, 7] {
            assert_eq!(root_of(&tree, pid).0, NodeKind::System, "{pid}");
        }
        assert_eq!(tree.last().unwrap().usage.cpu_percent, 2.0);
        assert_eq!(super::owner_of(key(12), &catalog).unwrap().key, key(10));
        assert_eq!(
            super::owner_of(key(6), &catalog).unwrap().key,
            super::SYSTEM_OWNER
        );
        let raw = super::build_process_tree(&live, &catalog, &HashMap::new());
        let kinds = |nodes: &[super::Node]| nodes.iter().map(|node| node.kind).collect::<Vec<_>>();
        assert_eq!(kinds(&raw), [NodeKind::System]);
    }

    /// Git Bash starts programs through short-lived copies of itself and hides its environment.
    /// Its children are the only sign of where it came from.
    #[test]
    fn background_shells_return_to_their_agent_after_their_parent_exited() {
        let rows = [
            (10, None, "claude.exe", 1, None),
            (11, Some(10), "node.exe", 1, Some(SESSION)),
            (20, None, "bash.exe", 1, Some("")),
            (21, Some(20), "bash.exe", 1, Some("")),
            (22, Some(21), "node.exe", 1, Some(SESSION)),
            (30, None, "bash.exe", 1, Some("")),
        ];
        let mut catalog = catalog_of(Platform::Windows, &rows);
        let load = usage(&[(20, 1.0), (22, 30.0)]);
        let check = |catalog: &Catalog, live: &[ProcKey]| {
            let tree = build_tree(live, catalog, &load);
            for pid in [20, 21] {
                assert_eq!(root_of(&tree, pid), (NodeKind::Agent, "claude"), "{pid}");
                assert_eq!(super::owner_of(key(pid), catalog).unwrap().key, key(10));
            }
            // Nothing points from this shell to an agent.
            assert_eq!(root_of(&tree, 30), (NodeKind::Application, "bash"));
            let raw = super::build_process_tree(live, catalog, &load);
            assert_eq!(root_of(&raw, 21), (NodeKind::Agent, "claude · 10"));
            assert_eq!(catalog.agent_session(&key(21)).unwrap().id, SESSION);
            assert_eq!(catalog.agent_session(&key(10)).unwrap().id, SESSION);
        };
        check(&catalog, &[10, 11, 20, 21, 22, 30].map(key));
        // The processes that prove the link exit. Their metadata stays while it is needed.
        let live = [10, 20, 21, 30].map(key);
        let keep = catalog.with_evidence(live.into_iter().collect());
        catalog.retain(|key| keep.contains(key));
        check(&catalog, &live);
        // Without the shells, nothing needs them any longer.
        let keep = catalog.with_evidence([key(10)].into_iter().collect());
        assert_eq!(keep.len(), 1);
    }

    #[test]
    fn programs_of_an_unknown_agent_are_grouped_by_session() {
        let catalog = catalog_of(
            Platform::Windows,
            &[
                (20, None, "node.exe", 0, Some(SESSION)),
                (21, Some(20), "cl.exe", 0, Some(SESSION)),
                (30, None, "bash.exe", 0, Some("")),
                (31, Some(30), "cl.exe", 0, Some(SESSION)),
            ],
        );
        let live = [20, 21, 30, 31].map(key);
        let tree = build_tree(&live, &catalog, &usage(&[(21, 5.0), (31, 7.0)]));
        assert_eq!(tree.len(), 1);
        assert_eq!(root_of(&tree, 31), (NodeKind::Orphan, "claude · 11111111"));
        assert_eq!(tree[0].usage.cpu_percent, 12.0);
        let labels: Vec<&str> = tree[0]
            .children
            .iter()
            .map(|node| node.label.as_str())
            .collect();
        assert_eq!(labels, ["bash", "node"]);
        for pid in [20, 21, 30, 31] {
            let owner = super::owner_of(key(pid), &catalog).unwrap();
            assert_eq!(
                (owner.key, owner.kind, owner.label.as_str()),
                (key(20), NodeKind::Orphan, "claude · 11111111")
            );
        }
    }

    #[test]
    fn a_session_never_claims_programs_it_did_not_start() {
        let catalog = catalog_of(
            Platform::Windows,
            &[
                (10, None, "claude.exe", 1, None),
                (11, Some(10), "node.exe", 1, Some(SESSION)),
                // An agent restarted the desktop shell, so every later program inherits the ID.
                (20, None, "explorer.exe", 1, Some(SESSION)),
                (21, Some(20), "firefox.exe", 1, Some(SESSION)),
                // This server shows its environment and merely passed the ID to one child.
                (30, None, "server.exe", 1, None),
                (31, Some(30), "worker.exe", 1, Some(SESSION)),
                // Another agent stands on its own even if it was started from the first.
                (40, None, "codex.exe", 1, Some(SESSION)),
            ],
        );
        let live = [10, 11, 20, 21, 30, 31, 40].map(key);
        let tree = build_tree(&live, &catalog, &HashMap::new());
        assert_eq!(root_of(&tree, 21), (NodeKind::Application, "firefox"));
        assert_eq!(root_of(&tree, 20).0, NodeKind::System);
        assert_eq!(root_of(&tree, 31), (NodeKind::Application, "server"));
        assert_eq!(root_of(&tree, 40), (NodeKind::Agent, "codex"));
        assert_eq!(super::owner_of(key(21), &catalog).unwrap().key, key(21));
    }

    #[test]
    fn a_resumed_session_takes_over_what_still_runs() {
        let mut catalog = catalog_of(
            Platform::Windows,
            &[
                (10, None, "claude.exe", 1, None),
                (11, Some(10), "node.exe", 1, Some(SESSION)),
                (20, None, "node.exe", 1, Some(SESSION)),
            ],
        );
        catalog.insert(ProcMeta {
            command: Some(format!("claude --resume={SESSION} --verbose")),
            ..catalog_of(Platform::Windows, &[(50, None, "claude.exe", 1, None)])
                .get(&key(50))
                .unwrap()
                .clone()
        });
        let tree = build_tree(&[20, 50].map(key), &catalog, &HashMap::new());
        assert_eq!(tree.len(), 1);
        assert_eq!(tree[0].key, key(50));
        assert!(tree[0].members.contains(&key(20)));
    }

    fn resume(catalog: &mut Catalog, pid: u32, parent: Option<u32>, session: &str) {
        let mut meta = catalog_of(Platform::Windows, &[(pid, parent, "claude.exe", 1, None)])
            .get(&key(pid))
            .unwrap()
            .clone();
        meta.command = Some(format!("claude --resume {session}"));
        catalog.insert(meta);
    }

    /// A program left running resumes the session it came from. The new agent is its descendant
    /// and cannot be what started it.
    #[test]
    fn an_agent_never_takes_in_the_program_that_started_it() {
        const OTHER: &str = "99999999-2222-4333-8444-555555555555";
        // The map order differs between catalogs. The result must not.
        for _ in 0..40 {
            let mut catalog = catalog_of(
                Platform::Windows,
                &[
                    (20, None, "node.exe", 1, Some(SESSION)),
                    (21, Some(20), "cmd.exe", 1, Some(SESSION)),
                    (31, Some(30), "git.exe", 1, Some(SESSION)),
                ],
            );
            resume(&mut catalog, 30, Some(21), SESSION);
            let live = [20, 21, 30, 31].map(key);
            let tree = build_tree(&live, &catalog, &HashMap::new());
            for pid in [20, 21] {
                assert_eq!(root_of(&tree, pid), (NodeKind::Orphan, "claude · 11111111"));
                assert_eq!(super::owner_of(key(pid), &catalog).unwrap().key, key(20));
            }
            for pid in [30, 31] {
                assert_eq!(root_of(&tree, pid), (NodeKind::Agent, "claude"));
                assert_eq!(super::owner_of(key(pid), &catalog).unwrap().key, key(30));
            }
            let chain: Vec<ProcKey> = catalog.start_chain(&key(31)).map(|step| step.key).collect();
            assert_eq!(chain, [30, 21, 20].map(key));
            assert_eq!(catalog.start_chain(&key(20)).count(), 0);

            // An earlier agent of the session is what started it all.
            resume(&mut catalog, 10, None, SESSION);
            let live = [10, 20, 21, 30, 31].map(key);
            let tree = build_tree(&live, &catalog, &HashMap::new());
            assert_eq!(tree.len(), 1);
            assert_eq!(super::owner_of(key(31), &catalog).unwrap().key, key(10));
            let last = catalog.start_chain(&key(31)).last().unwrap();
            assert_eq!((last.key, last.by_session), (key(10), true));
            // What proves it is enough to tell the same again.
            let keep = catalog.with_evidence([key(31)].into_iter().collect());
            catalog.retain(|key| keep.contains(key));
            assert_eq!(super::owner_of(key(31), &catalog).unwrap().key, key(10));

            // Two programs that each started the agent of the other: the older one comes first.
            let mut crossed = catalog_of(
                Platform::Windows,
                &[
                    (60, None, "node.exe", 1, Some(OTHER)),
                    (70, None, "node.exe", 1, Some(SESSION)),
                ],
            );
            resume(&mut crossed, 61, Some(60), SESSION);
            resume(&mut crossed, 71, Some(70), OTHER);
            let chain: Vec<ProcKey> = crossed.start_chain(&key(61)).map(|step| step.key).collect();
            assert_eq!(chain, [60, 71, 70].map(key));
        }
    }

    #[test]
    fn a_catalog_fills_its_gaps_from_another() {
        let mut catalog = catalog_of(
            Platform::Windows,
            &[(20, None, "node.exe", 1, None), (21, None, "", 1, None)],
        );
        assert_eq!(super::owner_of(key(20), &catalog).unwrap().label, "node");
        let recorded = catalog_of(
            Platform::Windows,
            &[
                (10, None, "claude.exe", 1, None),
                (20, Some(10), "node.exe", 1, None),
                (21, None, "cargo.exe", 1, None),
            ],
        );
        for meta in recorded.iter() {
            catalog.merge(meta);
        }
        assert_eq!(super::owner_of(key(20), &catalog).unwrap().key, key(10));
        assert_eq!(catalog.get(&key(21)).unwrap().name, "cargo.exe");
        // A catalog that knows less takes nothing away.
        for meta in catalog_of(Platform::Windows, &[(20, None, "", 1, None)]).iter() {
            catalog.merge(meta);
        }
        assert_eq!(super::owner_of(key(20), &catalog).unwrap().key, key(10));
    }

    #[test]
    fn children_of_exited_programs_stay_under_a_live_agent() {
        let catalog = catalog_of(
            Platform::Windows,
            &[
                (10, None, "claude.exe", 1, None),
                (11, Some(10), "bash.exe", 1, None),
                (12, Some(11), "node.exe", 1, None),
            ],
        );
        let tree = build_tree(&[10, 12].map(key), &catalog, &HashMap::new());
        assert_eq!(tree.len(), 1);
        assert_eq!(tree[0].children[0].label, "node");
    }

    #[test]
    fn linux_orphans_handed_to_init_return_to_their_agent() {
        let catalog = catalog_of(
            Platform::Linux,
            &[
                (1, None, "systemd", 0, None),
                (10, Some(1), "claude", 0, None),
                (11, Some(10), "node", 0, Some(SESSION)),
                (20, Some(1), "bash", 0, Some(SESSION)),
                (21, Some(20), "python3", 0, Some(SESSION)),
                (30, Some(1), "bash", 0, Some("session-of-another")),
                (31, Some(30), "make", 0, Some("session-of-another")),
                (40, Some(1), "postgres", 0, None),
            ],
        );
        let live = [1, 10, 11, 20, 21, 30, 31, 40].map(key);
        let tree = build_tree(&live, &catalog, &HashMap::new());
        for pid in [20, 21] {
            assert_eq!(root_of(&tree, pid), (NodeKind::Agent, "claude"), "{pid}");
            assert_eq!(super::owner_of(key(pid), &catalog).unwrap().key, key(10));
        }
        for pid in [30, 31] {
            assert_eq!(root_of(&tree, pid), (NodeKind::Orphan, "claude · session-"));
        }
        assert_eq!(root_of(&tree, 40), (NodeKind::Application, "postgres"));
    }

    #[test]
    fn cyclic_parents_from_outside_lose_no_process() {
        let catalog = catalog_of(
            Platform::Windows,
            &[
                (20, Some(21), "a.exe", 1, None),
                (21, Some(20), "b.exe", 1, None),
                (22, Some(21), "c.exe", 1, None),
            ],
        );
        let live = [20, 21, 22].map(key);
        let tree = build_tree(&live, &catalog, &HashMap::new());
        let count: usize = tree.iter().map(|node| node.members.len()).sum();
        assert_eq!(count, 3);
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
                inherited: Default::default(),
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
                inherited: Default::default(),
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
            inherited: Default::default(),
        });
        assert_eq!(owner_of(key(5), &lone).unwrap().key, super::SYSTEM_OWNER);
    }
}
