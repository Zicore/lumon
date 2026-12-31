//! Resolves who started each process, even after the processes in between have exited.
//!
//! The parent chain comes first. Where it breaks, the agent session inherited through the
//! environment takes over (see [`Inherited`](mon_model::Inherited)). Everything derives from
//! process metadata alone, so recordings and other readers reach the same result.
//!
//! An agent doesn't carry its own session. A child that does proves the link, as does a session ID
//! on the agent's command line. MSYS shells hide their environment, so a shell without a known
//! parent takes the session its children carry.

use std::collections::{HashMap, HashSet};

use mon_model::{AgentSession, ProcKey, ProcMeta};

use crate::catalog::{
    Platform, agent_name, is_linux_shell, is_linux_system, is_shell, is_system_process,
};

/// Bounds the walk up one parent chain. Links from external sources can form cycles.
const MAX_WALK: usize = 256;
/// Agents to consider for a process whose parent is unknown.
const MAX_CANDIDATES: usize = 16;

/// Origin of one process.
#[derive(Clone, Debug)]
pub(crate) struct Origin {
    /// The parent or, if that link is lost, the agent whose session this process belongs to.
    /// Following it always ends.
    pub starter: Option<ProcKey>,
    /// Outermost process below the shell or operating system.
    pub program: ProcKey,
    /// Agent name if this process is an agent itself.
    pub name: Option<&'static str>,
    /// Outermost agent, possibly this process or one that has exited.
    pub agent: Option<(ProcKey, &'static str)>,
    /// Session this process belongs to if the agent's own process is unknown.
    pub session: Option<AgentSession>,
    /// Children are independent programs, as with desktop shells and service managers.
    pub launches: bool,
}

#[derive(Clone, Copy)]
struct Facts {
    agent: Option<&'static str>,
    /// Launches independent programs on behalf of the user or the operating system.
    system: bool,
    linux_shell: bool,
}

/// A session and the process whose environment names it.
#[derive(Clone, Debug)]
struct Carried {
    session: AgentSession,
    carrier: ProcKey,
}

#[derive(Default)]
pub(crate) struct Origins {
    by_process: HashMap<ProcKey, Origin>,
    /// Sessions of processes whose parent is unknown.
    lost: HashMap<ProcKey, Vec<Carried>>,
    /// Agent processes running a session, the latest first, each with the process that proves it.
    agents: HashMap<AgentSession, Vec<(ProcKey, ProcKey)>>,
    /// Agent taking in a process whose parent is unknown, and the process that proves it.
    adopters: HashMap<ProcKey, (ProcKey, ProcKey)>,
    /// Most recent session of an agent process.
    current: HashMap<ProcKey, Carried>,
}

fn age(key: &ProcKey) -> (u64, u32) {
    (key.start_time, key.pid)
}

/// Linux hands orphaned processes to init or the user's service manager.
fn adopts_orphans(meta: &ProcMeta) -> bool {
    meta.key.pid == 1 || meta.name == "init" || meta.name.starts_with("systemd")
}

/// Session the agent was asked to run, e.g. `claude --resume <id>` or `codex resume <id>`. A fork
/// continues under a new ID.
fn session_in_command(agent: &str, command: &str) -> Option<AgentSession> {
    let words: Vec<&str> = command
        .split_whitespace()
        .map(|word| word.trim_matches('"'))
        .collect();
    if words.contains(&"--fork-session") {
        return None;
    }
    let is_id = |text: &str| {
        text.len() == 36
            && text.bytes().enumerate().all(|(index, byte)| match index {
                8 | 13 | 18 | 23 => byte == b'-',
                _ => byte.is_ascii_hexdigit(),
            })
    };
    let names = ["--resume", "--session-id", "-r", "resume"];
    let id = words
        .iter()
        .filter_map(|word| word.split_once('='))
        .chain(words.windows(2).map(|pair| (pair[0], pair[1])))
        .find(|(name, value)| names.contains(name) && is_id(value))?
        .1;
    Some(AgentSession {
        agent: agent.to_string(),
        id: id.to_ascii_lowercase(),
    })
}

impl Origins {
    pub fn compute(metas: &HashMap<ProcKey, ProcMeta>, platform: Platform) -> Self {
        let windows = platform == Platform::Windows;
        let facts: HashMap<ProcKey, Facts> = metas
            .values()
            .map(|meta| {
                let facts = Facts {
                    agent: agent_name(&meta.name, meta.command.as_deref()),
                    system: if windows {
                        is_shell(&meta.name) || is_system_process(&meta.name)
                    } else {
                        is_linux_system(meta)
                    },
                    linux_shell: !windows && is_linux_shell(&meta.name),
                };
                (meta.key, facts)
            })
            .collect();
        let mut origins = Self::default();
        for meta in metas.values() {
            if let (Some(agent), Some(command)) = (facts[&meta.key].agent, &meta.command)
                && let Some(session) = session_in_command(agent, command)
            {
                origins.prove(&session, meta.key, meta.key);
            }
            for session in &meta.inherited.sessions {
                origins.trace(session, meta, metas, &facts, windows);
            }
        }
        for carried in origins.lost.values_mut() {
            settle(carried);
        }
        origins.lost.retain(|_, carried| !carried.is_empty());
        for agents in origins.agents.values_mut() {
            agents.sort_by_key(|(agent, _)| std::cmp::Reverse(age(agent)));
        }
        origins.adopt(metas, windows);
        origins.resolve_all(metas, &facts, windows);
        origins
    }

    /// Records that `agent` runs this session, as shown by `proof`.
    fn prove(&mut self, session: &AgentSession, agent: ProcKey, proof: ProcKey) {
        let agents = self.agents.entry(session.clone()).or_default();
        match agents.iter_mut().find(|(known, _)| *known == agent) {
            Some((_, known)) if age(&proof) < age(known) => *known = proof,
            Some(_) => {}
            None => agents.push((agent, proof)),
        }
        let newer = self.current.get(&agent).is_none_or(|known| {
            (age(&proof), &session.id) > (age(&known.carrier), &known.session.id)
        });
        if newer {
            self.current.insert(
                agent,
                Carried {
                    session: session.clone(),
                    carrier: proof,
                },
            );
        }
    }

    /// Follows the parents of a process that carries a session, up to the agent running it or to
    /// where the chain breaks.
    fn trace(
        &mut self,
        session: &AgentSession,
        meta: &ProcMeta,
        metas: &HashMap<ProcKey, ProcMeta>,
        facts: &HashMap<ProcKey, Facts>,
        windows: bool,
    ) {
        let mut top = meta;
        // Everything between the top and the carrier must hide its environment or carry the
        // session. Otherwise the top is some other program that merely passed the session on.
        let mut related = true;
        for _ in 0..MAX_WALK {
            let parent = top.parent.and_then(|parent| metas.get(&parent));
            let parent_carries =
                parent.is_some_and(|parent| parent.inherited.sessions.contains(session));
            if parent_carries {
                return;
            }
            let Some(parent) = parent.filter(|parent| windows || !adopts_orphans(parent)) else {
                // An agent stands on its own, whatever it was started from.
                if related && facts[&top.key].agent.is_none() {
                    self.lost.entry(top.key).or_default().push(Carried {
                        session: session.clone(),
                        carrier: meta.key,
                    });
                }
                return;
            };
            let parent_facts = facts[&parent.key];
            if parent_facts.system {
                return;
            }
            match parent_facts.agent {
                Some(agent) if agent == session.agent => {
                    self.prove(session, parent.key, meta.key);
                    return;
                }
                Some(_) => related = false,
                None => related &= parent.inherited.partial,
            }
            top = parent;
        }
    }

    /// Finds the agent for each process whose parent is unknown. A resumed session continues in the
    /// newer process, so the latest agent takes over. An agent never takes in a program it descends
    /// from: a program left running can itself resume its session. The fixed order gives every
    /// reader the same result.
    fn adopt(&mut self, metas: &HashMap<ProcKey, ProcMeta>, windows: bool) {
        let mut lost: Vec<ProcKey> = self.lost.keys().copied().collect();
        lost.sort_by_key(age);
        for key in lost {
            let adopter = self.lost[&key]
                .iter()
                .filter_map(|carried| self.agents.get(&carried.session))
                .flatten()
                .take(MAX_CANDIDATES)
                .find(|(agent, _)| !self.may_descend(*agent, key, metas, windows))
                .copied();
            if let Some(adopter) = adopter {
                self.adopters.insert(key, adopter);
            }
        }
    }

    /// Does `key` descend from `ancestor`? Also true for chains too long to tell.
    fn may_descend(
        &self,
        key: ProcKey,
        ancestor: ProcKey,
        metas: &HashMap<ProcKey, ProcMeta>,
        windows: bool,
    ) -> bool {
        let mut current = key;
        for _ in 0..MAX_WALK {
            if current == ancestor {
                return true;
            }
            match self.starter(&current, metas, windows) {
                Some(starter) => current = starter,
                None => return false,
            }
        }
        true
    }

    /// The known parent or, if that link is lost, the agent that took this process in.
    fn starter(
        &self,
        key: &ProcKey,
        metas: &HashMap<ProcKey, ProcMeta>,
        windows: bool,
    ) -> Option<ProcKey> {
        let parent = metas[key].parent.and_then(|parent| metas.get(&parent));
        match parent {
            Some(parent) if windows || !adopts_orphans(parent) => Some(parent.key),
            _ => self
                .adopters
                .get(key)
                .map(|(agent, _)| *agent)
                .or(parent.map(|parent| parent.key)),
        }
    }

    fn resolve_all(
        &mut self,
        metas: &HashMap<ProcKey, ProcMeta>,
        facts: &HashMap<ProcKey, Facts>,
        windows: bool,
    ) {
        self.by_process.reserve(metas.len());
        let mut path = Vec::new();
        let mut on_path = HashSet::new();
        // A fixed order cuts cycles at the same link every time.
        let mut keys: Vec<ProcKey> = metas.keys().copied().collect();
        keys.sort_unstable_by_key(age);
        for key in keys {
            path.clear();
            on_path.clear();
            let mut next = Some(key);
            while let Some(key) = next
                && !self.by_process.contains_key(&key)
                && on_path.insert(key)
            {
                path.push(key);
                next = self.starter(&key, metas, windows);
            }
            // Cut a cycle at its last link so every chain ends and every process stays visible.
            let mut next = next.filter(|key| self.by_process.contains_key(key));
            while let Some(key) = path.pop() {
                let origin = self.resolve(key, next, facts);
                self.by_process.insert(key, origin);
                next = Some(key);
            }
        }
    }

    fn resolve(
        &self,
        key: ProcKey,
        starter: Option<ProcKey>,
        facts: &HashMap<ProcKey, Facts>,
    ) -> Origin {
        let own = facts[&key];
        let above = starter.map(|starter| (facts[&starter], &self.by_process[&starter]));
        let session = self.lost.get(&key).and_then(|carried| carried.first());
        // The children of a login shell are separate programs. A shell inside a program or agent
        // belongs to it along with everything it starts.
        let inside = match above {
            Some((facts, _)) if !facts.system && !facts.linux_shell => true,
            Some((facts, origin)) if !facts.system => !origin.launches,
            _ => session.is_some(),
        };
        let launches = own.system || (own.linux_shell && !inside);
        let own_agent = own.agent.map(|name| (key, name));
        let (program, agent, session) = match above {
            Some((_, above)) if !above.launches => (
                above.program,
                above.agent.or(own_agent),
                above.session.clone(),
            ),
            _ => (
                key,
                own_agent,
                session.map(|carried| carried.session.clone()),
            ),
        };
        Origin {
            starter,
            program,
            name: own.agent,
            agent,
            session: session.filter(|_| agent.is_none()),
            launches,
        }
    }

    pub fn get(&self, key: &ProcKey) -> Option<&Origin> {
        self.by_process.get(key)
    }

    /// Processes whose metadata the origin of `key` depends on, besides its parent.
    pub fn evidence(&self, key: &ProcKey) -> impl Iterator<Item = ProcKey> {
        self.lost
            .get(key)
            .into_iter()
            .flatten()
            .map(|carried| carried.carrier)
            .chain(self.adopters.get(key).map(|(_, proof)| *proof))
    }

    /// Earliest known process of a session whose agent is unknown.
    pub fn first_of(&self, session: &AgentSession) -> Option<ProcKey> {
        self.lost
            .iter()
            .filter(|(_, carried)| carried.iter().any(|item| item.session == *session))
            .map(|(key, _)| *key)
            .min_by_key(age)
    }

    /// Session a process was started from, or the one an agent currently runs.
    pub fn session_of<'a>(
        &'a self,
        key: &ProcKey,
        metas: &'a HashMap<ProcKey, ProcMeta>,
    ) -> Option<&'a AgentSession> {
        let mut carried: Vec<&AgentSession> = Vec::new();
        let mut current = *key;
        loop {
            let origin = self.by_process.get(&current)?;
            if let Some(agent) = origin.name {
                return carried
                    .into_iter()
                    .find(|session| session.agent == agent)
                    .or_else(|| self.current.get(&current).map(|item| &item.session));
            }
            carried.extend(&metas.get(&current)?.inherited.sessions);
            match origin.starter {
                Some(starter) if !self.by_process.get(&starter)?.launches => current = starter,
                _ => return self.lost.get(&current)?.first().map(|item| &item.session),
            }
        }
    }
}

/// Reduces what was found for one process to a reliable, stable list.
fn settle(carried: &mut Vec<Carried>) {
    carried.sort_by(|left, right| {
        (&left.session, age(&left.carrier)).cmp(&(&right.session, age(&right.carrier)))
    });
    carried.dedup_by(|later, first| later.session == first.session);
    // Children naming different sessions of one agent don't say which of them started this process.
    if carried
        .windows(2)
        .any(|pair| pair[0].session.agent == pair[1].session.agent)
    {
        carried.clear();
    }
}
