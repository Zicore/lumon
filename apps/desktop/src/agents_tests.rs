//! Agents page with synthetic agents: a computer under load, a quiet one and damaged data.

use std::collections::{BTreeMap, HashMap};

use eframe::egui::vec2;
use mon_collect::catalog::{Catalog, Platform};
use mon_collect::tree::{NodeKind, build_tree};
use mon_model::{
    AgentSession, ChurnGroup, Frame, GpuLoads, GpuMetric, Inherited, ProcKey, ProcMeta, ProcUsage,
    SystemMetric,
};
use mon_plugin::protocol::{AgentCall, AgentReport, AgentState, AgentTask};

use crate::agent_commands::Kind;
use crate::agent_work::{self, Board, Card, Reading, State, Which};
use crate::app::{App, Page};
use crate::tests::{Driver, page_texts_sized};
use crate::theme::Appearance;

/// Start of the scene in milliseconds since the Unix epoch.
fn begin() -> u64 {
    mon_runtime::now_ms() - 3 * 3600 * 1000
}

/// Windows start time of a process `seconds` after the scene began.
fn started(begin: u64, seconds: u64) -> u64 {
    (begin + seconds * 1000 + crate::details::FILETIME_UNIX_OFFSET_MS) * 10_000
}

struct Scene {
    begin: u64,
    catalog: Catalog,
    usage: HashMap<ProcKey, ProcUsage>,
    live: Vec<ProcKey>,
    tasks: Vec<AgentTask>,
    churn: Vec<ChurnGroup>,
    gpu_loads: BTreeMap<ProcKey, GpuLoads>,
    /// Load of the graphics cards, the main one last. `None` if the card does not report it.
    cards: Vec<Option<f32>>,
    /// Load of the whole processor if it differs from what the programs add up to.
    measured: Option<f32>,
}

impl Scene {
    fn new() -> Self {
        let mut scene = Self {
            begin: begin(),
            catalog: Catalog::for_platform(Platform::Windows),
            usage: HashMap::new(),
            live: Vec::new(),
            tasks: Vec::new(),
            churn: Vec::new(),
            gpu_loads: BTreeMap::new(),
            cards: Vec::new(),
            measured: None,
        };
        scene.add(1, None, 0, "explorer.exe", "explorer.exe", 0.2, 180);
        scene.add(4, None, 0, "System", "", 2.4, 90);
        scene.add(6, None, 0, "MsMpEng.exe", "MsMpEng.exe", 3.1, 310);
        scene.add(40, Some(1), 5, "Code.exe", "Code.exe .", 1.8, 1900);
        scene.add(50, Some(1), 5, "firefox.exe", "firefox.exe", 4.2, 3200);
        scene
    }

    /// Adds a process that started `at` seconds after the scene began.
    #[allow(clippy::too_many_arguments)]
    fn add(
        &mut self,
        pid: u32,
        parent: Option<u32>,
        at: u64,
        name: &str,
        command: &str,
        cpu: f32,
        megabytes: u64,
    ) -> ProcKey {
        let key = ProcKey {
            pid,
            start_time: started(self.begin, at),
        };
        let parent = parent.and_then(|pid| self.live.iter().find(|key| key.pid == pid).copied());
        self.catalog.insert(ProcMeta {
            key,
            parent,
            parent_pid: parent.map_or(0, |parent| parent.pid),
            name: name.to_string(),
            session: u32::from(pid > 6),
            command: Some(command.to_string()),
            directory: None,
            inherited: Default::default(),
        });
        self.live.push(key);
        self.usage.insert(
            key,
            ProcUsage {
                cpu_percent: cpu,
                private_bytes: megabytes << 20,
                private_working_set: megabytes << 20,
                threads: 8,
                ..ProcUsage::default()
            },
        );
        key
    }

    fn agent(&mut self, pid: u32, at: u64, name: &str, directory: &str, cpu: f32) -> ProcKey {
        let key = self.add(
            pid,
            Some(1),
            at,
            name,
            name.trim_end_matches(".exe"),
            cpu,
            420,
        );
        self.catalog.set_directory(&key, directory.to_string());
        key
    }

    fn task(
        &mut self,
        key: ProcKey,
        agent: &str,
        title: Option<&str>,
        state: AgentState,
        minutes: u64,
    ) {
        self.tasks.push(AgentTask {
            agent: agent.to_string(),
            pid: key.pid,
            start_time: key.start_time,
            session: format!("session-{}", key.pid),
            title: title.map(str::to_string),
            state,
            since_ms: Some(mon_runtime::now_ms() - minutes * 60_000),
            ..AgentTask::default()
        });
    }

    fn say(&mut self, request: &str, statement: &str) {
        let task = self.tasks.last_mut().unwrap();
        task.request = Some(request.to_string());
        task.statement = Some(statement.to_string());
    }

    fn call(&mut self, tool: &str, purpose: Option<&str>, command: Option<&str>, at: u64) {
        let started_ms = Some(self.begin + at * 1000);
        self.tasks.last_mut().unwrap().calls.push(AgentCall {
            tool: tool.to_string(),
            purpose: purpose.map(str::to_string),
            command: command.map(str::to_string),
            started_ms,
            background: false,
        });
    }

    fn report(&self) -> AgentReport {
        AgentReport {
            tasks: self.tasks.clone(),
        }
    }

    fn system(&self) -> SystemMetric {
        let used: f32 = self.usage.values().map(|usage| usage.cpu_percent).sum();
        SystemMetric {
            cpu_percent: self.measured.unwrap_or(used + 3.4).min(100.0),
            cpu_cores: vec![used.min(100.0); 16],
            logical_cpus: 16,
            memory_total_bytes: 64 << 30,
            memory_available_bytes: 21 << 30,
            gpus: self
                .cards
                .iter()
                .enumerate()
                .map(|(index, load)| GpuMetric {
                    utilization_percent: *load,
                    memory_total_bytes: Some((index as u64 * 30 + 2) << 30),
                    ..GpuMetric::default()
                })
                .collect(),
            ..SystemMetric::default()
        }
    }

    fn gpu_loads(&self) -> Vec<(ProcKey, GpuLoads)> {
        // As in the collector, only computers with several cards tell them apart.
        let several = self.cards.len() > 1;
        let loads = self.gpu_loads.iter().filter(|_| several);
        loads.map(|(key, loads)| (*key, *loads)).collect()
    }

    /// The present moment.
    fn frame(&self) -> Frame {
        Frame {
            time_ms: mon_runtime::now_ms(),
            interval_s: 1.0,
            system: self.system(),
            usage: self
                .usage
                .iter()
                .map(|(key, usage)| (*key, *usage))
                .collect(),
            churn: self.churn.clone(),
            gpu_loads: self.gpu_loads(),
        }
    }

    /// Load on the main card.
    fn gpu(&mut self, pid: u32, percent: f32, megabytes: u64) {
        self.gpu_on(self.cards.len() - 1, pid, percent, megabytes);
    }

    fn gpu_on(&mut self, card: usize, pid: u32, percent: f32, megabytes: u64) {
        let key = self.live.iter().find(|key| key.pid == pid).unwrap();
        let usage = self.usage.get_mut(key).unwrap();
        usage.gpu_percent = usage.gpu_percent.max(percent);
        usage.gpu_memory_bytes += megabytes << 20;
        self.gpu_loads.entry(*key).or_default()[card] = percent;
    }

    /// Ends a program whose last measured load still counts.
    fn end(&mut self, pid: u32) {
        self.live.retain(|key| key.pid != pid);
    }

    fn board(&self) -> Board {
        agent_work::build(&agent_work::Sources {
            tree: &build_tree(&self.live, &self.catalog, &self.usage),
            catalog: &self.catalog,
            usage: &self.usage,
            frame: Some(&self.frame()),
            report: Some(&self.report()),
            started: &|key| Some(key.start_time / 10_000 - crate::details::FILETIME_UNIX_OFFSET_MS),
            now_ms: mon_runtime::now_ms(),
        })
    }

    fn app(self) -> App {
        let mut app = App::for_test();
        let end = mon_runtime::now_ms();
        app.data.frames = (0..120u64)
            .map(|second| {
                let wave = |second: u64, pid: u32| {
                    0.8 + 0.35 * ((second as f32 / 7.0) + pid as f32 * 0.7).sin()
                        - if second < u64::from(pid % 90) {
                            0.45
                        } else {
                            0.0
                        }
                };
                Frame {
                    time_ms: end - (119 - second) * 1000,
                    interval_s: 1.0,
                    system: self.system(),
                    usage: self
                        .usage
                        .iter()
                        .map(|(key, usage)| {
                            let share = wave(second, key.pid) / wave(119, key.pid);
                            let cpu_percent = usage.cpu_percent * share;
                            (
                                *key,
                                ProcUsage {
                                    cpu_percent,
                                    ..*usage
                                },
                            )
                        })
                        .collect(),
                    churn: Vec::new(),
                    gpu_loads: self.gpu_loads(),
                }
            })
            .collect();
        app.data.tree = build_tree(&self.live, &self.catalog, &self.usage);
        app.agents = crate::agents::AgentsState::new(Some(self.report()));
        app.data.frames.last_mut().unwrap().churn = self.churn;
        app.data.catalog = self.catalog;
        app.data.live_usage = self.usage;
        app.data.live_usage.retain(|key, _| self.live.contains(key));
        app.data.live = self.live;
        app.data.generation = 1;
        app
    }
}

/// Several agents share the processor: tests, a build, a render, a left-over server.
fn busy() -> Scene {
    let mut scene = Scene::new();
    let now = 3 * 3600;

    let shop = scene.agent(
        100,
        600,
        "claude.exe",
        r"C:\dev\web-shop\.worktrees\checkout",
        1.6,
    );
    scene.add(
        101,
        Some(100),
        603,
        "node.exe",
        "node C:\\tools\\docs-mcp\\server.js",
        0.1,
        90,
    );
    let begin = now - 780;
    scene.add(
        110,
        Some(100),
        begin + 1,
        "bash.exe",
        "\"C:\\Git\\bin\\bash.exe\" -c \"(( BASH_VERSINFO[0] >= 5 )) && eval \"$(cat)\"\"",
        0.0,
        8,
    );
    scene.add(
        111,
        Some(110),
        begin + 1,
        "bash.exe",
        "\"C:\\Git\\usr\\bin\\bash.exe\" -c \"(( BASH_VERSINFO[0] >= 5 ))\"",
        0.0,
        9,
    );
    scene.add(112, Some(111), begin + 2, "node.exe", "\"C:\\Program Files\\nodejs\\node.exe\" C:\\dev\\web-shop\\node_modules\\pnpm\\bin\\pnpm.cjs exec playwright test checkout --workers=4", 0.1, 85);
    scene.add(
        113,
        Some(112),
        begin + 3,
        "node.exe",
        "node C:\\dev\\web-shop\\node_modules\\playwright\\cli.js test checkout --workers=4",
        1.2,
        190,
    );
    for worker in 0..4u32 {
        let pid = 120 + worker * 10;
        scene.add(
            pid,
            Some(113),
            begin + 8,
            "node.exe",
            "node playwright\\lib\\worker.js",
            1.9,
            240,
        );
        for page in 0..3u32 {
            scene.add(
                pid + 1 + page,
                Some(pid),
                begin + 9,
                "chrome.exe",
                "chrome.exe --headless --type=renderer",
                1.6 + page as f32 * 0.5,
                310,
            );
        }
    }
    scene.add(170, Some(100), begin + 400, "bash.exe", "bash.exe -c \"source /c/Users/dev/.claude/shell-snapshots/snapshot-1.sh 2>/dev/null || true && eval 'pnpm exec vite preview --port 5173' < /dev/null && pwd -P\"", 0.0, 8);
    scene.add(
        171,
        Some(170),
        begin + 401,
        "node.exe",
        "node C:\\dev\\web-shop\\node_modules\\vite\\bin\\vite.js preview --port 5173",
        0.3,
        130,
    );
    scene.task(
        shop,
        "claude",
        Some("Vouchers in the checkout"),
        AgentState::Working,
        14,
    );
    scene.say(
        "Customers should be able to redeem several vouchers in one order. Please check rounding with foreign currencies too.",
        "The rounding rules are in place. The browser tests now run through every combination of vouchers.",
    );
    scene.call(
        "Bash",
        Some("Run the checkout tests in the browser"),
        Some(
            "cd C:/dev/web-shop && pnpm exec playwright test checkout --workers=4 2>&1 | tail -40",
        ),
        begin,
    );
    scene.call(
        "Bash",
        None,
        Some("pnpm exec vite preview --port 5173"),
        begin + 400,
    );
    scene.tasks.last_mut().unwrap().calls[1].background = true;

    let search = scene.agent(200, 2400, "claude.exe", r"C:\dev\search-index", 0.9);
    let begin = now - 214;
    scene.add(210, Some(200), begin, "bash.exe", "bash.exe -c \"source /c/Users/dev/.claude/shell-snapshots/snapshot-2.sh 2>/dev/null || true && eval 'studio-run cpu --for \\\"Release build\\\" -- cargo build --release' < /dev/null && pwd -P\"", 0.0, 8);
    scene.add(
        211,
        Some(210),
        begin + 1,
        "cargo.exe",
        "cargo build --release",
        0.4,
        60,
    );
    for index in 0..8u32 {
        scene.add(
            212 + index,
            Some(211),
            begin + 40 + u64::from(index),
            "rustc.exe",
            "rustc --crate-name index --edition=2024",
            2.7,
            520,
        );
    }
    scene.task(
        search,
        "claude",
        Some("Rebuild the search index incrementally"),
        AgentState::Working,
        38,
    );
    scene.say(
        "A full rebuild takes 40 minutes. Only changed products should be indexed.",
        "The incremental path works. I compare its size and speed with a release build.",
    );
    scene.call(
        "Bash",
        None,
        Some("studio-run cpu --for \"Release build\" -- cargo build --release"),
        begin - 1,
    );

    let codex = scene.agent(300, 1200, "codex.exe", r"C:\dev\product-videos", 0.5);
    let begin = now - 1930;
    scene.add(
        310,
        Some(300),
        begin,
        "pwsh.exe",
        "pwsh.exe -NoProfile -Command \"blender -b shelf.blend -a\"",
        0.0,
        70,
    );
    scene.add(
        311,
        Some(310),
        begin + 1,
        "blender.exe",
        "blender -b shelf.blend -a",
        12.8,
        4100,
    );
    scene.task(
        codex,
        "codex",
        Some("Product video for the shelf"),
        AgentState::Working,
        41,
    );
    scene.say(
        "Render the shelf video in 4K.",
        "Frames 1 to 240 are done, 120 remain.",
    );
    scene.call("exec", None, Some("blender -b shelf.blend -a"), begin - 1);

    let review = scene.agent(
        400,
        9000,
        "claude.exe",
        r"C:\dev\web-shop\.worktrees\search-page",
        3.1,
    );
    scene.task(review, "claude", None, AgentState::Working, 3);
    scene.say(
        "Review the search page: accessibility, wording and performance. Report before you change anything.",
        "The keyboard order is wrong in the filter list. I look at the wording next.",
    );
    scene.call(
        "Agent",
        Some("Check the page with a screen reader"),
        None,
        now - 95,
    );

    let waiting = scene.agent(500, 8000, "claude.exe", r"C:\dev\billing", 0.0);
    scene.task(
        waiting,
        "claude",
        Some("Migrate invoices to the new format"),
        AgentState::Waiting,
        6,
    );
    scene.say(
        "Migrate the invoices.",
        "The migration drops an old column. May I run it on the test database?",
    );

    for (pid, title, directory, minutes) in [
        (600, "Release notes for version 2.4", r"C:\dev\web-shop", 23),
        (
            610,
            "Dark theme for the shop",
            r"C:\dev\web-shop\.worktrees\dark-theme",
            64,
        ),
        (
            620,
            "Upgrade the image library",
            r"C:\dev\product-videos",
            151,
        ),
    ] {
        let key = scene.agent(pid, 100, "claude.exe", directory, 0.0);
        scene.task(key, "claude", Some(title), AgentState::Idle, minutes);
    }

    // The agent of this server has ended.
    let server = scene.add(
        700,
        None,
        4000,
        "node.exe",
        "node C:\\dev\\billing\\node_modules\\vite\\bin\\vite.js dev",
        1.4,
        260,
    );
    scene
        .catalog
        .set_directory(&server, r"C:\dev\billing".to_string());
    let mut meta = scene.catalog.get(&server).unwrap().clone();
    meta.inherited = Inherited {
        sessions: vec![AgentSession {
            agent: "claude".to_string(),
            id: "0a1b2c3d-ended".to_string(),
        }],
        ..Inherited::default()
    };
    scene.catalog.insert(meta);
    scene
}

/// The render and the browser tests also use the graphics card. A test worker and some short
/// programs have just ended.
fn busy_with_graphics() -> Scene {
    let mut scene = busy();
    scene.cards = vec![None, Some(84.0)];
    scene.gpu(311, 71.0, 9400);
    scene.gpu(121, 4.0, 620);
    scene.gpu(50, 9.0, 1100);
    scene.gpu(4, 8.0, 300);
    scene.add(
        180,
        Some(113),
        10_000,
        "node.exe",
        "node worker.js",
        6.0,
        200,
    );
    scene.end(180);
    let starter = *scene.live.iter().find(|key| key.pid == 113).unwrap();
    for (parent, cpu_percent) in [(Some(starter), 3.0), (None, 2.0)] {
        scene.churn.push(ChurnGroup {
            parent,
            name: "git.exe".to_string(),
            count: 12,
            cpu_percent,
        });
    }
    scene
}

/// The integrated card shows the desktop, the dedicated one renders. The browser uses both.
fn two_cards() -> Scene {
    let mut scene = busy_with_graphics();
    scene.cards = vec![Some(37.0), Some(84.0)];
    scene.gpu_on(0, 50, 21.0, 0);
    scene.gpu_on(0, 4, 5.0, 0);
    scene.gpu_on(0, 171, 11.0, 90);
    scene
}

/// Two agents use different parts of the same card.
fn over_the_whole() -> Scene {
    let mut scene = busy_with_graphics();
    scene.cards = vec![None, Some(97.0)];
    scene.gpu(121, 60.0, 5200);
    scene.gpu(50, 12.0, 0);
    scene
}

/// Many agents started by another tool: no titles, long requests, several in one place. The
/// integrated card is idle.
fn crowded() -> Scene {
    let mut scene = busy_with_graphics();
    scene.cards = vec![Some(0.0), Some(84.0)];
    let now = 3 * 3600;
    for (pid, directory, title, request, name, command, load) in [
        (
            800,
            r"C:\dev\atlas\.worktrees\task-31",
            Some("Zoom keeps the center"),
            "> When I zoom, the map should stay where it is. That was the wish. Goal: keep the center",
            "python.exe",
            "python measure.py",
            6.0,
        ),
        (
            810,
            r"C:\dev\web-shop\.worktrees\task-7",
            None,
            "The customer's words: the basket is confusing and the total jumps around",
            "eslint.exe",
            "eslint src",
            4.0,
        ),
        (
            820,
            r"C:\dev\atlas",
            None,
            "> the map jumps when I zoom out quickly and then",
            "git.exe",
            "git log --stat",
            2.0,
        ),
        (
            830,
            r"C:\dev\atlas",
            None,
            "Read SHOP-12 and SHOP-15 first: they say what the customer wants from the new basket",
            "rg.exe",
            "rg basket",
            1.0,
        ),
    ] {
        let key = scene.agent(pid, 3000, "claude.exe", directory, 0.4);
        scene.add(pid + 1, Some(pid), now - 90, "bash.exe", "bash.exe", 0.0, 8);
        scene.add(pid + 2, Some(pid + 1), now - 89, name, command, load, 120);
        scene.task(key, "claude", title, AgentState::Working, 7);
        scene.say(request, "I look at the code first and measure afterwards.");
        scene.call("Bash", None, Some(command), now - 91);
    }
    scene
}

fn quiet() -> Scene {
    let mut scene = Scene::new();
    for (pid, title, directory, minutes) in [
        (600, "Release notes for version 2.4", r"C:\dev\web-shop", 23),
        (
            610,
            "Dark theme for the shop",
            r"C:\dev\web-shop\.worktrees\dark-theme",
            64,
        ),
    ] {
        let key = scene.agent(pid, 100, "claude.exe", directory, 0.0);
        scene.task(key, "claude", Some(title), AgentState::Idle, minutes);
    }
    scene
}

#[test]
fn a_busy_computer_is_explained_by_agent_and_task() {
    let board = busy().board();
    let agent = |pid: u32| {
        board
            .agents
            .iter()
            .find(|agent| agent.node.key.pid == pid)
            .unwrap()
    };

    let shop = agent(100);
    assert_eq!(shop.title, "Vouchers in the checkout");
    assert_eq!(shop.place.as_deref(), Some("web-shop · checkout"));
    assert_eq!(shop.state, State::Working);
    let titles: Vec<&str> = shop.jobs.iter().map(|job| job.title.as_str()).collect();
    assert_eq!(
        titles,
        [
            "Run the checkout tests in the browser",
            "pnpm exec vite preview --port 5173"
        ]
    );
    let tests = &shop.jobs[0];
    // The shell hides its command, so the call was found by its time.
    assert_eq!(tests.kind, Kind::Tests);
    assert_eq!(tests.chain, "bash › node ×4 › chrome ×12");
    assert!(
        tests
            .command
            .as_deref()
            .unwrap()
            .contains("playwright test checkout")
    );
    assert_eq!(shop.jobs[1].kind, Kind::Server);
    assert!(shop.jobs[1].background);
    assert_eq!(shop.helpers.len(), 1);

    let build = &agent(200).jobs[0];
    assert_eq!(
        (build.kind, build.title.as_str()),
        (Kind::Build, "Release build")
    );
    assert_eq!(build.command.as_deref(), Some("cargo build --release"));
    assert_eq!(build.chain, "bash › cargo › rustc ×8");

    assert_eq!(agent(300).name, "Codex");
    assert_eq!(agent(300).jobs[0].kind, Kind::Rendering);
    // Without a title, the place names the agent.
    assert_eq!(agent(400).title, "web-shop · search-page");
    assert_eq!(agent(400).jobs[0].kind, Kind::Subagent);
    assert_eq!(agent(500).state, State::Waiting);
    assert!(!agent(600).is_active());
    assert_eq!(agent(700).state, State::Left);
    assert_eq!(agent(700).jobs[0].kind, Kind::Server);

    let by_kind = board.by_kind(Reading::Cpu);
    assert_eq!(by_kind[0].0, Some(Kind::Tests));
    let shares = &board.processor.shares;
    let sum = shares.agents + shares.programs + shares.system + shares.unattributed;
    assert!((sum - shares.total).abs() < 0.1, "{shares:?}");
    assert!((shares.unattributed - 3.4).abs() < 0.1, "{shares:?}");
    assert_eq!(shares.top_programs[0].0, "firefox");
}

/// Programs that ended between two measurements count for the agent and task that started them.
#[test]
fn ended_programs_count_for_their_agent_and_task() {
    let before = busy().board();
    let scene = busy_with_graphics();
    let board = scene.board();
    let shop = |board: &Board| {
        let agent = board.agents.iter().find(|agent| agent.node.key.pid == 100);
        agent.unwrap().clone()
    };
    let (old, new) = (shop(&before), shop(&board));
    assert_eq!((new.ended, new.jobs[0].ended), (9.0, 9.0));
    assert!((new.usage.cpu_percent - old.usage.cpu_percent - 9.0).abs() < 0.01);
    assert!((new.jobs[0].usage.cpu_percent - old.jobs[0].usage.cpu_percent - 9.0).abs() < 0.01);
    assert!((board.processor.shares.agents - before.processor.shares.agents - 9.0).abs() < 0.01);
    // The scene leaves 3.4 points open. The ended worker was part of its total, the groups were not.
    assert!(
        board.processor.shares.unattributed < 1.0,
        "{:?}",
        board.processor.shares
    );
}

#[test]
fn load_without_a_known_origin_stays_visible() {
    let mut scene = busy();
    let known = scene.board().processor.shares;
    scene.churn.push(ChurnGroup {
        parent: None,
        name: "git.exe".to_string(),
        count: 40,
        cpu_percent: 2.0,
    });
    assert_eq!(scene.board().processor.shares, known);
}

#[test]
fn interrupts_count_for_the_system() {
    let scene = busy();
    let tree = build_tree(&scene.live, &scene.catalog, &scene.usage);
    let mut frame = scene.frame();
    frame.system.dpc_percent = 1.0;
    frame.system.interrupt_percent = 0.5;
    let shares = agent_work::build(&agent_work::Sources {
        tree: &tree,
        catalog: &scene.catalog,
        usage: &scene.usage,
        frame: Some(&frame),
        report: None,
        started: &|_| None,
        now_ms: 0,
    })
    .processor
    .shares;
    let before = scene.board().processor.shares;
    assert!((shares.system - before.system - 1.5).abs() < 0.01);
    assert!((before.unattributed - shares.unattributed - 1.5).abs() < 0.01);
}

/// Known load on a card: agents, other programs and the system.
fn known(card: &Card) -> (f32, f32, f32) {
    let shares = &card.shares;
    (shares.agents, shares.programs, shares.system)
}

#[test]
fn the_graphics_card_is_explained_like_the_processor() {
    let board = busy_with_graphics().board();
    // The integrated card reports nothing and no program uses it.
    let [card] = board.cards.as_slice() else {
        panic!("{:?}", board.cards);
    };
    assert_eq!((card.which, card.measured), (Which::At(1), Some(84.0)));
    assert_eq!(known(card), (75.0, 9.0, 8.0));
    // Different parts of the card work at the same time.
    assert_eq!((card.shares.total, card.shares.unattributed), (92.0, 0.0));
    assert_eq!(card.shares.top_programs[0].0, "firefox");
    assert_eq!(card.shares.top_system[0].0, "System");
    assert_eq!(board.by_kind(card.reading)[0].0, Some(Kind::Rendering));
    // The render keeps the computer busiest.
    assert_eq!(board.agents[0].node.key.pid, 300);

    let mut idle = busy();
    idle.cards = vec![Some(30.0)];
    let card = &idle.board().cards[0];
    assert_eq!(card.which, Which::Only);
    assert_eq!((card.shares.total, card.shares.unattributed), (30.0, 30.0));
    assert!(busy().board().cards.is_empty());
}

#[test]
fn each_graphics_card_counts_only_its_own_load() {
    let board = two_cards().board();
    let [main, integrated] = board.cards.as_slice() else {
        panic!("{:?}", board.cards);
    };
    assert_eq!((main.which, integrated.which), (Which::At(1), Which::At(0)));
    assert_eq!(known(main), (75.0, 9.0, 8.0));
    assert_eq!(known(integrated), (11.0, 21.0, 5.0));
    assert_eq!(integrated.shares.unattributed, 0.0);
    let shop = |board: &Board| {
        let agent = board.agents.iter().find(|agent| agent.node.key.pid == 100);
        let agent = agent.unwrap();
        board.cards_of(&agent.usage, &agent.gpu)
    };
    assert_eq!(shop(&board), [(Which::At(0), 11.0), (Which::At(1), 4.0)]);

    // Load without a program stays with the card that reports it.
    let mut scene = two_cards();
    scene.cards[0] = Some(60.0);
    let cards = scene.board().cards;
    assert_eq!(cards[0].shares.unattributed, 0.0);
    assert_eq!(cards[1].shares.unattributed, 23.0);

    // A card without a load of its own shows its programs and leaves the rest open.
    let mut scene = two_cards();
    scene.cards[0] = None;
    let cards = scene.board().cards;
    assert_eq!((cards[1].measured, cards[1].shares.total), (None, 37.0));
}

/// Recordings before format 8 know the load of a program but not its card.
#[test]
fn loads_of_an_unknown_card_are_not_compared_with_the_main_one() {
    let older = |mut scene: Scene| {
        scene.gpu_loads.clear();
        scene
    };
    let board = older(two_cards()).board();
    let [card] = board.cards.as_slice() else {
        panic!("{:?}", board.cards);
    };
    assert_eq!((card.which, card.measured), (Which::All, None));
    assert_eq!((card.shares.total, card.shares.unattributed), (115.0, 0.0));
    let mut app = older(two_cards()).app();
    let texts = page_texts_sized(&mut app, crate::agents::show, 1400.0, 3000.0);
    assert!(texts.contains("web-shop · checkout"), "{texts}");
    let mut driver = Driver::with_rail();
    let note = "Graphics cards  This recording does not tell which graphics card a program used. The loads cover all cards.";
    assert!(driver.find(&mut app, Page::Agents, note).is_some());

    // With a single card there is no doubt.
    let mut scene = older(busy_with_graphics());
    scene.cards = vec![Some(84.0)];
    let cards = scene.board().cards;
    assert_eq!(
        (cards[0].which, cards[0].measured),
        (Which::Only, Some(84.0))
    );
    assert_eq!(known(&cards[0]), (75.0, 9.0, 8.0));
}

/// Bar and rows name the same loads even if they add up to more than the card.
#[test]
fn loads_above_the_whole_card_are_not_scaled() {
    let scene = over_the_whole();
    let board = scene.board();
    let card = &board.cards[0];
    assert_eq!(known(card), (131.0, 12.0, 8.0));
    assert_eq!((card.shares.total, card.overlap()), (151.0, 54.0));
    let agents: f32 = board
        .agents
        .iter()
        .map(|agent| card.reading.of(&agent.usage, &agent.gpu))
        .sum();
    assert_eq!(agents, card.shares.agents);

    let mut app = scene.app();
    let mut driver = Driver::with_rail();
    for expected in [
        "GPU 1 · Graphics card: web-shop · checkout 60 %, Product video for the shelf 71 %, Other programs 12 %, System 8 %, Idle 3 %",
        "GPU 1 · Graphics card 97 % Programs can use different parts of the graphics card at the same time. Their loads then add up to more than the 97 % of the whole card.",
    ] {
        assert!(
            driver.find(&mut app, Page::Agents, expected).is_some(),
            "{expected}"
        );
    }
}

/// The load of the whole processor is a separate reading. Bar, agents and tasks still agree.
#[test]
fn processor_loads_above_the_measured_one_are_not_scaled() {
    let mut scene = busy();
    let used: f32 = scene.usage.values().map(|usage| usage.cpu_percent).sum();
    scene.measured = Some(used - 20.0);
    let board = scene.board();
    let card = &board.processor;
    assert!((card.overlap() - 20.0).abs() < 0.01, "{card:?}");
    assert_eq!(card.shares.unattributed, 0.0);
    let agents: f32 = board
        .agents
        .iter()
        .map(|agent| agent.usage.cpu_percent)
        .sum();
    assert_eq!(card.shares.agents, agents);
    let kinds: f32 = board.by_kind(Reading::Cpu).iter().map(|kind| kind.1).sum();
    assert!((kinds - agents).abs() < 0.01);
    let measured = crate::kit::percent(used - 20.0);
    let note = format!(
        "Processor {measured} Programs and the whole processor are measured at slightly different times. Together, the programs come to more than its {measured}."
    );
    let mut app = scene.app();
    let found = Driver::with_rail().find(&mut app, Page::Agents, &note);
    assert!(found.is_some(), "{note}");
}

#[test]
fn the_page_shows_the_graphics_card_for_agents_and_tasks() {
    let mut app = busy_with_graphics().app();
    let texts = page_texts_sized(&mut app, crate::agents::show, 1400.0, 3000.0);
    for expected in ["GPU 1", "84 %", "71 %"] {
        assert!(texts.contains(expected), "{expected}: {texts}");
    }
    let mut driver = Driver::with_rail();
    let bar = "GPU 1 · Graphics card: Product video for the shelf 71 %, web-shop · checkout 4 %, Other programs 9 %, System 8 %, Idle 16 %";
    assert!(driver.find(&mut app, Page::Agents, bar).is_some());

    let mut app = two_cards().app();
    let mut driver = Driver::with_rail();
    let bar = "GPU 0 · Graphics card: web-shop · checkout 11 %, Other programs 21 %, System 5 %, Idle 63 %";
    assert!(driver.find(&mut app, Page::Agents, bar).is_some());
    let mut app = busy().app();
    let texts = page_texts_sized(&mut app, crate::agents::show, 1400.0, 3000.0);
    assert!(!texts.contains("GPU"), "{texts}");
}

/// Sessions of other tools have no title. Their requests begin with quotes, headings and
/// instructions that name no agent.
#[test]
fn agents_without_a_title_are_named_by_their_place() {
    let board = crowded().board();
    let names: Vec<(&str, &str)> = [800, 810, 820, 830]
        .iter()
        .map(|pid| {
            let agent = board.agents.iter().find(|agent| agent.node.key.pid == *pid);
            let agent = agent.unwrap();
            (agent.label.as_str(), agent.title.as_str())
        })
        .collect();
    assert_eq!(
        names,
        [
            ("atlas · task-31", "Zoom keeps the center"),
            ("web-shop · task-7", "web-shop · task-7"),
            // Two agents in the same folder.
            (
                "atlas · the map jumps when I zoom out quickly and then",
                "atlas · the map jumps when I zoom out quickly and then"
            ),
            (
                "atlas · Read SHOP-12 and SHOP-15 first",
                "atlas · Read SHOP-12 and SHOP-15 first"
            ),
        ]
    );
}

#[test]
fn a_part_of_a_bar_leads_to_its_agent() {
    let mut app = busy_with_graphics().app();
    let mut driver = Driver::with_rail();
    let label = "search-index";
    let at = driver.find(&mut app, Page::Agents, label).unwrap();
    driver.click(&mut app, Page::Agents, at.x, at.y);
    let texts = driver.texts(&mut app, Page::Agents);
    assert!(texts.contains("Only changed products"), "{texts}");
}

/// The details beside the page name the same loads as its rows.
#[test]
fn details_name_the_load_on_each_card() {
    let mut app = two_cards().app();
    let key = *app.data.live.iter().find(|key| key.pid == 50).unwrap();
    let node = mon_collect::tree::build_flat(&[key], &app.data.catalog, &app.data.live_usage);
    app.selection = Some(app.data.pick(&node[0]));
    let texts = page_texts_sized(&mut app, crate::details::show, 400.0, 900.0);
    for expected in ["GPU 0\n21 %", "GPU 1\n9 %", "Graphics memory"] {
        assert!(texts.contains(expected), "{expected}: {texts}");
    }
}

#[test]
fn every_program_of_an_agent_appears_once() {
    let scene = busy();
    for agent in scene.board().agents {
        let mut shown: Vec<ProcKey> = agent
            .jobs
            .iter()
            .flat_map(|job| &job.nodes)
            .chain(&agent.helpers)
            .flat_map(|node| node.members.clone())
            .collect();
        if agent.node.kind == NodeKind::Agent {
            shown.push(agent.node.key);
        }
        shown.sort_by_key(|key| key.pid);
        let mut members = agent.members.clone();
        members.sort_by_key(|key| key.pid);
        assert_eq!(shown, members, "{}", agent.title);
    }
}

#[test]
fn without_the_extension_programs_still_name_the_work() {
    let mut scene = busy();
    scene.tasks.clear();
    let board = scene.board();
    let shop = board
        .agents
        .iter()
        .find(|agent| agent.node.key.pid == 100)
        .unwrap();
    assert_eq!(shop.title, "web-shop · checkout");
    assert_eq!(shop.state, State::Unknown);
    assert!(shop.is_active());
    assert_eq!(shop.jobs[0].kind, Kind::Tests);
    assert_eq!(
        shop.jobs[0].title,
        "pnpm exec playwright test checkout --workers=4"
    );
}

#[test]
fn one_process_with_several_sessions_is_split() {
    let mut scene = Scene::new();
    let codex = scene.agent(300, 0, "codex.exe", r"C:\dev\shop", 2.0);
    for (pid, session) in [(310, "one"), (320, "two")] {
        let key = scene.add(
            pid,
            Some(300),
            900,
            "pwsh.exe",
            "pwsh -Command \"cargo test\"",
            5.0,
            50,
        );
        let mut meta = scene.catalog.get(&key).unwrap().clone();
        meta.inherited = Inherited {
            sessions: vec![AgentSession {
                agent: "codex".to_string(),
                id: session.to_string(),
            }],
            ..Inherited::default()
        };
        scene.catalog.insert(meta);
        scene.task(codex, "codex", Some(session), AgentState::Working, 1);
        scene.tasks.last_mut().unwrap().session = session.to_string();
    }
    let board = scene.board();
    assert_eq!(board.agents.len(), 3);
    for session in ["one", "two"] {
        let agent = board
            .agents
            .iter()
            .find(|agent| agent.title == session)
            .unwrap();
        assert_eq!((agent.jobs.len(), agent.usage.cpu_percent), (1, 5.0));
    }
    let total: f32 = board
        .agents
        .iter()
        .map(|agent| agent.usage.cpu_percent)
        .sum();
    assert_eq!(total, 12.0);
}

#[test]
fn the_extension_learns_agents_sessions_and_folders() {
    let scene = busy();
    let tree = build_tree(&scene.live, &scene.catalog, &scene.usage);
    let watch = agent_work::watch(&tree, &scene.catalog);
    assert_eq!(watch.processes.len(), 8);
    assert!(
        watch
            .processes
            .iter()
            .any(|process| process.agent == "codex")
    );
    let folder = if cfg!(windows) {
        "C:/Users/dev/.claude"
    } else {
        "/c/Users/dev/.claude"
    };
    assert_eq!(watch.folders, [folder]);
}

/// The page opens from a card down to a single program, whose details lead back to the agent.
#[test]
fn a_card_leads_to_its_programs_and_back() {
    let mut app = busy().app();
    let mut driver = Driver::with_rail();
    let closed = driver.texts(&mut app, Page::Agents);
    assert!(closed.contains("Vouchers in the checkout"), "{closed}");
    assert!(closed.contains("Run the checkout tests in the browser"));
    assert!(!closed.contains("Customers should be able"), "{closed}");

    let head = "Vouchers in the checkout · 36 %";
    let at = driver.find(&mut app, Page::Agents, head).unwrap();
    driver.click(&mut app, Page::Agents, at.x, at.y);
    assert!(
        driver
            .texts(&mut app, Page::Agents)
            .contains("Customers should be able")
    );
    let at = driver.find(&mut app, Page::Agents, "node 112").unwrap();
    driver.click(&mut app, Page::Agents, at.x, at.y);
    assert_eq!(app.selection.as_ref().unwrap().key.pid, 112);

    // On other pages the details name the agent and link to it.
    let key = app.selection.as_ref().unwrap().key;
    app.page = Page::Processes;
    let details = page_texts_sized(&mut app, App::draw, 1400.0, 900.0);
    assert!(details.contains("Works for"), "{details}");
    assert!(
        details.contains("Vouchers in the checkout\nRun the checkout tests"),
        "{details}"
    );
    app.expanded.clear();
    crate::agents::open(&mut app, key);
    assert_eq!((app.page, app.expanded.len()), (Page::Agents, 1));
}

#[test]
fn a_long_list_of_programs_opens_and_closes() {
    let mut app = busy().app();
    let key = crate::agents::prepare(&mut app).agents[0].node.key;
    crate::agents::open(&mut app, key);
    let mut driver = Driver::with_rail();
    // Wait until the page has scrolled to the agent.
    for _ in 0..10 {
        driver.texts(&mut app, Page::Agents);
    }
    // Programs of the last test worker.
    assert!(driver.find(&mut app, Page::Agents, "node 150").is_none());
    let more = "8 more programs · 16 %";
    let at = driver.find(&mut app, Page::Agents, more).unwrap();
    driver.click(&mut app, Page::Agents, at.x, at.y);
    assert!(driver.find(&mut app, Page::Agents, more).is_none());
    let at = driver.find(&mut app, Page::Agents, "node 150").unwrap();
    driver.click(&mut app, Page::Agents, at.x, at.y);
    assert_eq!(app.selection.as_ref().unwrap().key.pid, 150);
    let fewer = "Show fewer programs";
    let at = driver.find(&mut app, Page::Agents, fewer).unwrap();
    driver.click(&mut app, Page::Agents, at.x, at.y);
    assert!(driver.find(&mut app, Page::Agents, more).is_some());
    assert!(driver.find(&mut app, Page::Agents, "node 150").is_none());
}

#[test]
fn agents_waiting_for_an_answer_stand_first() {
    let mut app = busy().app();
    let texts = page_texts_sized(&mut app, crate::agents::show, 1400.0, 3000.0);
    let at = |text: &str| {
        texts
            .find(text)
            .unwrap_or_else(|| panic!("{text}: {texts}"))
    };
    assert!(at("Migrate invoices") < at("Working agents"));
    assert!(at("Working agents") < at("Vouchers in the checkout\n"));
}

#[test]
fn past_moments_show_programs_without_the_present_texts() {
    let mut app = busy().app();
    app.cursor_ms = Some(app.data.frames[60].time_ms);
    let texts = Driver::with_rail().texts(&mut app, Page::Agents);
    assert!(
        texts.contains("Titles and tasks are not recorded"),
        "{texts}"
    );
    assert!(texts.contains("web-shop · checkout"), "{texts}");
    assert!(!texts.contains("Vouchers in the checkout"), "{texts}");
    assert!(!texts.contains("rounding rules"), "{texts}");
}

#[test]
fn the_page_is_offered_only_with_the_extension() {
    let mut app = busy().app();
    let mut driver = Driver::with_rail();
    assert!(driver.find(&mut app, Page::Overview, "Agents").is_some());
    app.agents = crate::agents::AgentsState::default();
    assert!(driver.find(&mut app, Page::Overview, "Agents").is_none());
    // Opened by a command line argument, the page explains what is missing.
    let texts = driver.texts(&mut app, Page::Agents);
    assert!(texts.contains("The Agents extension is off"), "{texts}");
    assert!(texts.contains("web-shop · checkout"), "{texts}");
}

/// Pictures of the page for review. See [`crate::snapshot`].
fn picture(app: &mut App, appearance: Appearance, name: &str) {
    picture_sized(app, appearance, name, vec2(1360.0, 860.0));
}

fn picture_sized(app: &mut App, appearance: Appearance, name: &str, size: eframe::egui::Vec2) {
    let folder = std::path::PathBuf::from(
        std::env::var_os("LUMON_SNAPSHOTS").expect("LUMON_SNAPSHOTS names a folder"),
    );
    crate::i18n::set_german(true, false);
    crate::snapshot::write(app, Page::Agents, appearance, size, &folder.join(name));
}

#[test]
#[ignore = "writes pictures to LUMON_SNAPSHOTS"]
fn snapshots_under_load() {
    let app = || busy_with_graphics().app();
    picture(&mut app(), Appearance::Dark, "busy.bmp");
    picture(&mut app(), Appearance::Light, "busy-light.bmp");
    let app = || crowded().app();
    picture(&mut app(), Appearance::Dark, "crowded.bmp");
    let size = vec2(1000.0, 1300.0);
    picture_sized(&mut app(), Appearance::Dark, "crowded-narrow.bmp", size);
}

#[test]
#[ignore = "writes pictures to LUMON_SNAPSHOTS"]
fn snapshots_of_graphics_cards() {
    let named = |scene: Scene| {
        let mut app = scene.app();
        let mut info = app.source().clone();
        info.gpu_names = vec![
            "Example Integrated Graphics".to_string(),
            "Example Dedicated Graphics".to_string(),
        ];
        app.sources.replace_for_test(info);
        app
    };
    picture(&mut named(two_cards()), Appearance::Dark, "two-cards.bmp");
    let mut app = named(over_the_whole());
    picture(&mut app, Appearance::Dark, "over-100.bmp");
    let mut app = named(two_cards());
    let agent = crate::agents::prepare(&mut app).agents[1].node.clone();
    app.select(app.data.pick(&agent));
    picture(&mut app, Appearance::Light, "two-cards-details.bmp");
    let mut scene = two_cards();
    scene.gpu_loads.clear();
    let mut app = named(scene);
    picture(&mut app, Appearance::Dark, "unknown-card.bmp");
}

/// The pictures in the README, in English and with sample data only. Run it alone, since the other
/// pictures switch the language: `-- --ignored pictures_for_the_readme`.
#[test]
#[ignore = "writes pictures to LUMON_SNAPSHOTS"]
fn pictures_for_the_readme() {
    let folder = std::path::PathBuf::from(
        std::env::var_os("LUMON_SNAPSHOTS").expect("LUMON_SNAPSHOTS names a folder"),
    );
    crate::i18n::set_german(false, false);
    // The sample data ends in several simultaneous problems. Show the calm before.
    let mut app = App::for_test();
    crate::demo::fill(&mut app.data);
    let calm = 720;
    let last = app.data.frames.last().unwrap().time_ms;
    app.data.frames.truncate(calm);
    let shift = last - app.data.frames[calm - 1].time_ms;
    for frame in &mut app.data.frames {
        frame.time_ms += shift;
    }
    let usage = app.data.frames[calm - 1].usage.iter().copied().collect();
    app.data.tree = build_tree(&app.data.live, &app.data.catalog, &usage);
    app.data.report = mon_diagnose::analyze(&app.data.frames[calm - 130..], &app.data.catalog);
    let size = vec2(1200.0, 800.0);
    for (app, page, name) in [
        (&mut app, Page::Overview, "lumon-overview.bmp"),
        (&mut two_cards().app(), Page::Agents, "lumon-agents.bmp"),
    ] {
        crate::snapshot::write(app, page, Appearance::Dark, size, &folder.join(name));
    }
}

#[test]
#[ignore = "writes pictures to LUMON_SNAPSHOTS"]
fn snapshots_in_other_states() {
    let mut app = busy_with_graphics().app();
    let shop = |app: &mut App| {
        let board = crate::agents::prepare(app);
        let agent = board.agents.iter().find(|agent| agent.node.key.pid == 100);
        agent.unwrap().clone()
    };
    let agent = shop(&mut app);
    let key = agent.node.key;
    crate::agents::open(&mut app, key);
    let top = agent.jobs[0].nodes[0].key;
    let programs = format!(
        "agents/{}/programs/{}-{}",
        agent.id, top.pid, top.start_time
    );
    app.expanded.insert(programs.clone());
    picture(&mut app, Appearance::Dark, "expanded.bmp");
    app.expanded.remove(&programs);
    let node = shop(&mut app).jobs[0].nodes[0].clone();
    app.select(app.data.pick(&node.children[0].children[0]));
    crate::agents::open(&mut app, key);
    picture(&mut app, Appearance::Dark, "details.bmp");
    let mut app = busy_with_graphics().app();
    let left = crate::agents::prepare(&mut app)
        .agents
        .iter()
        .find(|agent| agent.state == State::Left)
        .unwrap()
        .node
        .key;
    crate::agents::open(&mut app, left);
    app.expanded.clear();
    picture(&mut app, Appearance::Dark, "lower.bmp");
    picture(&mut quiet().app(), Appearance::Dark, "idle.bmp");
    picture(&mut Scene::new().app(), Appearance::Dark, "empty.bmp");
}

/// Settings folders with spaces stand in quotes or have the spaces escaped.
#[test]
fn settings_folders_may_contain_spaces() {
    let folder = |command: &str| {
        let mut scene = Scene::new();
        scene.agent(100, 1, "claude.exe", r"C:\dev\shop", 1.0);
        scene.add(101, Some(100), 2, "bash.exe", command, 0.0, 8);
        let tree = build_tree(&scene.live, &scene.catalog, &scene.usage);
        agent_work::watch(&tree, &scene.catalog).folders
    };
    let drive = if cfg!(windows) { "C:" } else { "/c" };
    let spaced = [format!("{drive}/Users/Max Muster/agent")];
    let plain = [format!("{drive}/Users/dev/.claude")];
    for (command, expected) in [
        (
            r#"bash.exe -c "source '/c/Users/Max Muster/agent/shell-snapshots/s-1.sh' && pwd -P""#,
            &spaced,
        ),
        (
            r#""C:\Program Files\Git\bin\bash.exe" -c "source \"/c/Users/Max Muster/agent/shell-snapshots/s-1.sh\"""#,
            &spaced,
        ),
        (
            r"/bin/bash -c source /c/Users/Max\ Muster/agent/shell-snapshots/s-1.sh && pwd -P",
            &spaced,
        ),
        (
            r#""C:\Program Files\Git\bin\bash.exe" -c "source /c/Users/dev/.claude/shell-snapshots/s-1.sh""#,
            &plain,
        ),
        (
            "/bin/bash -c source /c/Users/dev/.claude/shell-snapshots/s-1.sh && pwd -P",
            &plain,
        ),
    ] {
        assert_eq!(folder(command), *expected, "{command}");
    }
}

/// The agent of a selected leftover program is found later. The details follow the program into
/// the agent's row instead of calling it ended.
#[test]
fn details_follow_a_program_whose_agent_is_found_later() {
    let session = |id: &str| Inherited {
        sessions: vec![AgentSession {
            agent: "claude".to_string(),
            id: id.to_string(),
        }],
        partial: false,
    };
    let carry = |scene: &mut Scene, key: ProcKey| {
        let mut meta = scene.catalog.get(&key).unwrap().clone();
        meta.inherited = session("session-0001");
        scene.catalog.insert(meta);
    };
    let build = |found: bool| {
        let mut scene = Scene::new();
        scene.begin = 1_700_000_000_000;
        let server = scene.add(70, None, 5, "node.exe", "node server.js", 3.0, 80);
        carry(&mut scene, server);
        if found {
            scene.agent(100, 1, "claude.exe", r"C:\dev\shop", 1.0);
            // Another program of the same name shares its row in the process list.
            let other = scene.add(101, Some(100), 2, "node.exe", "node other.js", 9.0, 80);
            carry(&mut scene, other);
        }
        scene.app()
    };
    let mut app = build(false);
    let row = app
        .data
        .tree
        .iter()
        .find(|node| node.kind == NodeKind::Orphan)
        .unwrap();
    let selected = app.data.pick(row);
    app.selection = Some(selected.clone());
    let texts = page_texts_sized(&mut app, crate::details::show, 400.0, 900.0);
    assert!(texts.contains("The agent that started this has ended"));

    // The same computer a moment later. Each test app estimates the time of the boot anew, which can
    // differ, so the selection is bound to the second one.
    let mut app = build(true);
    app.selection = Some(app.data.pick(&selected));
    let texts = page_texts_sized(&mut app, crate::details::show, 400.0, 900.0);
    assert!(!texts.contains("No longer running"), "{texts}");
    assert!(!texts.contains("The agent that started this has ended"));
    assert!(texts.contains("claude › …"), "{texts}");
    let followed = app.selection.as_ref().unwrap();
    assert_eq!((followed.kind, followed.key.pid), (NodeKind::Process, 70));
    assert_eq!(
        followed.members.len(),
        1,
        "Aktionen treffen nur dieses Programm"
    );

    // The process tree names rows with their PID. They are running programs as well.
    app.process_view = crate::data::ProcessView::Tree;
    app.data.prepare_view(None, app.process_view);
    let raw =
        mon_collect::tree::build_flat(&[followed.key], &app.data.catalog, &app.data.live_usage);
    app.selection = Some(app.data.pick(&raw[0]));
    let texts = page_texts_sized(&mut app, crate::details::show, 400.0, 900.0);
    assert!(!texts.contains("No longer running"), "{texts}");
    app.process_view = crate::data::ProcessView::Grouped;
    let texts = page_texts_sized(&mut app, crate::details::show, 400.0, 900.0);
    assert!(!texts.contains("No longer running"), "{texts}");
}
