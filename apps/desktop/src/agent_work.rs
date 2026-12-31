//! What the agents on a computer are doing. Processes supply the facts: which agent started what,
//! since when and how much of the processor and graphics card it uses. The Agents extension adds
//! titles and the purpose of each call. Everything also works without it.

use std::collections::{HashMap, HashSet};

use mon_collect::catalog::{Catalog, agent_name, display_name};
use mon_collect::tree::{Node, NodeKind, owner_of, project_name, project_root};
use mon_model::{Frame, GpuLoads, ProcKey, ProcUsage, SystemMetric, gpu_loads};
use mon_plugin::protocol::{
    AgentCall, AgentProcess, AgentReport, AgentState, AgentTask, AgentWatch,
};

use crate::agent_commands::{Kind, Work, describe, describe_process, is_shell};

/// Programs an agent starts within this time after its own start are its helpers, such as tool
/// servers.
const HELPER_MS: u64 = 20_000;
/// Clock difference tolerated between a call and the start of its program.
const CLOCK_MS: u64 = 2_000;
/// Shorter calls without a program, such as reading a file, come and go too fast to read.
const SHOWN_CALL_MS: u64 = 5_000;
/// Load from which an agent without a known task counts as active.
const ACTIVE_LOAD: f32 = 1.0;
/// Limits against damaged data.
const MAX_DEPTH: usize = 64;
const MAX_CHAIN: usize = 5;
/// Other programs and parts of the operating system worth naming.
const NAMED_PARTS: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Working,
    /// Needs an answer from the user.
    Waiting,
    Idle,
    /// The agent has ended, its programs go on.
    Left,
    Unknown,
}

/// One piece of work: a call with its programs, or programs without a known call.
#[derive(Clone, Debug, PartialEq)]
pub struct Job {
    pub kind: Kind,
    /// Purpose if known, else the command.
    pub title: String,
    /// The command, if the title states the purpose.
    pub command: Option<String>,
    /// Running programs from the top down, e.g. `pnpm › node ×4`.
    pub chain: String,
    pub started_ms: Option<u64>,
    pub background: bool,
    /// Programs of this job. Empty for work inside the agent, such as a subagent.
    pub nodes: Vec<Node>,
    pub usage: ProcUsage,
    /// Load on each graphics card, if known.
    pub gpu: GpuLoads,
    /// Part of the processor load that came from programs that have ended since.
    pub ended: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Agent {
    /// Stable across updates. A process can serve several sessions.
    pub id: String,
    /// Session according to the extension.
    pub session: Option<String>,
    /// Row in the process list.
    pub node: Node,
    pub name: String,
    /// Name of the session, else where the agent works.
    pub title: String,
    /// Shortest name that tells this agent from the others: where it works, else its title.
    pub label: String,
    /// Project and worktree.
    pub place: Option<String>,
    pub directory: Option<String>,
    pub state: State,
    pub since_ms: Option<u64>,
    pub request: Option<String>,
    pub statement: Option<String>,
    pub jobs: Vec<Job>,
    /// Permanent programs such as tool servers.
    pub helpers: Vec<Node>,
    pub members: Vec<ProcKey>,
    pub usage: ProcUsage,
    /// Load on each graphics card, if known.
    pub gpu: GpuLoads,
    /// Part of the processor load that came from programs that have ended since.
    pub ended: f32,
}

impl Agent {
    pub fn is_active(&self) -> bool {
        matches!(self.state, State::Working | State::Waiting | State::Left)
            || !self.jobs.is_empty()
            || (self.state == State::Unknown && load(&self.usage) >= ACTIVE_LOAD)
    }

    /// Load by kind of work, highest first. Load outside a job has no kind.
    pub fn by_kind(&self, reading: Reading) -> Vec<(Option<Kind>, f32)> {
        by_kind(std::slice::from_ref(self), reading)
    }
}

fn by_kind(agents: &[Agent], reading: Reading) -> Vec<(Option<Kind>, f32)> {
    let mut sums: HashMap<Option<Kind>, f32> = HashMap::new();
    for agent in agents {
        let mut rest = reading.of(&agent.usage, &agent.gpu);
        for job in &agent.jobs {
            *sums.entry(Some(job.kind)).or_default() += reading.of(&job.usage, &job.gpu);
            rest -= reading.of(&job.usage, &job.gpu);
        }
        *sums.entry(None).or_default() += rest.max(0.0);
    }
    let mut sums: Vec<_> = sums.into_iter().collect();
    sums.sort_by(|left, right| right.1.total_cmp(&left.1).then(left.0.cmp(&right.0)));
    sums
}

/// Processor and graphics load together, to rank by what keeps the computer busy.
pub fn load(usage: &ProcUsage) -> f32 {
    usage.cpu_percent + usage.gpu_percent
}

/// A load measured per process. On a graphics card, each program counts with the part it uses most.
/// Several programs can use different parts at the same time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Reading {
    #[default]
    Cpu,
    /// All graphics cards together.
    Gpu,
    /// The graphics card at this index.
    Card(usize),
}

impl Reading {
    pub fn of(self, usage: &ProcUsage, gpu: &GpuLoads) -> f32 {
        match self {
            Self::Cpu => usage.cpu_percent,
            Self::Gpu => usage.gpu_percent,
            Self::Card(index) => gpu.get(index).copied().unwrap_or(0.0),
        }
    }
}

/// Who uses the processor or a graphics card, in percentage points of its capacity.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Shares {
    /// Sum of all shares below. It can exceed the measured load and 100 %, see [`Card::overlap`].
    pub total: f32,
    pub agents: f32,
    pub programs: f32,
    pub system: f32,
    /// Measured load without a known process, such as programs that started and ended between two
    /// measurements.
    pub unattributed: f32,
    /// Busiest programs outside the agents, highest first.
    pub top_programs: Vec<(String, f32)>,
    /// Busiest parts of the operating system, highest first.
    pub top_system: Vec<(String, f32)>,
}

/// What a load belongs to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Which {
    #[default]
    Processor,
    /// The only graphics card of the computer.
    Only,
    /// One of several, by its index.
    At(usize),
    /// All together, since the source does not tell them apart.
    All,
}

/// Who uses the processor or one graphics card.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Card {
    pub which: Which,
    pub reading: Reading,
    /// Load reported for the whole.
    pub measured: Option<f32>,
    pub shares: Shares,
}

impl Card {
    /// By how much the programs add up to more than the load of the whole.
    pub fn overlap(&self) -> f32 {
        self.measured
            .map_or(0.0, |measured| self.shares.total - measured)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Board {
    /// Busiest first.
    pub agents: Vec<Agent>,
    pub processor: Card,
    /// Graphics cards with a known load, the main one first.
    pub cards: Vec<Card>,
    gpu_loads: Vec<(ProcKey, GpuLoads)>,
}

impl Board {
    /// Load of all agents by kind of work, highest first. Load outside a job has no kind.
    pub fn by_kind(&self, reading: Reading) -> Vec<(Option<Kind>, f32)> {
        by_kind(&self.agents, reading)
    }

    /// Load of a row on each graphics card.
    pub fn gpu_of(&self, node: &Node) -> GpuLoads {
        gpu_loads(&self.gpu_loads, &node.members)
    }

    /// The cards behind a load, busiest first.
    pub fn cards_of(&self, usage: &ProcUsage, gpu: &GpuLoads) -> Vec<(Which, f32)> {
        let mut loads: Vec<_> = self
            .cards
            .iter()
            .map(|card| (card.which, card.reading.of(usage, gpu)))
            .filter(|(_, load)| *load > 0.0)
            .collect();
        loads.sort_by(|left, right| right.1.total_cmp(&left.1));
        loads
    }

    /// Agent and job of a process.
    pub fn find(&self, key: ProcKey) -> Option<(&Agent, Option<&Job>)> {
        let agent = self
            .agents
            .iter()
            .find(|agent| agent.members.contains(&key))?;
        let job = agent
            .jobs
            .iter()
            .find(|job| job.nodes.iter().any(|node| node.members.contains(&key)));
        Some((agent, job))
    }

    /// Rows of the page that show single processes, unlike the grouped process list.
    pub fn nodes(&self) -> impl Iterator<Item = &Node> {
        self.agents.iter().flat_map(|agent| {
            agent
                .jobs
                .iter()
                .flat_map(|job| &job.nodes)
                .chain(&agent.helpers)
        })
    }
}

/// Everything a board is built from.
pub struct Sources<'a> {
    pub tree: &'a [Node],
    pub catalog: &'a Catalog,
    pub usage: &'a HashMap<ProcKey, ProcUsage>,
    /// Measurements of the same moment, including programs that have just ended.
    pub frame: Option<&'a Frame>,
    pub report: Option<&'a AgentReport>,
    /// Start of a process in milliseconds since the Unix epoch, if the computer's clock is known.
    pub started: &'a dyn Fn(ProcKey) -> Option<u64>,
    pub now_ms: u64,
}

impl Sources<'_> {
    fn gpu_loads(&self) -> &[(ProcKey, GpuLoads)] {
        self.frame.map_or(&[], |frame| &frame.gpu_loads)
    }
}

/// Session rows of the process list, without the project rows that group them.
fn sessions(tree: &[Node]) -> impl Iterator<Item = &Node> {
    tree.iter().flat_map(|node| {
        if node.kind == NodeKind::Agent && node.count > 1 {
            node.children.iter().collect::<Vec<_>>()
        } else if matches!(node.kind, NodeKind::Agent | NodeKind::Orphan) {
            vec![node]
        } else {
            Vec::new()
        }
    })
}

pub fn build(sources: &Sources) -> Board {
    let mut agents: Vec<Agent> = sessions(sources.tree)
        .flat_map(|node| agents_of(node, sources))
        .collect();
    let ended = ended_loads(sources);
    let owned = add_ended(&mut agents, &ended, sources.catalog);
    for agent in &mut agents {
        agent.jobs.sort_by(|left, right| {
            load(&right.usage)
                .total_cmp(&load(&left.usage))
                .then_with(|| left.started_ms.cmp(&right.started_ms))
                .then_with(|| left.title.cmp(&right.title))
        });
    }
    agents.sort_by(|left, right| {
        load(&right.usage)
            .total_cmp(&load(&left.usage))
            .then_with(|| left.id.cmp(&right.id))
    });
    name_apart(&mut agents);
    Board {
        processor: processor(sources, &agents, &ended, &owned),
        agents,
        cards: cards(sources),
        gpu_loads: sources.gpu_loads().to_vec(),
    }
}

/// Agents in the same place need more than the place to tell them apart.
fn name_apart(agents: &mut [Agent]) {
    let mut places: HashMap<String, usize> = HashMap::new();
    for agent in agents.iter() {
        *places.entry(agent.label.clone()).or_default() += 1;
    }
    for agent in agents {
        if places[&agent.label] < 2 {
            continue;
        }
        if agent.title == agent.label
            && let Some(request) = agent.request.as_deref().map(first_sentence)
            && !request.is_empty()
        {
            agent.title = format!("{} · {request}", agent.label);
        }
        agent.label.clone_from(&agent.title);
    }
}

/// Processor load of programs that are no longer in the tree, each with the process to start from
/// when looking for its owner: the program itself or what started it.
fn ended_loads(sources: &Sources) -> Vec<(ProcKey, f32)> {
    let Some(frame) = sources.frame else {
        return Vec::new();
    };
    let shown: HashSet<ProcKey> = sources
        .tree
        .iter()
        .flat_map(|node| node.members.iter().copied())
        .collect();
    let rows = frame
        .usage
        .iter()
        .filter(|(key, _)| !shown.contains(key))
        .map(|(key, usage)| (*key, usage.cpu_percent));
    let groups = frame
        .churn
        .iter()
        .filter_map(|group| Some((group.parent?, group.cpu_percent)));
    rows.chain(groups).filter(|(_, load)| *load > 0.0).collect()
}

/// Adds the load of ended programs to the agent and task they worked for. Returns which of them
/// found an agent.
fn add_ended(agents: &mut [Agent], ended: &[(ProcKey, f32)], catalog: &Catalog) -> Vec<bool> {
    if ended.is_empty() {
        return Vec::new();
    }
    let mut places: HashMap<ProcKey, (usize, Option<usize>)> = HashMap::new();
    for (index, agent) in agents.iter().enumerate() {
        for key in &agent.members {
            places.insert(*key, (index, None));
        }
        for (job, item) in agent.jobs.iter().enumerate() {
            for key in item.nodes.iter().flat_map(|node| &node.members) {
                places.insert(*key, (index, Some(job)));
            }
        }
    }
    let find = |key: ProcKey| {
        let mut current = key;
        for _ in 0..MAX_DEPTH {
            if let Some(place) = places.get(&current) {
                return Some(*place);
            }
            current = catalog.starter(&current)?;
        }
        None
    };
    ended
        .iter()
        .map(|(key, load)| {
            let Some((index, job)) = find(*key) else {
                return false;
            };
            // A process serving several sessions has one entry for each and one for itself.
            let session = catalog.agent_session(key).filter(|_| job.is_none());
            let index = session
                .and_then(|session| {
                    let process = agents[index].node.key;
                    agents.iter().position(|agent| {
                        agent.node.key == process && agent.session.as_ref() == Some(&session.id)
                    })
                })
                .unwrap_or(index);
            let agent = &mut agents[index];
            agent.ended += load;
            agent.usage.cpu_percent = (agent.usage.cpu_percent + load).min(100.0);
            if let Some(job) = job {
                let job = &mut agent.jobs[job];
                job.ended += load;
                job.usage.cpu_percent = (job.usage.cpu_percent + load).min(100.0);
            }
            true
        })
        .collect()
}

/// Sums a load over the rows of the process list.
fn shares_of(sources: &Sources, reading: Reading) -> Shares {
    let load_of = |node: &Node| {
        let gpu = gpu_loads(sources.gpu_loads(), &node.members);
        reading.of(&node.usage, &gpu)
    };
    let mut shares = Shares::default();
    for node in sources.tree {
        let load = load_of(node);
        match node.kind {
            NodeKind::Agent | NodeKind::Orphan => shares.agents += load,
            NodeKind::System => {
                shares.system += load;
                shares.top_system.extend(
                    node.children
                        .iter()
                        .map(|part| (part.label.clone(), load_of(part))),
                );
            }
            NodeKind::Application | NodeKind::Process => {
                shares.programs += load;
                shares.top_programs.push((node.label.clone(), load));
            }
        }
    }
    for top in [&mut shares.top_programs, &mut shares.top_system] {
        top.sort_by(|left, right| right.1.total_cmp(&left.1));
        top.truncate(NAMED_PARTS);
    }
    shares
}

impl Shares {
    fn known(&self) -> f32 {
        self.agents + self.programs + self.system
    }

    /// The measured load is a separate reading, so the shares can add up to more. They stay as
    /// measured to match the rows of the agents and programs. What they leave open belongs to no
    /// known process.
    fn compare(&mut self, measured: f32) {
        let known = self.known();
        self.total = measured.max(known);
        self.unattributed = self.total - known;
    }
}

fn processor(
    sources: &Sources,
    agents: &[Agent],
    ended: &[(ProcKey, f32)],
    owned: &[bool],
) -> Card {
    let mut shares = shares_of(sources, Reading::Cpu);
    // Their rows already contain the programs that have ended.
    shares.agents = agents.iter().map(|agent| agent.usage.cpu_percent).sum();
    for ((key, load), _) in ended.iter().zip(owned).filter(|(_, owned)| !**owned) {
        match owner_of(*key, sources.catalog).map(|owner| owner.kind) {
            Some(NodeKind::Agent | NodeKind::Orphan) => shares.agents += load,
            Some(NodeKind::System) => shares.system += load,
            Some(NodeKind::Application | NodeKind::Process) => shares.programs += load,
            None => {}
        }
    }
    let known = shares.known();
    let measured = sources
        .frame
        .map_or(known, |frame| frame.system.cpu_percent)
        .clamp(0.0, 100.0);
    // Interrupts and the deferred work of drivers are measured but belong to no process.
    let interrupts = sources.frame.map_or(0.0, |frame| {
        frame.system.interrupt_percent + frame.system.dpc_percent
    });
    shares.system += interrupts.min(measured - known).max(0.0);
    shares.compare(measured);
    Card {
        which: Which::Processor,
        reading: Reading::Cpu,
        measured: Some(measured),
        shares,
    }
}

/// Every graphics card with a known load. Older recordings do not tell which card a program used.
/// Their loads stand in one entry that is not compared with any card.
fn cards(sources: &Sources) -> Vec<Card> {
    let Some(system) = sources.frame.map(|frame| &frame.system) else {
        return Vec::new();
    };
    let used = sources.usage.values().any(|usage| usage.gpu_percent > 0.0);
    let told_apart = !sources.gpu_loads().is_empty();
    let only = system.gpus.len() == 1 && !system.gpu_main_only;
    if used && !told_apart && !only {
        return vec![card(sources, Which::All, Reading::Gpu, None)];
    }
    let mut cards: Vec<Card> = card_order(system)
        .map(|index| {
            let reading = if told_apart {
                Reading::Card(index)
            } else {
                Reading::Gpu
            };
            card(
                sources,
                if system.gpus.len() > 1 {
                    Which::At(index)
                } else {
                    Which::Only
                },
                reading,
                system.gpus[index].utilization_percent,
            )
        })
        .collect();
    cards.retain(|card| card.measured.is_some() || card.shares.total > 0.0);
    cards
}

/// The main card, then the others.
fn card_order(system: &SystemMetric) -> impl Iterator<Item = usize> {
    let main = system.main_gpu_index();
    let others = (0..system.gpus.len()).filter(move |index| Some(*index) != main);
    main.into_iter().chain(others)
}

fn card(sources: &Sources, which: Which, reading: Reading, measured: Option<f32>) -> Card {
    let mut shares = shares_of(sources, reading);
    let measured = measured.map(|load| load.clamp(0.0, 100.0));
    shares.compare(measured.unwrap_or(0.0));
    Card {
        which,
        reading,
        measured,
        shares,
    }
}

/// Splits a row by session if its process serves several.
fn agents_of(node: &Node, sources: &Sources) -> Vec<Agent> {
    let tasks: Vec<&AgentTask> = sources
        .report
        .iter()
        .flat_map(|report| &report.tasks)
        .filter(|task| {
            node.kind == NodeKind::Agent
                && task.pid == node.key.pid
                && task.start_time == node.key.start_time
        })
        .collect();
    if tasks.len() < 2 {
        return vec![agent(
            node,
            tasks.first().copied(),
            node.members.clone(),
            sources,
        )];
    }
    let mut left: Vec<ProcKey> = Vec::new();
    let mut parts: Vec<Vec<ProcKey>> = vec![Vec::new(); tasks.len()];
    for key in &node.members {
        let session = (*key != node.key)
            .then(|| sources.catalog.agent_session(key))
            .flatten()
            .and_then(|session| tasks.iter().position(|task| task.session == session.id));
        match session {
            Some(index) => parts[index].push(*key),
            None => left.push(*key),
        }
    }
    let mut agents: Vec<Agent> = tasks
        .iter()
        .zip(parts)
        .map(|(task, members)| agent(node, Some(task), members, sources))
        .collect();
    // The process itself serves all sessions, so its load belongs to none of them.
    let mut shared = agent(node, None, left, sources);
    shared.title = crate::i18n::tf("Shared by {} sessions", &[&tasks.len().to_string()]);
    agents.push(shared);
    agents
}

fn agent(node: &Node, task: Option<&AgentTask>, members: Vec<ProcKey>, sources: &Sources) -> Agent {
    let catalog = sources.catalog;
    let meta = catalog.get(&node.key);
    let left_running = node.kind == NodeKind::Orphan;
    let session = catalog.agent_session(&node.key);
    let known = match (task, session) {
        (Some(task), _) => Some(task.agent.as_str()),
        (None, Some(session)) => Some(session.agent.as_str()),
        (None, None) => meta.and_then(|meta| agent_name(&meta.name, meta.command.as_deref())),
    };
    let directory = meta.and_then(|meta| meta.directory.clone());
    let place = directory.as_deref().and_then(place);
    let (jobs, helpers) = jobs(node, task, &members, sources);
    let mut usage = ProcUsage::default();
    for key in &members {
        add(&mut usage, sources.usage.get(key));
    }
    cap(&mut usage);
    let state = if left_running {
        State::Left
    } else {
        match task.map(|task| task.state) {
            Some(AgentState::Working) => State::Working,
            Some(AgentState::Waiting) => State::Waiting,
            Some(AgentState::Idle) => State::Idle,
            Some(AgentState::Unknown) | None => State::Unknown,
        }
    };
    // The first words of a request rarely name the agent. The place always tells it apart.
    let title = task
        .and_then(|task| task.title.clone())
        .or_else(|| place.clone())
        .or_else(|| task?.request.as_deref().map(first_sentence))
        .unwrap_or_else(|| node.label.clone());
    Agent {
        id: format!(
            "{}-{}-{}",
            node.key.pid,
            node.key.start_time,
            task.map_or("", |task| task.session.as_str())
        ),
        node: node.clone(),
        name: display(known.unwrap_or("Agent")),
        label: place.clone().unwrap_or_else(|| title.clone()),
        title,
        place,
        directory,
        state,
        since_ms: task.and_then(|task| task.since_ms),
        request: task.and_then(|task| task.request.clone()),
        statement: task.and_then(|task| task.statement.clone()),
        jobs,
        helpers,
        gpu: gpu_loads(sources.gpu_loads(), &members),
        members,
        usage,
        ended: 0.0,
        session: task.map(|task| task.session.clone()),
    }
}

fn display(agent: &str) -> String {
    match agent {
        "claude" => "Claude Code".to_string(),
        "codex" => "Codex".to_string(),
        "opencode" => "OpenCode".to_string(),
        other => other.to_string(),
    }
}

/// `web-shop · task-7` for a worktree of a project, else the folder name.
fn place(directory: &str) -> Option<String> {
    let project = project_name(project_root(directory))?;
    match project_name(directory) {
        Some(folder) if folder != project => Some(format!("{project} · {folder}")),
        _ => Some(project.to_string()),
    }
}

/// Requests can be long and begin with a quote or heading. Their first sentence stands in for a
/// missing title.
fn first_sentence(text: &str) -> String {
    let text = text.trim_start_matches(['>', '#', '*', '-', ' ']);
    let end = text
        .match_indices(['.', '!', '?', ':'])
        .map(|(at, mark)| at + mark.len())
        .find(|at| *at >= 12 && text[*at..].starts_with(' '))
        .unwrap_or(text.len());
    text[..end].trim_end_matches([':', '.']).to_string()
}

/// Counter noise can exceed the whole processor. The graphics load of several programs may do so.
fn cap(usage: &mut ProcUsage) {
    usage.cpu_percent = usage.cpu_percent.min(100.0);
}

fn add(total: &mut ProcUsage, usage: Option<&ProcUsage>) {
    let Some(usage) = usage else {
        return;
    };
    total.cpu_percent += usage.cpu_percent;
    total.read_bytes_per_s += usage.read_bytes_per_s;
    total.write_bytes_per_s += usage.write_bytes_per_s;
    total.hard_faults_per_s += usage.hard_faults_per_s;
    total.private_bytes += usage.private_bytes;
    total.private_working_set += usage.private_working_set;
    total.ready_threads += usage.ready_threads;
    total.threads += usage.threads;
    total.gpu_percent += usage.gpu_percent;
    total.gpu_memory_bytes += usage.gpu_memory_bytes;
    total.net_received_per_s += usage.net_received_per_s;
    total.net_sent_per_s += usage.net_sent_per_s;
}

/// Programs of one agent, each under the nearest live one that started it.
struct Programs<'a> {
    sources: &'a Sources<'a>,
    children: HashMap<ProcKey, Vec<ProcKey>>,
    top: Vec<ProcKey>,
}

impl<'a> Programs<'a> {
    fn new(agent: Option<ProcKey>, members: &[ProcKey], sources: &'a Sources<'a>) -> Self {
        let own: HashSet<ProcKey> = members.iter().copied().collect();
        let mut children: HashMap<ProcKey, Vec<ProcKey>> = HashMap::new();
        let mut top = Vec::new();
        for key in members.iter().filter(|key| Some(**key) != agent) {
            let mut above = sources.catalog.starter(key);
            for _ in 0..MAX_DEPTH {
                match above {
                    // Skip programs that have ended.
                    Some(starter) if Some(starter) != agent && !own.contains(&starter) => {
                        above = sources.catalog.starter(&starter);
                    }
                    _ => break,
                }
            }
            match above.filter(|starter| Some(*starter) != agent && own.contains(starter)) {
                Some(starter) => children.entry(starter).or_default().push(*key),
                None => top.push(*key),
            }
        }
        Self {
            sources,
            children,
            top,
        }
    }

    fn name(&self, key: ProcKey) -> &str {
        self.sources
            .catalog
            .get(&key)
            .map_or("", |meta| display_name(&meta.name))
    }

    fn command(&self, key: ProcKey) -> Option<&str> {
        self.sources.catalog.get(&key)?.command.as_deref()
    }

    /// Children without the console host Windows adds to every console program.
    fn below(&self, key: ProcKey) -> impl Iterator<Item = ProcKey> {
        self.children
            .get(&key)
            .into_iter()
            .flatten()
            .copied()
            .filter(|child| !is_console(self.name(*child)))
    }

    fn node(&self, key: ProcKey, depth: usize) -> Node {
        let mut members = vec![key];
        let mut usage = ProcUsage::default();
        add(&mut usage, self.sources.usage.get(&key));
        let mut children = Vec::new();
        if depth < MAX_DEPTH {
            for child in self.children.get(&key).into_iter().flatten() {
                let node = self.node(*child, depth + 1);
                members.extend_from_slice(&node.members);
                add(&mut usage, Some(&node.usage));
                children.push(node);
            }
        }
        children.sort_by(|left, right| {
            load(&right.usage)
                .total_cmp(&load(&left.usage))
                .then_with(|| left.label.cmp(&right.label))
                .then_with(|| left.key.pid.cmp(&right.key.pid))
        });
        cap(&mut usage);
        let name = self.name(key);
        Node {
            kind: NodeKind::Process,
            label: if name.is_empty() {
                format!("PID {}", key.pid)
            } else {
                name.to_string()
            },
            count: 1,
            key,
            members,
            usage,
            children,
        }
    }

    /// Follows the busiest branch and names each step once. Also returns the first program that
    /// is more than a shell.
    fn chain(top: &Node) -> (String, Option<ProcKey>) {
        let mut steps: Vec<(&str, usize)> = Vec::new();
        let mut first = None;
        let mut level = vec![top];
        for _ in 0..MAX_DEPTH {
            let Some(lead) = level.first() else {
                break;
            };
            let same: Vec<&Node> = level
                .iter()
                .copied()
                .filter(|node| node.label == lead.label)
                .collect();
            if first.is_none() && !is_shell(&lead.label) {
                first = Some(lead.key);
            }
            let full = steps.len() == MAX_CHAIN;
            match steps.last_mut() {
                // A launcher starting itself again is one step.
                Some((label, count)) if *label == lead.label => *count = same.len().max(*count),
                _ if full => {
                    steps.push(("…", 1));
                    break;
                }
                _ => steps.push((&lead.label, same.len())),
            }
            level = same
                .iter()
                .flat_map(|node| &node.children)
                .filter(|node| !is_console(&node.label))
                .collect();
            level.sort_by(|left, right| load(&right.usage).total_cmp(&load(&left.usage)));
        }
        let steps: Vec<String> = steps
            .into_iter()
            .map(|(label, count)| match count {
                1 => label.to_string(),
                _ => format!("{label} ×{count}"),
            })
            .collect();
        (steps.join(" › "), first)
    }

    /// Most telling work in a job: its own command line or that of a program below.
    fn work(&self, top: ProcKey) -> Option<Work> {
        let mut best: Option<Work> = None;
        let mut level = vec![top];
        for _ in 0..MAX_CHAIN {
            for key in &level {
                let next = describe_process(self.name(*key), self.command(*key));
                if let Some(next) = next
                    && best.as_ref().is_none_or(|best| next.kind < best.kind)
                {
                    best = Some(next);
                }
            }
            // The first program that states its work names the job, not the tools it uses.
            if best.as_ref().is_some_and(|best| best.kind < Kind::Git) {
                break;
            }
            level = level.iter().flat_map(|key| self.below(*key)).collect();
        }
        best
    }
}

fn is_console(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "conhost" | "openconsole" | "conhost.exe"
    )
}

fn jobs(
    node: &Node,
    task: Option<&AgentTask>,
    members: &[ProcKey],
    sources: &Sources,
) -> (Vec<Job>, Vec<Node>) {
    let agent = (node.kind == NodeKind::Agent).then_some(node.key);
    let programs = Programs::new(agent, members, sources);
    let agent_started = agent.and_then(|key| (sources.started)(key));
    let mut calls: Vec<Option<&AgentCall>> =
        task.iter().flat_map(|task| &task.calls).map(Some).collect();

    let mut top: Vec<(ProcKey, Option<u64>)> = programs
        .top
        .iter()
        .filter(|key| !is_console(programs.name(**key)))
        .map(|key| (*key, (sources.started)(*key)))
        .collect();
    top.sort_by_key(|(key, started)| (*started, key.start_time, key.pid));

    let mut jobs = Vec::new();
    let mut helpers = Vec::new();
    let matched = match_calls(&top, &mut calls, &programs);
    for ((key, started), call) in top.into_iter().zip(matched) {
        let single = programs.node(key, 0);
        if call.is_none() && agent.is_some() && is_helper(&programs, key, started, agent_started) {
            helpers.push(single);
            continue;
        }
        jobs.push(job(&programs, single, call, started));
    }
    for call in calls.into_iter().flatten() {
        // Without a program, a finished shell command only lacks its result.
        let shell = call.command.is_some();
        let shown = call
            .started_ms
            .is_none_or(|started| sources.now_ms.saturating_sub(started) >= SHOWN_CALL_MS);
        if shown && !shell {
            jobs.push(inner_job(call));
        }
    }
    (jobs, helpers)
}

/// Finds the call behind each top program: by its command, else the latest call before its start.
fn match_calls<'a>(
    top: &[(ProcKey, Option<u64>)],
    calls: &mut [Option<&'a AgentCall>],
    programs: &Programs,
) -> Vec<Option<&'a AgentCall>> {
    let mut matched: Vec<Option<&AgentCall>> = top
        .iter()
        .map(|(key, _)| {
            let command = programs.command(*key).map(letters)?;
            let index = calls.iter().position(|call| {
                call.and_then(|call| call.command.as_deref())
                    .map(letters)
                    .is_some_and(|wanted| {
                        let start: String = wanted.chars().take(60).collect();
                        start.len() >= 6 && command.contains(&start)
                    })
            })?;
            calls[index].take()
        })
        .collect();
    for ((key, started), matched) in top.iter().zip(&mut matched) {
        let Some(started) = started.filter(|_| matched.is_none()) else {
            continue;
        };
        if !is_shell(programs.name(*key)) {
            continue;
        }
        let index = calls
            .iter()
            .enumerate()
            .filter_map(|(index, call)| {
                let call = call.filter(|call| call.command.is_some())?;
                let before = (started + CLOCK_MS).checked_sub(call.started_ms?)?;
                // Calls of one message start together and in order.
                Some((before / (2 * CLOCK_MS), index))
            })
            .min()
            .map(|(_, index)| index);
        if let Some(index) = index {
            *matched = calls[index].take();
        }
    }
    matched
}

/// Letters and digits only. Shells quote the same command differently.
fn letters(text: &str) -> String {
    text.chars()
        .filter(|character| character.is_alphanumeric())
        .collect()
}

fn is_helper(
    programs: &Programs,
    key: ProcKey,
    started: Option<u64>,
    agent_started: Option<u64>,
) -> bool {
    let command = programs.command(key).unwrap_or_default();
    // Claude Code runs commands with a snapshot of the shell settings.
    if command.contains("shell-snapshots") {
        return false;
    }
    let early = match (started, agent_started) {
        (Some(started), Some(agent)) => started.saturating_sub(agent) < HELPER_MS,
        _ => false,
    };
    let lowered = command.to_ascii_lowercase();
    if early || lowered.contains("mcp") || lowered.contains("--ant-search-server") {
        return true;
    }
    let name = programs.name(key);
    // Agents run commands through a shell. Other direct children count only if they do known work.
    !is_shell(name)
        && agent_name(name, Some(command)).is_none()
        && programs
            .work(key)
            .is_none_or(|work| matches!(work.kind, Kind::Program | Kind::Script | Kind::Search))
}

fn job(programs: &Programs, node: Node, call: Option<&AgentCall>, started: Option<u64>) -> Job {
    let (chain, first) = Programs::chain(&node);
    let nested = agent_name(&node.label, programs.command(node.key)).is_some();
    let called = call
        .and_then(|call| call.command.as_deref())
        .and_then(describe);
    let running = programs.work(node.key);
    // A chain of commands is named after the step that runs now, if a program shows it.
    let current = first.and_then(|key| describe_process(programs.name(key), programs.command(key)));
    let kind = if nested {
        Kind::Subagent
    } else {
        [&current, &running, &called]
            .into_iter()
            .flatten()
            .map(|work| work.kind)
            .find(|kind| *kind < Kind::Script)
            .or_else(|| called.as_ref().or(running.as_ref()).map(|work| work.kind))
            .unwrap_or(Kind::Program)
    };
    let label = [&called, &running]
        .into_iter()
        .flatten()
        .find_map(|work| work.label.clone());
    let command = running
        .or(called)
        .map(|work| work.text)
        .filter(|text| *text != node.label);
    let purpose = call.and_then(|call| call.purpose.clone()).or(label);
    let (title, command) = match (purpose, command) {
        (Some(purpose), command) => (purpose, command),
        (None, Some(command)) => (command, None),
        (None, None) => (chain.clone(), None),
    };
    Job {
        kind,
        title,
        command,
        chain,
        started_ms: started.or_else(|| call?.started_ms),
        background: call.is_some_and(|call| call.background),
        usage: node.usage,
        gpu: gpu_loads(programs.sources.gpu_loads(), &node.members),
        ended: 0.0,
        nodes: vec![node],
    }
}

/// Work the agent does itself, without a program.
fn inner_job(call: &AgentCall) -> Job {
    let tool = call.tool.rsplit("__").next().unwrap_or(&call.tool);
    let subagent = matches!(tool, "Agent" | "Task" | "Workflow");
    Job {
        kind: if subagent {
            Kind::Subagent
        } else {
            Kind::Program
        },
        title: call.purpose.clone().unwrap_or_else(|| tool.to_string()),
        command: (call.purpose.is_some() && !subagent).then(|| tool.to_string()),
        chain: String::new(),
        started_ms: call.started_ms,
        background: call.background,
        nodes: Vec::new(),
        usage: ProcUsage::default(),
        gpu: GpuLoads::default(),
        ended: 0.0,
    }
}

/// Agents the extension should follow, with the settings folders their programs reveal.
pub fn watch(tree: &[Node], catalog: &Catalog) -> AgentWatch {
    let mut watch = AgentWatch::default();
    let mut folders = HashSet::new();
    for node in sessions(tree) {
        let mut sessions = Vec::new();
        for key in &node.members {
            if let Some(session) = catalog.agent_session(key)
                && !sessions.contains(&session.id)
            {
                sessions.push(session.id.clone());
            }
            if let Some(folder) = catalog
                .get(key)
                .and_then(|meta| settings_folder(meta.command.as_deref()?))
            {
                folders.insert(folder);
            }
        }
        let Some(agent) = catalog
            .get(&node.key)
            .filter(|_| node.kind == NodeKind::Agent)
            .and_then(|meta| agent_name(&meta.name, meta.command.as_deref()))
        else {
            continue;
        };
        if matches!(agent, "claude" | "codex")
            && watch.processes.len() < mon_plugin::protocol::MAX_AGENTS
        {
            sessions.sort();
            sessions.truncate(mon_plugin::protocol::MAX_AGENTS);
            watch.processes.push(AgentProcess {
                agent: agent.to_string(),
                pid: node.key.pid,
                start_time: node.key.start_time,
                sessions,
            });
        }
    }
    // A stable order keeps an unchanged list equal.
    watch
        .processes
        .sort_by_key(|process| (process.pid, process.start_time));
    watch.folders = folders.into_iter().collect();
    watch.folders.sort();
    watch
}

/// Claude Code starts commands with `source <settings>/shell-snapshots/…`. A path with spaces stands
/// in quotes or has them escaped.
fn settings_folder(command: &str) -> Option<String> {
    let at = command
        .find("/shell-snapshots/")
        .or_else(|| command.find("\\shell-snapshots\\"))?;
    let before = &command[..at];
    let quoted = before
        .rfind(['"', '\''])
        .map(|quote| &before[quote + 1..])
        // Otherwise the quote belongs to something else, such as the whole command.
        .filter(|path| path.starts_with('/') || path.chars().nth(1) == Some(':'))
        .filter(|path| !path.contains(" /"));
    let folder = quoted.map_or_else(
        || {
            let start = before
                .char_indices()
                .rev()
                .find(|(index, character)| match character {
                    '"' | '\'' | '=' => true,
                    ' ' => !before[..*index].ends_with('\\'),
                    _ => false,
                })
                .map_or(0, |(index, _)| index + 1);
            before[start..].replace("\\ ", " ")
        },
        str::to_string,
    );
    // Git Bash writes `/c/Users` for `C:/Users`.
    let mut characters = folder.chars();
    if cfg!(windows)
        && characters.next() == Some('/')
        && let Some(drive) = characters.next().filter(char::is_ascii_alphabetic)
        && characters.next() == Some('/')
    {
        return Some(format!("{}:{}", drive.to_ascii_uppercase(), &folder[2..]));
    }
    (!folder.is_empty()).then_some(folder)
}
