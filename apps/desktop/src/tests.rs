//! Exercise all pages headlessly. Empty datasets, history and boundary values occur in normal use
//! and must never crash the app.

use std::collections::HashMap;

use eframe::egui::{self, Rect, pos2};
use mon_collect::catalog::Catalog;
use mon_collect::tree::build_tree;
use mon_diagnose::analyze;
use mon_model::{
    ChurnGroup, DiskMetric, FanMetric, Frame, GpuMetric, ProbeMetric, ProcKey, ProcMeta, ProcUsage,
    SensorMetric, SystemMetric,
};

use crate::app::{App, Page};
use crate::data::Review;
use crate::{history, overview, processes, resources, storage};

const PAGES: [Page; 14] = [
    Page::Computers,
    Page::Overview,
    Page::Agents,
    Page::Processes,
    Page::Analysis,
    Page::Cpu,
    Page::Memory,
    Page::Disks,
    Page::Gpu,
    Page::Network,
    Page::History,
    Page::Autostarts,
    Page::Sensors,
    Page::Settings,
];

fn key(pid: u32) -> ProcKey {
    ProcKey {
        pid,
        start_time: u64::from(pid),
    }
}

fn fill_catalog(catalog: &mut Catalog) {
    let mut add = |pid: u32, parent: Option<u32>, name: &str, session: u32| {
        catalog.insert(ProcMeta {
            key: key(pid),
            parent: parent.map(key),
            parent_pid: parent.unwrap_or(0),
            name: name.to_string(),
            session,
            command: Some(format!("{name} --flag")),
            directory: None,
            inherited: Default::default(),
        });
    };
    add(1, None, "explorer.exe", 1);
    add(5, None, "svchost.exe", 0);
    add(10, Some(1), "firefox.exe", 1);
    add(11, Some(10), "firefox.exe", 1);
    add(20, Some(1), "codex.exe", 1);
    add(21, Some(20), "node.exe", 1);
    // Exited processes may have an unknown parent and an empty name.
    add(30, Some(999), "", 1);
}

/// Frames that trigger many findings at once.
fn stressed_frame(time_ms: u64) -> Frame {
    Frame {
        time_ms,
        interval_s: 1.0,
        system: SystemMetric {
            cpu_percent: 98.0,
            cpu_cores: vec![100.0; 32],
            cpu_mhz: 3200.0,
            cpu_limit_percent: 70.0,
            thermal_zone_c: Some(95.0),
            dpc_percent: 20.0,
            interrupt_percent: 5.0,
            logical_cpus: 32,
            ready_threads: 300,
            memory_available_bytes: 1 << 30,
            memory_total_bytes: 64 << 30,
            commit_used_bytes: 66 << 30,
            commit_limit_bytes: 68 << 30,
            pages_in_per_s: 9000.0,
            pages_out_per_s: 4000.0,
            net_down_per_s: 5.0e8,
            net_up_per_s: 2.0e8,
            disks: vec![DiskMetric {
                label: "C".to_string(),
                latency_ms: 300.0,
                queue: 64.0,
                transfers_per_s: 9000.0,
                read_per_s: 1.0e9,
                write_per_s: 1.0e9,
                free_percent: Some(1.0),
                busy_percent: 100.0,
            }],
            gpus: vec![GpuMetric {
                utilization_percent: Some(100.0),
                temperature_c: Some(92.0),
                fan_percent: Some(100.0),
                power_w: Some(600.0),
                memory_used_bytes: Some(32 << 30),
                memory_total_bytes: Some(32 << 30),
                shared_used_bytes: None,
            }],
            gpu_main_only: false,
            sensors: None,
            probes: ProbeMetric {
                sched_normal_ms: 900.0,
                sched_high_ms: 800.0,
                io_ms: 2000.0,
                ui_ms: 2000.0,
                hung_pid: Some(10),
                blocked_by_pid: Some(21),
                foreground_pid: Some(10),
            },
            process_starts_per_s: 400.0,
            starts_exact: true,
            events_lost: 12,
            net_per_process: true,
        },
        usage: vec![
            (
                key(11),
                ProcUsage {
                    cpu_percent: 60.0,
                    read_bytes_per_s: 1.0e9,
                    write_bytes_per_s: 1.0e9,
                    hard_faults_per_s: 900.0,
                    private_bytes: 50 << 30,
                    private_working_set: 20 << 30,
                    ready_threads: 100,
                    threads: 200,
                    gpu_percent: 99.0,
                    gpu_memory_bytes: 30 << 30,
                    net_received_per_s: 2.5e6,
                    net_sent_per_s: 1.5e5,
                },
            ),
            (
                key(21),
                ProcUsage {
                    cpu_percent: 30.0,
                    ..ProcUsage::default()
                },
            ),
        ],
        churn: vec![ChurnGroup {
            parent: Some(key(20)),
            name: "pytest".to_string(),
            count: 400,
            cpu_percent: 8.0,
        }],
        gpu_loads: Vec::new(),
    }
}

fn run_page(app: &mut App, page: Page) {
    run_page_in_theme(app, page, crate::theme::Appearance::Dark);
}

fn run_page_in_theme(app: &mut App, page: Page, appearance: crate::theme::Appearance) {
    let context = egui::Context::default();
    crate::theme::install(&context);
    crate::theme::choose(&context, appearance, false).unwrap();
    let input = egui::RawInput {
        screen_rect: Some(Rect::from_min_max(pos2(0.0, 0.0), pos2(1400.0, 900.0))),
        ..egui::RawInput::default()
    };
    // Run two passes. The first measures fonts and windows, and failures often appear only
    // afterward.
    for _ in 0..2 {
        let mut output = context.run_ui(input.clone(), |ui| {
            app.page = page;
            match page {
                Page::Computers => crate::computers::show(app, ui),
                Page::Overview => overview::show(app, ui),
                Page::Agents => crate::agents::show(app, ui),
                Page::Processes => processes::show(app, ui),
                Page::Analysis => crate::analysis::show(app, ui),
                Page::Cpu => resources::cpu(app, ui),
                Page::Memory => resources::memory(app, ui),
                Page::Disks => resources::disks(app, ui),
                Page::Gpu => resources::gpu(app, ui),
                Page::Network => resources::network(app, ui),
                Page::Storage => storage::show(app, ui),
                Page::History => history::show(app, ui),
                Page::Autostarts => crate::autostarts::show(app, ui),
                Page::Sensors => crate::devices::sensors(app, ui),
                Page::Settings => crate::settings::show(app, ui),
            }
            crate::details::show(app, ui);
        });
        // No renderer collects textures in headless tests.
        output.textures_delta.clear();
    }
}

#[test]
fn light_theme_renders_all_pages_and_maps_with_details() {
    let mut app = loaded_app();
    app.demo = true;
    app.selection = app.data.tree.first().map(|node| app.data.pick(node));
    for page in PAGES.into_iter().chain([Page::Storage]) {
        run_page_in_theme(&mut app, page, crate::theme::Appearance::Light);
    }
    app.memory_map = true;
    app.memory_map_free = true;
    run_page_in_theme(&mut app, Page::Memory, crate::theme::Appearance::Light);
    app.storage.use_demo();
    run_page_in_theme(&mut app, Page::Storage, crate::theme::Appearance::Light);
}

fn loaded_app() -> App {
    let mut app = App::for_test();
    fill_catalog(&mut app.data.catalog);
    app.data.frames = (0..300u64)
        .map(|second| stressed_frame(1_000_000 + second * 1000))
        .collect();
    let usage: HashMap<ProcKey, ProcUsage> = app.data.frames[299].usage.iter().copied().collect();
    let live: Vec<ProcKey> = [1, 5, 10, 11, 20, 21, 30].map(key).to_vec();
    app.data.tree = build_tree(&live, &app.data.catalog, &usage);
    app.data.report = analyze(&app.data.frames[170..], &app.data.catalog);
    app.data.generation = 1;
    app.data.prepare_sparks(None);
    app
}

#[test]
fn empty_app_renders_every_page() {
    let mut app = App::for_test();
    for page in PAGES {
        run_page(&mut app, page);
    }
}

#[test]
fn stressed_data_renders_every_page_with_details() {
    let mut app = loaded_app();
    assert!(app.data.report.hang_active);
    assert!(app.data.report.findings.len() > 5);
    app.selection = app.data.tree.first().map(|node| app.data.pick(node));
    for page in PAGES {
        run_page(&mut app, page);
    }
}

#[test]
fn cursor_positions_at_and_beyond_the_edges_are_safe() {
    let mut app = loaded_app();
    for cursor in [0, 1_000_000, 1_150_000, 1_299_000, u64::MAX / 2] {
        app.cursor_ms = Some(cursor);
        app.data.prepare_cursor(app.cursor_ms);
        app.data.prepare_sparks(app.cursor_ms);
        for page in PAGES {
            run_page(&mut app, page);
        }
    }
}

#[test]
fn frozen_and_review_modes_are_safe() {
    let mut app = loaded_app();
    app.toggle_freeze();
    assert!(app.is_frozen());
    assert!(!app.can_act());
    for page in PAGES {
        run_page(&mut app, page);
    }
    app.back_to_live();

    let mut catalog = Catalog::default();
    fill_catalog(&mut catalog);
    app.data.review = Some(Review {
        frames: vec![stressed_frame(5_000), stressed_frame(6_000)],
        catalog,
        start_ms: 5_000,
        note: None,
    });
    app.cursor_ms = Some(6_000);
    app.data.prepare_cursor(app.cursor_ms);
    app.data.prepare_sparks(app.cursor_ms);
    assert!(app.is_reviewing());
    for page in PAGES {
        run_page(&mut app, page);
    }
}

#[test]
fn every_range_renders_with_gaps_in_the_data() {
    let mut app = loaded_app();
    // Simulate a gap from a system freeze or a period when the app was closed.
    let later: Vec<Frame> = (0..5u64)
        .map(|second| stressed_frame(2_000_000 + second))
        .collect();
    app.data.frames.extend(later);
    app.data.generation += 1;
    app.data.prepare_sparks(None);
    for (seconds, _) in crate::app::RANGES {
        app.range_seconds = seconds;
        for page in PAGES {
            run_page(&mut app, page);
        }
    }
}

#[test]
fn end_dialog_lists_targets_and_never_acts_on_its_own() {
    let mut app = loaded_app();
    let node = node_with(&[key(10), key(11)]);
    app.kill_request = Some(crate::app::KillRequest {
        source: mon_model::SourceId::LOCAL,
        label: "firefox".to_string(),
        targets: app.targets_of(&app.data.pick(&node)).0,
        protected: 1,
        ports: vec![3000],
    });
    let context = egui::Context::default();
    crate::theme::install(&context);
    let input = egui::RawInput {
        screen_rect: Some(Rect::from_min_max(pos2(0.0, 0.0), pos2(1400.0, 900.0))),
        ..egui::RawInput::default()
    };
    for _ in 0..2 {
        let mut output = context.run_ui(input.clone(), |_ui| {
            app.kill_dialog(&context);
        });
        output.textures_delta.clear();
    }
    assert!(
        app.kill_request.is_some(),
        "ohne Klick bleibt der Dialog offen"
    );
}

#[test]
fn deep_process_trees_and_filters_render() {
    let mut app = loaded_app();
    app.filter = "node".to_string();
    run_page(&mut app, Page::Processes);
    app.filter = "21".to_string();
    run_page(&mut app, Page::Processes);
    app.filter = "gibt es nicht".to_string();
    run_page(&mut app, Page::Processes);
    app.filter.clear();
    app.expanded.insert("/firefox".to_string());
    run_page(&mut app, Page::Processes);
}

/// Inject mouse and keyboard events into the headless UI.
pub(crate) struct Driver {
    context: egui::Context,
    time: f64,
    /// Include the left navigation rail as in the actual window.
    rail: bool,
    topbar: bool,
}

impl Driver {
    fn new() -> Self {
        let context = egui::Context::default();
        crate::theme::install(&context);
        Self {
            context,
            time: 0.0,
            rail: false,
            topbar: false,
        }
    }

    pub(crate) fn with_rail() -> Self {
        Self {
            rail: true,
            ..Self::new()
        }
    }

    fn frame(&mut self, app: &mut App, page: Page, events: Vec<egui::Event>) -> egui::FullOutput {
        self.time += 0.1;
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_max(pos2(0.0, 0.0), pos2(1400.0, 900.0))),
            time: Some(self.time),
            events,
            ..egui::RawInput::default()
        };
        let context = self.context.clone();
        let mut output = self.context.run_ui(input, |ui| {
            app.page = page;
            app.data.prepare_cursor(app.cursor_ms);
            app.data.prepare_sparks(app.cursor_ms);
            app.keyboard(&context);
            if self.topbar {
                egui::Panel::top("system_summary")
                    .exact_size(crate::topbar::HEIGHT)
                    .show(ui, |ui| crate::topbar::show(app, ui));
            }
            if self.rail {
                egui::Panel::left("rail")
                    .exact_size(186.0)
                    .show(ui, |ui| app.rail(ui));
            }
            let current = app.page;
            match current {
                Page::Computers => crate::computers::show(app, ui),
                Page::Overview => overview::show(app, ui),
                Page::Agents => crate::agents::show(app, ui),
                Page::Processes => processes::show(app, ui),
                Page::Analysis => crate::analysis::show(app, ui),
                Page::Cpu => resources::cpu(app, ui),
                Page::Memory => resources::memory(app, ui),
                Page::Disks => resources::disks(app, ui),
                Page::Gpu => resources::gpu(app, ui),
                Page::Network => resources::network(app, ui),
                Page::Storage => storage::show(app, ui),
                Page::History => history::show(app, ui),
                Page::Autostarts => crate::autostarts::show(app, ui),
                Page::Sensors => crate::devices::sensors(app, ui),
                Page::Settings => crate::settings::show(app, ui),
            }
            crate::details::show(app, ui);
            crate::palette::show(app, &context);
            crate::chart_view::show(&context, app);
        });
        output.textures_delta.clear();
        output
    }

    pub(crate) fn texts(&mut self, app: &mut App, page: Page) -> String {
        let mut text = String::new();
        for shape in self.frame(app, page, vec![]).shapes {
            collect_texts(&shape.shape, &mut text);
        }
        text
    }

    /// Center of the element with this screen reader name.
    pub(crate) fn find(&mut self, app: &mut App, page: Page, label: &str) -> Option<egui::Pos2> {
        self.context.enable_accesskit();
        self.frame(app, page, Vec::new());
        let update = self
            .frame(app, page, Vec::new())
            .platform_output
            .accesskit_update?;
        let bounds = update
            .nodes
            .iter()
            .find(|(_, node)| node.label() == Some(label))?
            .1
            .bounds()?;
        Some(pos2(
            ((bounds.x0 + bounds.x1) / 2.0) as f32,
            ((bounds.y0 + bounds.y1) / 2.0) as f32,
        ))
    }

    pub(crate) fn click(&mut self, app: &mut App, page: Page, x: f32, y: f32) {
        let position = pos2(x, y);
        // Render an idle frame for layout before moving, pressing and releasing.
        self.frame(app, page, Vec::new());
        self.frame(app, page, vec![egui::Event::PointerMoved(position)]);
        let button = |pressed| egui::Event::PointerButton {
            pos: position,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        self.frame(app, page, vec![button(true)]);
        self.frame(app, page, vec![button(false)]);
    }

    fn key(&mut self, app: &mut App, page: Page, key: egui::Key) {
        let event = |pressed| egui::Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        self.frame(app, page, vec![event(true)]);
        self.frame(app, page, vec![event(false)]);
    }
}

#[test]
fn clicking_a_hung_window_card_opens_that_program() {
    let mut app = loaded_app();
    let mut driver = Driver::new();
    assert!(app.selection.is_none());
    // The unresponsive window appears first, just below the header.
    driver.click(&mut app, Page::Overview, 200.0, 90.0);
    let selected = app.selection.as_ref().expect("Auswahl nach dem Klick");
    assert_eq!(selected.label, "firefox");
}

#[test]
fn clicking_a_card_without_a_consumer_opens_its_resource() {
    let mut app = loaded_app();
    app.show_all_findings = true;
    let mut driver = Driver::new();
    // Kernel load has no associated process. Use row two, column three.
    driver.click(&mut app, Page::Overview, 1200.0, 200.0);
    assert!(app.selection.is_none());
    assert_eq!(app.page, Page::Cpu);
}

/// Click upward from the bottom until a table row responds. Starting at the top would hit tile
/// charts and select a time.
fn click_first_row(app: &mut App, driver: &mut Driver) {
    let mut y = 860.0;
    while app.selection.is_none() && y > 400.0 {
        driver.click(app, Page::Overview, 300.0, y);
        y -= 13.0;
    }
    assert!(app.selection.is_some(), "keine Zeile getroffen");
}

#[test]
fn clicking_a_row_selects_it_and_escape_closes_it() {
    let mut app = loaded_app();
    let mut driver = Driver::new();
    click_first_row(&mut app, &mut driver);
    assert!(app.can_act());
    driver.key(&mut app, Page::Overview, egui::Key::Escape);
    assert!(app.selection.is_none());
}

#[test]
fn a_row_can_be_opened_at_a_past_moment_without_offering_actions() {
    let mut app = loaded_app();
    let mut driver = Driver::new();
    driver.click(&mut app, Page::Overview, 800.0, 300.0);
    assert!(app.cursor_ms.is_some());
    click_first_row(&mut app, &mut driver);
    assert!(!app.can_act());
    // The first Escape closes details. The second returns to live data.
    driver.key(&mut app, Page::Overview, egui::Key::Escape);
    assert!(app.selection.is_none());
    assert!(app.cursor_ms.is_some());
    driver.key(&mut app, Page::Overview, egui::Key::Escape);
    assert!(app.cursor_ms.is_none());
}

#[test]
fn nameless_process_gets_a_usable_label() {
    let app = loaded_app();
    assert!(app.data.tree.iter().all(|node| !node.label.is_empty()));
    assert!(app.data.tree.iter().any(|node| node.label == "PID 30"));
}

#[test]
fn clicking_a_chart_picks_a_moment_and_escape_returns_to_now() {
    let mut app = loaded_app();
    let mut driver = Driver::new();
    assert!(app.cursor_ms.is_none());
    // Center of the tracks, between the cards and table.
    driver.click(&mut app, Page::Overview, 800.0, 300.0);
    let cursor = app.cursor_ms.expect("Zeitpunkt nach dem Klick");
    let range = app.range();
    assert!((range.from_ms..=range.to_ms).contains(&cursor));
    assert!(!app.can_act(), "Eingriffe gelten nur für das Jetzt");
    driver.key(&mut app, Page::Overview, egui::Key::Escape);
    assert!(app.cursor_ms.is_none());
    assert!(app.can_act());
}

#[test]
fn keyboard_switches_pages_pauses_and_focuses_the_filter() {
    let mut app = loaded_app();
    let mut driver = Driver::new();
    driver.key(&mut app, Page::Overview, egui::Key::Space);
    assert!(app.is_frozen());
    driver.key(&mut app, Page::Overview, egui::Key::Space);
    assert!(!app.is_frozen());

    for (key, expected) in [
        (egui::Key::Num2, Page::Processes),
        (egui::Key::Num3, Page::Cpu),
        (egui::Key::Num4, Page::Memory),
        (egui::Key::Num5, Page::Disks),
        (egui::Key::Num6, Page::Gpu),
        (egui::Key::Num7, Page::Network),
        (egui::Key::Num8, Page::Storage),
        (egui::Key::Num9, Page::History),
    ] {
        let event = |pressed| egui::Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        driver.frame(&mut app, Page::Overview, vec![event(true)]);
        assert_eq!(app.page, expected);
        driver.frame(&mut app, expected, vec![event(false)]);
    }
}

#[test]
fn sort_header_changes_the_sort_column() {
    use crate::processes::SortKey;
    let mut app = loaded_app();
    let mut driver = Driver::new();
    assert!(app.order.key == SortKey::Cpu);
    // The header sits below the title and filter. Memory is 250 px from the right edge.
    let mut y = 60.0;
    while app.order.key == SortKey::Cpu && y < 160.0 {
        driver.click(&mut app, Page::Processes, 1400.0 - 275.0, y);
        y += 6.0;
    }
    assert!(app.order.key == SortKey::Memory, "Spalte nicht gewechselt");
    assert!(!app.order.ascending);

    // Apply the new order immediately even with the pointer over the table. Break ties by
    // case-insensitive name in both directions.
    let mut by_memory: Vec<(u64, String)> = app
        .data
        .tree
        .iter()
        .map(|node| (node.usage.private_bytes, node.label.clone()))
        .collect();
    let order = |rows: &[(u64, String)]| -> Vec<String> {
        rows.iter().map(|(_, label)| label.clone()).collect()
    };
    by_memory.sort_by(|left, right| {
        right
            .0
            .cmp(&left.0)
            .then_with(|| left.1.to_lowercase().cmp(&right.1.to_lowercase()))
    });
    assert!(by_memory.len() > 2 && by_memory[0].0 > by_memory[1].0);
    assert_eq!(app.order.top_level(), order(&by_memory));

    // Clicking the same column again reverses the order.
    driver.click(&mut app, Page::Processes, 1400.0 - 275.0, y - 6.0);
    assert!(app.order.key == SortKey::Memory);
    assert!(app.order.ascending);
    by_memory.sort_by(|left, right| {
        left.0
            .cmp(&right.0)
            .then_with(|| left.1.to_lowercase().cmp(&right.1.to_lowercase()))
    });
    assert_eq!(app.order.top_level(), order(&by_memory));
}

#[test]
fn live_resort_waits_only_while_the_pointer_moves() {
    use crate::processes::SortKey;
    let mut app = loaded_app();
    let mut driver = Driver::new();
    app.order.click(SortKey::Memory);
    driver.frame(&mut app, Page::Processes, Vec::new());
    assert_eq!(app.order.top_level()[0], "firefox");

    // Another process becomes the largest consumer.
    let codex = app
        .data
        .tree
        .iter_mut()
        .find(|node| node.label == "codex")
        .expect("codex im Baum");
    codex.usage.private_bytes = u64::MAX / 2;

    // Hold the order steady while the pointer moves over the table.
    let over_table = egui::Event::PointerMoved(pos2(700.0, 300.0));
    app.order.expire();
    driver.frame(&mut app, Page::Processes, vec![over_table]);
    assert_eq!(app.order.top_level()[0], "firefox");

    // Resort after the pointer rests there for more than a second.
    for _ in 0..12 {
        driver.frame(&mut app, Page::Processes, Vec::new());
    }
    app.order.expire();
    driver.frame(&mut app, Page::Processes, Vec::new());
    assert_eq!(app.order.top_level()[0], "codex");
}

#[test]
fn name_sort_starts_ascending_and_ignores_case() {
    use crate::processes::SortKey;
    let mut app = loaded_app();
    app.order.click(SortKey::Name);
    assert!(app.order.ascending);
    Driver::new().frame(&mut app, Page::Processes, Vec::new());
    let mut expected: Vec<String> = app
        .data
        .tree
        .iter()
        .map(|node| node.label.clone())
        .collect();
    expected.sort_by_key(|label| label.to_lowercase());
    assert_eq!(app.order.top_level(), expected);
}

#[test]
fn escape_in_the_end_dialog_cancels_and_ends_nothing() {
    let mut app = loaded_app();
    let node = node_with(&[key(10), key(11)]);
    app.kill_request = Some(crate::app::KillRequest {
        source: mon_model::SourceId::LOCAL,
        label: "firefox".to_string(),
        targets: app.targets_of(&app.data.pick(&node)).0,
        protected: 0,
        ports: Vec::new(),
    });
    let context = egui::Context::default();
    crate::theme::install(&context);
    let input = |events| egui::RawInput {
        screen_rect: Some(Rect::from_min_max(pos2(0.0, 0.0), pos2(1400.0, 900.0))),
        events,
        ..egui::RawInput::default()
    };
    let mut output = context.run_ui(input(Vec::new()), |_ui| app.kill_dialog(&context));
    output.textures_delta.clear();
    let escape = egui::Event::Key {
        key: egui::Key::Escape,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    let mut output = context.run_ui(input(vec![escape]), |_ui| app.kill_dialog(&context));
    output.textures_delta.clear();
    assert!(app.kill_request.is_none(), "Esc schließt den Dialog");
    assert!(app.status.is_none(), "es wurde nichts ausgeführt");
}

#[test]
fn slash_focuses_the_filter_and_typing_does_not_trigger_shortcuts() {
    let mut app = loaded_app();
    let mut driver = Driver::new();
    let slash = egui::Event::Key {
        key: egui::Key::Slash,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    driver.frame(&mut app, Page::Overview, vec![slash]);
    assert_eq!(app.page, Page::Processes);
    driver.frame(&mut app, Page::Processes, Vec::new());
    assert!(!app.focus_filter, "Fokus wurde übernommen");

    driver.frame(
        &mut app,
        Page::Processes,
        vec![egui::Event::Text("fire 3".to_string())],
    );
    assert_eq!(app.filter, "fire 3");
    driver.key(&mut app, Page::Processes, egui::Key::Space);
    assert!(!app.is_frozen(), "Leertaste gehört dem Textfeld");
    driver.frame(&mut app, Page::Processes, Vec::new());
    assert_eq!(app.page, Page::Processes);

    // Escape leaves only the field, preserving the page and restoring shortcuts.
    driver.key(&mut app, Page::Processes, egui::Key::Escape);
    driver.key(&mut app, Page::Processes, egui::Key::Space);
    assert!(app.is_frozen());
}

fn collect_texts(shape: &egui::Shape, texts: &mut String) {
    match shape {
        egui::Shape::Text(text) => {
            texts.push_str(text.galley.text());
            texts.push('\n');
        }
        egui::Shape::Vec(shapes) => {
            for inner in shapes {
                collect_texts(inner, texts);
            }
        }
        _ => {}
    }
}

/// All rendered page text after the second pass. Use a tall window because egui skips labels
/// outside the viewport.
fn page_texts(app: &mut App, show: fn(&mut App, &mut egui::Ui)) -> String {
    page_texts_at(app, show, 3000.0)
}

/// Like `page_texts` with a specified window height.
fn page_texts_at(app: &mut App, show: fn(&mut App, &mut egui::Ui), height: f32) -> String {
    page_texts_sized(app, show, 1400.0, height)
}

/// Like `page_texts` with a specified window size.
pub(crate) fn page_texts_sized(
    app: &mut App,
    show: fn(&mut App, &mut egui::Ui),
    width: f32,
    height: f32,
) -> String {
    let context = egui::Context::default();
    crate::theme::install(&context);
    let input = || egui::RawInput {
        screen_rect: Some(Rect::from_min_max(pos2(0.0, 0.0), pos2(width, height))),
        ..egui::RawInput::default()
    };
    let mut texts = String::new();
    for _ in 0..2 {
        let mut output = context.run_ui(input(), |ui| show(app, ui));
        output.textures_delta.clear();
        texts.clear();
        for clipped in &output.shapes {
            collect_texts(&clipped.shape, &mut texts);
        }
    }
    texts
}

#[cfg(windows)]
#[test]
fn settings_show_capture_failures_and_explicit_sensor_controls() {
    use mon_collect::Mode;
    let mut app = loaded_app();
    app.data.mode = Some(Mode::Basic);
    let basic = page_texts(&mut app, crate::settings::show);
    for expected in [
        "Basic capture",
        "Restart as administrator",
        "Set up sensor access",
        "Background recording",
        "Language",
        concat!("Version ", env!("CARGO_PKG_VERSION")),
    ] {
        assert!(basic.contains(expected), "{expected} fehlt in {basic}");
    }
    app.data.mode = Some(Mode::FullFailed("test capture failure".into()));
    app.sensors.installed = true;
    let failed = page_texts(&mut app, crate::settings::show);
    for expected in [
        "test capture failure",
        "Set up again",
        "Remove sensor access",
        "Installed, no current readings",
    ] {
        assert!(failed.contains(expected), "{expected} fehlt in {failed}");
    }
    app.data.mode = Some(Mode::Full);
    let full = page_texts(&mut app, crate::settings::show);
    assert!(full.contains("Full capture active"));
    assert!(!full.contains("Restart as administrator"));
    assert!(
        !app.autostart,
        "Öffnen der Einstellungen ändert keinen Autostart"
    );
    assert!(app.status.is_none(), "Rendern führt keine Systemaktion aus");
}

#[test]
fn cpu_and_sensor_pages_show_board_sensors_and_hint_at_setup_without_them() {
    let mut app = loaded_app();
    let without = page_texts(&mut app, resources::cpu);
    let hint = if cfg!(windows) {
        "need sensor access"
    } else {
        "reports no CPU temperature"
    };
    assert!(without.contains(hint), "{without}");
    assert!(!without.contains("CCDs"));

    for frame in &mut app.data.frames {
        frame.system.sensors = Some(SensorMetric {
            cpu_c: Some(91.0),
            ccd_c: vec![41.9, 57.1],
            cpu_power_w: Some(87.0),
            board_c: Some(28.0),
            fans: vec![FanMetric {
                name: "AIO Pump".to_string(),
                rpm: 2789.0,
                percent: Some(100.0),
            }],
        });
    }
    let cpu = page_texts(&mut app, resources::cpu);
    for expected in ["91 °C", "42 / 57 °C", "87 W", "CPU temperature"] {
        assert!(cpu.contains(expected), "{expected} fehlt in {cpu}");
    }
    assert!(!cpu.contains(hint));
    let sensors = page_texts(&mut app, crate::devices::sensors);
    for expected in [
        "CPU temperature",
        "Mainboard temperature",
        "28 °C",
        "AIO Pump",
        "2789 rpm",
    ] {
        assert!(sensors.contains(expected), "{expected} fehlt in {sensors}");
    }
}

#[test]
fn screen_readers_get_names_for_painted_rows_and_cards() {
    let mut app = loaded_app();
    let context = egui::Context::default();
    crate::theme::install(&context);
    context.enable_accesskit();
    let input = || egui::RawInput {
        screen_rect: Some(Rect::from_min_max(pos2(0.0, 0.0), pos2(1400.0, 900.0))),
        ..egui::RawInput::default()
    };
    let mut labels = Vec::new();
    for _ in 0..2 {
        let mut output = context.run_ui(input(), |ui| overview::show(&mut app, ui));
        output.textures_delta.clear();
        let update = output
            .platform_output
            .accesskit_update
            .expect("Baum für Screenreader");
        labels = update
            .nodes
            .iter()
            .filter_map(|(_, node)| node.label().map(str::to_string))
            .collect();
    }
    assert!(labels.iter().any(|label| label == "firefox"), "{labels:?}");
    assert!(
        labels
            .iter()
            .any(|label| label == "Not responding: firefox"),
        "{labels:?}"
    );
}

#[test]
fn space_activates_the_focused_element_instead_of_pausing() {
    let mut app = loaded_app();
    let mut driver = Driver::new();
    driver.frame(&mut app, Page::Overview, Vec::new());
    // Lay out the header from right to left, starting with Pause and then the time ranges.
    driver.key(&mut app, Page::Overview, egui::Key::Tab);
    driver.key(&mut app, Page::Overview, egui::Key::Tab);
    driver.frame(&mut app, Page::Overview, Vec::new());
    driver.key(&mut app, Page::Overview, egui::Key::Space);
    driver.frame(&mut app, Page::Overview, Vec::new());
    assert!(!app.is_frozen(), "Fokus liegt auf einem Zeitraum");
    assert_eq!(app.range_seconds, 3600, "der Zeitraum wurde ausgelöst");
    driver.key(&mut app, Page::Overview, egui::Key::Escape);
    driver.key(&mut app, Page::Overview, egui::Key::Space);
    assert!(app.is_frozen(), "ohne Fokus hält die Leertaste an");
}

#[test]
fn clicking_a_drive_limits_the_charts_and_clicking_again_clears_it() {
    let mut app = loaded_app();
    let mut driver = Driver::new();
    assert!(app.drive.is_none());
    let mut y = 40.0;
    // Drive rows appear below the shared device card.
    while app.drive.is_none() && y < 300.0 {
        driver.click(&mut app, Page::Disks, 20.0, y);
        y += 8.0;
    }
    let chosen = app.drive.clone().expect("Laufwerk gewählt");
    assert_eq!(chosen, "C");
    driver.click(&mut app, Page::Disks, 20.0, y - 8.0);
    assert!(app.drive.is_none());
}

#[test]
fn clicking_a_listening_port_opens_its_program() {
    let mut app = loaded_app();
    app.data.tcp.insert(
        21,
        mon_model::TcpUse {
            listening: vec![3000],
            established: 0,
        },
    );
    let mut driver = Driver::new();
    let mut y = 150.0;
    while app.selection.is_none() && y < 600.0 {
        driver.click(&mut app, Page::Network, 40.0, y);
        y += 8.0;
    }
    assert_eq!(app.selection.expect("Auswahl").label, "codex");
}

#[test]
fn demo_storage_does_not_show_the_real_disk() {
    let scan = crate::demo::scan("C:");
    assert!(scan.done);
    let names: Vec<&str> = scan.nodes.iter().map(|node| node.name.as_str()).collect();
    assert!(names.contains(&"Projects"), "{names:?}");
    let (total, free) = crate::demo::drive_space("C:");
    assert!(scan.nodes[0].size <= total - free, "passt auf das Laufwerk");
}

#[test]
fn delete_asks_before_ending_and_never_ends_directly() {
    let mut app = loaded_app();
    let mut driver = Driver::new();
    driver.key(&mut app, Page::Overview, egui::Key::Delete);
    assert!(app.kill_request.is_none(), "ohne Auswahl passiert nichts");

    app.selection = app
        .data
        .tree
        .iter()
        .find(|node| node.label == "codex")
        .map(|node| app.data.pick(node));
    driver.key(&mut app, Page::Overview, egui::Key::Delete);
    let request = app.kill_request.as_ref().expect("Rückfrage");
    assert_eq!(request.label, "codex");
    assert_eq!(request.targets.len(), 2);
    assert!(app.status.is_none(), "es wurde nichts ausgeführt");
}

#[test]
fn delete_does_nothing_at_a_past_moment() {
    let mut app = loaded_app();
    app.selection = app.data.tree.first().map(|node| app.data.pick(node));
    app.cursor_ms = Some(1_100_000);
    let mut driver = Driver::new();
    driver.key(&mut app, Page::Overview, egui::Key::Delete);
    assert!(app.kill_request.is_none());
}

#[test]
fn right_click_on_a_consumer_offers_its_details() {
    // Overview uses the same rows as the process list. Right-click opens the menu.
    let mut app = loaded_app();
    let mut driver = Driver::new();
    click_first_row(&mut app, &mut driver);
    let row = app.selection.take().map(|node| node.key);
    assert!(row.is_some());
    let mut y = 860.0;
    let mut found = None;
    while found.is_none() && y > 400.0 {
        driver.click(&mut app, Page::Overview, 300.0, y);
        if app.selection.as_ref().map(|node| node.key) == row {
            found = Some(y);
        }
        app.selection = None;
        y -= 13.0;
    }
    let position = pos2(300.0, found.expect("Zeile wiedergefunden"));
    let press = |button, pressed, at| egui::Event::PointerButton {
        pos: at,
        button,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    driver.frame(
        &mut app,
        Page::Overview,
        vec![egui::Event::PointerMoved(position)],
    );
    driver.frame(
        &mut app,
        Page::Overview,
        vec![press(egui::PointerButton::Secondary, true, position)],
    );
    driver.frame(
        &mut app,
        Page::Overview,
        vec![press(egui::PointerButton::Secondary, false, position)],
    );
    driver.frame(&mut app, Page::Overview, Vec::new());
    assert!(app.selection.is_none(), "Rechtsklick wählt noch nichts");
    let item = pos2(position.x + 20.0, position.y + 16.0);
    driver.frame(
        &mut app,
        Page::Overview,
        vec![egui::Event::PointerMoved(item)],
    );
    driver.frame(&mut app, Page::Overview, Vec::new());
    driver.frame(
        &mut app,
        Page::Overview,
        vec![press(egui::PointerButton::Primary, true, item)],
    );
    driver.frame(
        &mut app,
        Page::Overview,
        vec![press(egui::PointerButton::Primary, false, item)],
    );
    driver.frame(&mut app, Page::Overview, Vec::new());
    assert!(app.selection.is_some(), "Details aus dem Menü");
}

#[test]
fn history_lanes_average_long_periods_and_follow_the_chosen_resource() {
    use crate::charts::TimeRange;
    use crate::history::{LaneMetric, build_lanes};
    let app = loaded_app();
    let frames = &app.data.frames;
    let range = TimeRange {
        from_ms: frames[0].time_ms,
        to_ms: frames[299].time_ms,
    };
    let catalog = &app.data.catalog;
    // With 300 seconds across 30 columns, color each cell by its ten-second average.
    let few = build_lanes(frames, catalog, range, 30, LaneMetric::Cpu).lanes;
    let many = build_lanes(frames, catalog, range, 300, LaneMetric::Cpu).lanes;
    let peak = |lanes: &[crate::history::Lane]| {
        lanes
            .iter()
            .flat_map(|lane| lane.cells.iter().copied())
            .fold(0.0, f32::max)
    };
    assert!((peak(&few) - peak(&many)).abs() < peak(&many) * 0.2);

    let memory = build_lanes(frames, catalog, range, 30, LaneMetric::Memory).lanes;
    assert!(peak(&memory) > 1024.0 * 1024.0, "Speicher in Bytes");
    assert_eq!(memory[0].owner.label, "firefox");
}

/// Type in the open palette and press Enter.
fn palette_run(driver: &mut Driver, app: &mut App, text: &str) {
    let open = egui::Event::Key {
        key: egui::Key::K,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::COMMAND,
    };
    driver.frame(app, Page::Overview, vec![open]);
    assert!(app.palette.is_some(), "Ctrl+K öffnet die Palette");
    driver.frame(app, Page::Overview, Vec::new());
    driver.frame(
        app,
        Page::Overview,
        vec![egui::Event::Text(text.to_string())],
    );
    driver.frame(app, Page::Overview, Vec::new());
    let enter = egui::Event::Key {
        key: egui::Key::Enter,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    driver.frame(app, Page::Overview, vec![enter]);
}

#[test]
fn palette_opens_pages_and_programs() {
    let mut app = loaded_app();
    let mut driver = Driver::new();
    palette_run(&mut driver, &mut app, "mem");
    assert_eq!(app.page, Page::Memory);
    assert!(app.palette.is_none(), "schließt nach der Wahl");

    palette_run(&mut driver, &mut app, "settings");
    assert_eq!(app.page, Page::Settings);

    palette_run(&mut driver, &mut app, "fire");
    assert_eq!(app.selection.as_ref().expect("Auswahl").label, "firefox");
}

#[test]
fn palette_keeps_shortcuts_out_of_the_text_and_closes_with_escape() {
    let mut app = loaded_app();
    let mut driver = Driver::new();
    let open = egui::Event::Key {
        key: egui::Key::K,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::COMMAND,
    };
    driver.frame(&mut app, Page::Overview, vec![open]);
    driver.frame(&mut app, Page::Overview, Vec::new());
    driver.key(&mut app, Page::Overview, egui::Key::Space);
    assert!(!app.is_frozen(), "Leertaste gehört der Palette");
    driver.key(&mut app, Page::Overview, egui::Key::Escape);
    assert!(app.palette.is_none());
    assert_eq!(app.page, Page::Overview);
}

#[test]
fn context_menu_on_a_process_row_offers_details() {
    let mut app = loaded_app();
    let mut driver = Driver::new();
    driver.frame(&mut app, Page::Processes, Vec::new());
    // The first process row follows the first section heading.
    let position = pos2(100.0, 140.0);
    driver.frame(
        &mut app,
        Page::Processes,
        vec![egui::Event::PointerMoved(position)],
    );
    let press = |button, pressed, at| egui::Event::PointerButton {
        pos: at,
        button,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    driver.frame(
        &mut app,
        Page::Processes,
        vec![press(egui::PointerButton::Secondary, true, position)],
    );
    driver.frame(
        &mut app,
        Page::Processes,
        vec![press(egui::PointerButton::Secondary, false, position)],
    );
    driver.frame(&mut app, Page::Processes, Vec::new());
    assert!(app.selection.is_none(), "Rechtsklick wählt noch nichts");
    // The first menu item appears directly below the pointer.
    let item = pos2(position.x + 20.0, position.y + 16.0);
    driver.frame(
        &mut app,
        Page::Processes,
        vec![egui::Event::PointerMoved(item)],
    );
    driver.frame(&mut app, Page::Processes, Vec::new());
    driver.frame(
        &mut app,
        Page::Processes,
        vec![press(egui::PointerButton::Primary, true, item)],
    );
    driver.frame(
        &mut app,
        Page::Processes,
        vec![press(egui::PointerButton::Primary, false, item)],
    );
    driver.frame(&mut app, Page::Processes, Vec::new());
    assert!(app.selection.is_some(), "Details aus dem Menü");
}

#[test]
fn loaded_recording_arrives_once_and_merges_without_duplicates() {
    use crate::data::Data;
    use mon_runtime::Shared;
    use std::sync::{Arc, RwLock};

    let frame = |second: u64| stressed_frame(1_000_000 + second * 1000);
    let shared = Arc::new(RwLock::new(Shared::default()));
    let mut data = Data::default();
    assert!(!data.sync(&shared), "noch nichts geladen");
    {
        let mut state = shared.write().expect("Sperre");
        state.backlog = (0..100).map(frame).collect();
        state.backlog_metas = vec![ProcMeta {
            key: key(77),
            parent: None,
            parent_pid: 0,
            name: "beendet.exe".to_string(),
            session: 1,
            command: None,
            directory: None,
            inherited: Default::default(),
        }];
        // The short diagnostic history includes the end of the recording.
        state.history = (90..100).map(frame).collect();
        state.backlog_ready = true;
    }
    assert!(data.sync(&shared));
    assert_eq!(data.frames.len(), 100);
    assert!(data.catalog.contains(&key(77)), "Stammdaten kamen mit");
    assert!(
        shared.read().expect("Sperre").backlog.is_empty(),
        "liegt nicht doppelt im Speicher"
    );

    shared.write().expect("Sperre").history.push(frame(100));
    assert!(data.sync(&shared));
    assert_eq!(data.frames.len(), 101, "nur der neue Frame kam dazu");
    let times: Vec<u64> = data.frames.iter().map(|item| item.time_ms).collect();
    assert!(times.windows(2).all(|pair| pair[0] < pair[1]));
}

#[test]
fn catalog_forgets_processes_that_left_the_history() {
    use crate::data::Data;
    use mon_runtime::Shared;
    use std::sync::{Arc, RwLock};

    let shared = Arc::new(RwLock::new(Shared::default()));
    let mut data = Data::default();
    fill_catalog(&mut data.catalog);
    data.catalog.insert(ProcMeta {
        key: key(500),
        parent: None,
        parent_pid: 0,
        name: "lange-beendet.exe".to_string(),
        session: 1,
        command: None,
        directory: None,
        inherited: Default::default(),
    });
    shared.write().expect("Sperre").backlog_ready = true;
    assert!(data.sync(&shared));
    assert!(data.catalog.contains(&key(500)), "noch nicht aufgeräumt");
    {
        let mut state = shared.write().expect("Sperre");
        state.history = vec![stressed_frame(1_000_000)];
        state.live = vec![key(21)];
    }
    // Cleanup runs only every few minutes.
    data.generation = 300;
    assert!(data.sync(&shared));
    assert!(!data.catalog.contains(&key(500)), "nicht mehr gebraucht");
    assert!(data.catalog.contains(&key(21)), "läuft noch");
    assert!(data.catalog.contains(&key(20)), "Elternkette bleibt");
}

#[test]
fn top_bar_shows_live_state_and_values_and_survives_empty_data() {
    let mut empty = App::for_test();
    let texts = page_texts(&mut empty, crate::topbar::show);
    assert!(texts.contains("Lumon"), "{texts}");

    let mut app = loaded_app();
    let texts = page_texts(&mut app, crate::topbar::show);
    for expected in ["Live", "CPU", "98 %", "RAM", "Disk", "Net"] {
        assert!(texts.contains(expected), "{expected} fehlt in {texts}");
    }
    app.toggle_freeze();
    let texts = page_texts(&mut app, crate::topbar::show);
    assert!(texts.contains("Paused"), "{texts}");
}

#[test]
fn memory_map_shows_process_groups_and_selects_on_click() {
    let mut app = loaded_app();
    app.memory_map = true;
    let texts = page_texts(&mut app, resources::memory);
    for expected in ["Memory by process group", "firefox"] {
        assert!(texts.contains(expected), "{expected} fehlt in {texts}");
    }
    assert!(!texts.contains("Hard faults"), "{texts}");
    assert!(!texts.contains("Free"), "{texts}");
    // When including free RAM, count working sets. Firefox uses 20 GB of the 63 GB in use.
    app.memory_map_free = true;
    let texts = page_texts(&mut app, resources::memory);
    for expected in [
        "RAM by process group",
        "Not attributed (system, cache)",
        "43.0 GB",
        "20.0 GB",
    ] {
        assert!(texts.contains(expected), "{expected} fehlt in {texts}");
    }
    app.memory_map_free = false;

    let mut driver = Driver::new();
    let mut y = 860.0;
    while app.selection.is_none() && y > 300.0 {
        driver.click(&mut app, Page::Memory, 300.0, y);
        y -= 20.0;
    }
    assert!(app.selection.is_some(), "keine Fläche getroffen");
}

#[test]
fn process_list_groups_into_sections_that_collapse() {
    let mut app = loaded_app();
    let texts = page_texts(&mut app, processes::show);
    for expected in [
        "Apps",
        "System & services",
        "groups · ",
        "firefox",
        "I/O bars 0–",
    ] {
        assert!(texts.contains(expected), "{expected} fehlt in {texts}");
    }
    // Match Task Manager's private working set, excluding the full 50 GB private commitment.
    assert!(texts.contains("20.0 GB"), "{texts}");

    app.expanded.insert("#collapsed:apps".to_string());
    let texts = page_texts(&mut app, processes::show);
    assert!(texts.contains("Apps"), "{texts}");
    assert!(!texts.contains("firefox"), "{texts}");

    // Keep the section open while searching to show matches.
    app.filter = "fire".to_string();
    let texts = page_texts(&mut app, processes::show);
    assert!(texts.contains("firefox"), "{texts}");
}

#[test]
fn details_of_an_agent_show_its_working_directory() {
    let mut app = loaded_app();
    app.data
        .catalog
        .set_directory(&key(20), r"C:\dev\api-service".to_string());
    app.selection = app
        .data
        .tree
        .iter()
        .find(|node| node.key == key(20))
        .map(|node| app.data.pick(node));
    assert!(app.selection.is_some(), "codex im Baum");
    let texts = page_texts(&mut app, crate::details::show);
    for expected in ["Working directory", r"C:\dev\api-service", "Started by"] {
        assert!(texts.contains(expected), "{expected} fehlt in {texts}");
    }
}

/// What an agent left running stands among the agents and names its session.
#[test]
fn programs_without_their_agent_show_the_session_that_started_them() {
    let id = "11111111-2222-4333-8444-555555555555";
    let mut app = loaded_app();
    app.data.catalog.insert(ProcMeta {
        key: key(70),
        parent: None,
        parent_pid: 9_999,
        name: "node.exe".to_string(),
        session: 1,
        command: None,
        directory: None,
        inherited: mon_model::Inherited {
            sessions: vec![mon_model::AgentSession {
                agent: "claude".to_string(),
                id: id.to_string(),
            }],
            partial: false,
        },
    });
    app.data.tree = build_tree(&[key(70)], &app.data.catalog, &HashMap::new());
    let texts = page_texts(&mut app, processes::show);
    for expected in ["Agents", "claude · 11111111"] {
        assert!(texts.contains(expected), "{expected} fehlt in {texts}");
    }
    assert!(!texts.lines().any(|line| line == "Apps"), "{texts}");
    app.selection = Some(app.data.pick(&app.data.tree[0]));
    let texts = page_texts(&mut app, crate::details::show);
    for expected in ["The agent that started this has ended", "Agent session", id] {
        assert!(texts.contains(expected), "{expected} fehlt in {texts}");
    }
}

#[test]
fn process_views_show_the_tree_and_single_processes() {
    use crate::data::ProcessView;
    let mut app = loaded_app();
    app.data.live = [1, 5, 10, 11, 20, 21, 30].map(key).to_vec();
    app.data.live_usage = app.data.frames[299].usage.iter().copied().collect();

    app.process_view = ProcessView::Single;
    let texts = page_texts(&mut app, processes::show);
    assert!(texts.contains("firefox · 11"), "{texts}");
    assert!(!texts.contains("groups · "), "{texts}");

    app.process_view = ProcessView::Tree;
    app.expanded.insert("/explorer · 1".to_string());
    let texts = page_texts(&mut app, processes::show);
    for expected in ["explorer · 1", "firefox · 10", "codex · 20"] {
        assert!(texts.contains(expected), "{expected} fehlt in {texts}");
    }

    app.process_view = ProcessView::Grouped;
    let texts = page_texts(&mut app, processes::show);
    assert!(texts.contains("groups · "), "{texts}");
}

#[test]
fn performance_pages_list_consumers_in_the_process_table() {
    let mut app = loaded_app();
    let memory = page_texts(&mut app, resources::memory);
    // Shared process columns plus page-specific columns.
    for expected in [
        "Top by memory",
        "firefox",
        "Memory",
        "Write",
        "Committed",
        "Hard faults",
        "20.0 GB",
    ] {
        assert!(memory.contains(expected), "{expected} fehlt in {memory}");
    }
    let cpu = page_texts(&mut app, resources::cpu);
    for expected in ["Top by CPU", "Threads", "Waiting", "GPU"] {
        assert!(cpu.contains(expected), "{expected} fehlt in {cpu}");
    }
    let network = page_texts(&mut app, resources::network);
    assert!(network.contains("Connections"), "{network}");
}

#[test]
fn all_clear_stays_hidden_until_turned_on_again_in_settings() {
    let mut app = loaded_app();
    let findings = std::mem::take(&mut app.data.report.findings);
    assert!(page_texts(&mut app, overview::show).contains("All clear"));
    // The dismiss button sits on the right of the notice just below the header.
    let mut driver = Driver::new();
    let mut y = 40.0;
    while !app.all_clear_dismissed && y < 140.0 {
        driver.click(&mut app, Page::Overview, 1374.0, y);
        y += 4.0;
    }
    assert!(app.all_clear_dismissed, "X nicht getroffen");
    assert_eq!(app.page, Page::Overview);
    assert!(!page_texts(&mut app, overview::show).contains("All clear"));
    // Keep it hidden even after an intervening finding.
    app.data.report.findings = findings;
    page_texts(&mut app, overview::show);
    app.data.report.findings.clear();
    assert!(!page_texts(&mut app, overview::show).contains("All clear"));
    // Only the setting brings it back.
    overview::set_all_clear_hidden(&mut app, false);
    assert!(page_texts(&mut app, overview::show).contains("All clear"));
}

/// Like `loaded_app` with twelve extra programs so rankings overflow.
fn app_with_many_programs() -> App {
    let mut app = loaded_app();
    let mut usage: HashMap<ProcKey, ProcUsage> =
        app.data.frames[299].usage.iter().copied().collect();
    let mut live: Vec<ProcKey> = [1, 5, 10, 11, 20, 21, 30].map(key).to_vec();
    for pid in 100..112u32 {
        app.data.catalog.insert(ProcMeta {
            key: key(pid),
            parent: None,
            parent_pid: 0,
            name: format!("tool{pid}.exe"),
            session: 1,
            command: None,
            directory: None,
            inherited: Default::default(),
        });
        usage.insert(
            key(pid),
            ProcUsage {
                cpu_percent: pid as f32 / 100.0,
                ..ProcUsage::default()
            },
        );
        live.push(key(pid));
    }
    app.data.tree = build_tree(&live, &app.data.catalog, &usage);
    app
}

#[test]
fn top_consumers_scroll_when_they_do_not_fit() {
    let mut app = app_with_many_programs();
    let mut driver = Driver::new();
    // Find the lowest visible row and scroll down over the list.
    let mut y = 895.0;
    while app.selection.is_none() && y > 400.0 {
        driver.click(&mut app, Page::Overview, 300.0, y);
        y -= 6.0;
    }
    assert!(app.selection.take().is_some(), "keine Zeile getroffen");
    // One row up is safely inside the list.
    let position = pos2(300.0, y + 6.0 - 30.0);
    driver.click(&mut app, Page::Overview, position.x, position.y);
    let before = app
        .selection
        .take()
        .expect("Zeile über der untersten")
        .label
        .clone();
    driver.frame(
        &mut app,
        Page::Overview,
        vec![egui::Event::PointerMoved(position)],
    );
    for _ in 0..10 {
        driver.frame(
            &mut app,
            Page::Overview,
            vec![egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, -60.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: egui::Modifiers::NONE,
            }],
        );
    }
    driver.click(&mut app, Page::Overview, position.x, position.y);
    let after = app
        .selection
        .as_ref()
        .expect("Zeile nach dem Scrollen")
        .label
        .clone();
    assert_ne!(before, after, "Liste hat nicht gescrollt");
}

#[test]
fn overview_scrolls_to_the_list_in_a_small_window() {
    let mut app = app_with_many_programs();
    let context = egui::Context::default();
    crate::theme::install(&context);
    let mut time = 0.0;
    let mut frame = |app: &mut App, events: Vec<egui::Event>| {
        time += 0.1;
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_max(pos2(0.0, 0.0), pos2(1000.0, 400.0))),
            time: Some(time),
            events,
            ..egui::RawInput::default()
        };
        let mut output = context.run_ui(input, |ui| overview::show(app, ui));
        output.textures_delta.clear();
        let mut texts = String::new();
        for clipped in &output.shapes {
            collect_texts(&clipped.shape, &mut texts);
        }
        texts
    };
    frame(&mut app, Vec::new());
    let before = frame(&mut app, Vec::new());
    assert!(
        !before.contains("Top consumers"),
        "die Liste passt nicht ins Fenster"
    );
    let wheel = || egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(0.0, -20.0),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Wheel,
        modifiers: egui::Modifiers::NONE,
    };
    frame(
        &mut app,
        vec![egui::Event::PointerMoved(pos2(500.0, 120.0))],
    );
    // Scroll gradually until the list appears. Scrolling to the bottom would overshoot it.
    let reached = (0..400).any(|_| frame(&mut app, vec![wheel()]).contains("Top consumers"));
    assert!(reached, "die Seite scrollt nicht bis zur Liste");
}

#[test]
fn top_by_cpu_keeps_a_usable_height_on_the_scrolling_cpu_page() {
    let mut app = app_with_many_programs();
    // As on the CPU page, the list sits near the bottom of a scrolling page with little space left
    // in the window. Still give it at least a dozen rows.
    thread_local! {
        static HEIGHT: std::cell::Cell<f32> = const { std::cell::Cell::new(0.0) };
    }
    fn page(app: &mut App, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.add_space(700.0);
            let top = ui.cursor().top();
            resources::cpu_consumers(app, ui);
            HEIGHT.set(ui.cursor().top() - top);
        });
    }
    let texts = page_texts_at(&mut app, page, 900.0);
    assert!(texts.contains("Top by CPU"), "{texts}");
    let height = HEIGHT.get();
    assert!(height > 12.0 * 30.0, "nur {height} px hoch");
}

#[test]
fn top_table_keeps_its_viewport_when_live_rows_disappear() {
    let mut app = app_with_many_programs();
    let original = app.data.tree.clone();
    let context = egui::Context::default();
    let render = |app: &mut App, offset: Option<f32>| {
        let mut result = (0.0, 0.0);
        let mut output = context.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000.0, 600.0),
                )),
                ..Default::default()
            },
            |ui| {
                let mut scroll = egui::ScrollArea::vertical().id_salt("stable_outer");
                if let Some(offset) = offset {
                    scroll = scroll.vertical_scroll_offset(offset);
                }
                let response = scroll.show(ui, |ui| {
                    ui.add_space(700.0);
                    let start = ui.cursor().top();
                    resources::cpu_consumers(app, ui);
                    result.0 = ui.cursor().top() - start;
                });
                result.1 = response.state.clamped_offset().y;
            },
        );
        output.textures_delta.clear();
        result
    };
    for _ in 0..3 {
        render(&mut app, Some(10000.0));
    }
    let before = render(&mut app, None);
    for count in [1, 0, original.len()] {
        app.data.tree = original.iter().take(count).cloned().collect();
        for _ in 0..3 {
            render(&mut app, None);
        }
        let after = render(&mut app, None);
        assert!(
            (after.0 - before.0).abs() < 1.0,
            "{count} rows: height {} -> {}",
            before.0,
            after.0
        );
        assert!(
            (after.1 - before.1).abs() < 1.0,
            "{count} rows: outer scroll {} -> {}",
            before.1,
            after.1
        );
    }
}

#[test]
fn opening_an_incident_stays_in_history_and_shows_the_investigation() {
    let mut app = loaded_app();
    app.demo = true;
    app.incidents.list = mon_diagnose::find_incidents(&app.data.frames, &app.data.catalog);
    let incident = app
        .incidents
        .list
        .last()
        .cloned()
        .expect("Vorfall in den Daten");
    app.page = Page::Overview;
    history::open_incident(&mut app, &incident);
    assert_eq!(app.page, Page::History);
    assert_eq!(app.cursor_ms, Some(incident.end_ms));
    app.data.prepare_cursor(app.cursor_ms);
    let texts = page_texts(&mut app, history::show);
    for expected in [
        "All incidents",
        "Course",
        "At the chosen moment",
        "Incident",
    ] {
        assert!(texts.contains(expected), "{expected} fehlt in {texts}");
    }
    // Returning to the list ends the investigation and restores live data.
    app.back_to_live();
    assert!(app.incidents.open.is_none());
    assert!(app.cursor_ms.is_none());
    let texts = page_texts(&mut app, history::show);
    assert!(texts.contains("Events, last 24 h"), "{texts}");
}

#[test]
fn selected_columns_apply_to_processes_overview_and_performance() {
    fn configure(ui: &egui::Ui) {
        let mut selected = crate::process_columns::Selection::default();
        for title in [
            "PID",
            "Process name",
            "Type",
            "Description",
            "Publisher (file)",
        ] {
            selected.set(title, true);
        }
        for title in ["Read", "Write", "CPU history", "Hard faults"] {
            selected.set(title, false);
        }
        crate::process_columns::store(ui.ctx(), selected);
    }
    let mut app = loaded_app();
    let process = page_texts(&mut app, |app, ui| {
        configure(ui);
        processes::show(app, ui);
    });
    let overview = page_texts(&mut app, |app, ui| {
        configure(ui);
        overview::show(app, ui);
    });
    let memory = page_texts(&mut app, |app, ui| {
        configure(ui);
        resources::memory(app, ui);
    });
    for text in [&process, &overview, &memory] {
        for title in [
            "PID",
            "Process name",
            "Type",
            "Description",
            "Publisher (file)",
            "firefox.exe",
        ] {
            assert!(
                text.lines().any(|line| line == title),
                "{title} missing: {text}"
            );
        }
        for hidden in ["Read", "Write", "CPU history", "Hard faults"] {
            assert!(
                !text.lines().any(|line| line == hidden),
                "{hidden} still visible: {text}"
            );
        }
    }
    app.order.click(processes::SortKey::Pid);
    Driver::new().frame(&mut app, Page::Processes, vec![]);
    assert!(app.order.ascending);
}

#[test]
fn network_page_ranks_by_traffic_with_full_capture_and_by_connections_without() {
    let mut app = loaded_app();
    let texts = page_texts(&mut app, resources::network);
    for expected in [
        "Top by traffic",
        "Download",
        "Upload",
        "firefox",
        "2.4 MB/s",
    ] {
        assert!(texts.contains(expected), "{expected} fehlt in {texts}");
    }
    for frame in &mut app.data.frames {
        frame.system.net_per_process = false;
    }
    let texts = page_texts(&mut app, resources::network);
    assert!(texts.contains("Top by connections"), "{texts}");
    assert!(texts.contains("needs full capture"), "{texts}");
    assert!(!texts.contains("Top by traffic"), "{texts}");
}

#[test]
fn history_shows_overview_period_and_filtered_bundled_events() {
    let mut app = loaded_app();
    app.demo = true;
    app.incidents.use_demo(&app.data);
    assert!(
        !app.incidents.overview.is_empty(),
        "Minutenwerte aus den Frames"
    );
    let texts = page_texts(&mut app, history::show);
    for expected in [
        "Since",
        "Activity",
        "Events, last 24 h",
        "Bundle repeats",
        "Response time",
    ] {
        assert!(texts.contains(expected), "{expected} fehlt in {texts}");
    }
    // An interval selected in the overview keeps History open and filters the list.
    let last = app.data.frames.last().expect("Frames").time_ms;
    history::open_period(&mut app, last);
    assert!(app.incidents.window.is_some());
    assert_eq!(app.cursor_ms, Some(last));
    let texts = page_texts(&mut app, history::show);
    assert!(texts.contains("Events in the period"), "{texts}");
    // Use a query with no matches to verify filtering.
    app.incidents.search = "gibt es nicht".to_string();
    let texts = page_texts(&mut app, history::show);
    assert!(texts.contains("No events match the filter"), "{texts}");
    app.back_to_live();
    assert!(app.incidents.window.is_none());
}

/// Second machine with the same PIDs and start times as this one.
fn app_with_remote() -> App {
    let mut app = loaded_app();
    let mut remote = crate::data::Data::default();
    fill_catalog(&mut remote.catalog);
    remote.frames = app.data.frames.clone();
    remote.tree = app.data.tree.clone();
    remote.report = app.data.report.clone();
    remote.generation = 1;
    let (info, _) = crate::source::demo_remote();
    app.add_source(info, remote);
    app
}

/// Keep GPU and drive selections specific to each machine.
#[test]
fn gpu_choice_stays_with_its_computer() {
    let mut app = app_with_remote();
    let remote = remote_id(&app);
    app.gpu = Some(1);
    app.switch_source(remote);
    assert_eq!(app.gpu, None, "gehört zum anderen Rechner");
    app.gpu = Some(0);
    app.switch_source(mon_model::SourceId::LOCAL);
    assert_eq!(app.gpu, Some(1));
    app.switch_source(remote);
    assert_eq!(app.gpu, Some(0));
}

/// Recordings before format 6 identify only the primary GPU at the time. Never assign today's GPU 0
/// name or attach its history to a current adapter.
#[test]
fn an_older_recordings_main_card_does_not_get_a_name_of_today() {
    let mut app = loaded_app();
    app.demo = false;
    let mut info = app.source().clone();
    info.gpu_names = vec![
        "Today integrated graphics".into(),
        "Today dedicated graphics".into(),
    ];
    app.sources.replace_for_test(info);
    app.data.review = Some(Review {
        frames: vec![Frame {
            time_ms: 1_000_000,
            interval_s: 1.0,
            system: SystemMetric {
                gpus: vec![GpuMetric {
                    utilization_percent: Some(80.0),
                    memory_total_bytes: Some(32 << 30),
                    ..Default::default()
                }],
                gpu_main_only: true,
                ..Default::default()
            },
            ..Default::default()
        }],
        catalog: Catalog::default(),
        start_ms: 1_000_000,
        note: None,
    });
    app.cursor_ms = Some(1_000_000);
    let text = page_texts(&mut app, resources::gpu);
    assert!(!text.contains("Today"), "{text}");
    assert!(!text.contains("GPU 0"), "{text}");
    assert!(text.contains("Graphics card"), "{text}");
    assert!(text.contains("80"), "{text}");
}

fn remote_id(app: &App) -> mon_model::SourceId {
    app.sources
        .infos()
        .iter()
        .find(|info| !info.is_local())
        .expect("zweiter Rechner")
        .id
}

#[test]
fn each_computer_keeps_its_own_selection_and_moment() {
    let mut app = app_with_remote();
    let remote = remote_id(&app);
    let local_node = app.data.tree[0].clone();
    app.select(app.data.pick(&local_node));
    app.cursor_ms = Some(1_100_000);

    app.switch_source(remote);
    assert_eq!(app.source().id, remote);
    assert!(
        app.selection.is_none(),
        "Auswahl gehört zum anderen Rechner"
    );
    assert!(app.cursor_ms.is_none());
    // Same PID and start time, different process.
    assert!(app.data.tree.iter().any(|node| node.key == local_node.key));
    app.select(app.data.pick(&app.data.tree[1]));

    app.switch_source(mon_model::SourceId::LOCAL);
    assert_eq!(
        app.selection.as_ref().map(|node| node.key),
        Some(local_node.key)
    );
    assert_eq!(app.cursor_ms, Some(1_100_000));
    app.switch_source(remote);
    assert_eq!(
        app.selection.as_ref().map(|node| node.key),
        Some(app.data.tree[1].key)
    );
}

#[test]
fn another_computer_never_reaches_local_process_actions() {
    let mut app = app_with_remote();
    let remote = remote_id(&app);
    assert!(app.local().is_some());
    // Switching machines must invalidate the pending confirmation for this machine.
    let node = node_with(&[key(10)]);
    app.kill_request = Some(crate::app::KillRequest {
        source: mon_model::SourceId::LOCAL,
        label: "firefox".to_string(),
        targets: app.targets_of(&app.data.pick(&node)).0,
        protected: 0,
        ports: Vec::new(),
    });
    app.switch_source(remote);
    assert!(
        app.kill_request.is_none(),
        "Rückfrage schließt beim Wechsel"
    );
    assert!(app.local().is_none());
    assert!(!app.can_act());

    // Even a direct call must stop before reaching the process API, regardless of whether the PID
    // exists locally.
    let node = app.data.tree[0].clone();
    let (foreign, _) = app.targets_of(&app.data.pick(&node));
    app.toggle_suspend(&foreign);
    app.toggle_throttle(&foreign);
    assert!(app.suspended.is_empty() && app.throttled.is_empty());
    assert!(app.status.as_ref().is_some_and(|(_, _, ok)| !ok));
    app.request_end(&app.data.pick(&node));
    assert!(app.kill_request.is_none());

    // Never query local icon or file metadata caches for remote processes.
    let context = egui::Context::default();
    let cached = app.local().and_then(|local| local.cache_key(node.key));
    assert!(crate::process_info::get(&context, &node, cached.as_ref(), true).is_none());
}

/// Node with the specified members.
fn node_with(members: &[ProcKey]) -> mon_collect::tree::Node {
    let mut app = loaded_app();
    let mut node = app.data.tree.remove(0);
    node.key = members[0];
    node.members = members.to_vec();
    node
}

/// Add a real local process to the local data. The test process is protected, so inspect a
/// short-lived child without acting on it.
fn with_process(app: &mut App, pid: u32) -> ProcKey {
    let key = ProcKey {
        pid,
        start_time: crate::platform::procinfo::start_time(pid).expect("Startzeit"),
    };
    app.data.catalog.insert(ProcMeta {
        key,
        parent: None,
        parent_pid: 0,
        name: "ping.exe".to_string(),
        session: 1,
        command: None,
        directory: None,
        inherited: Default::default(),
    });
    key
}

/// A windowless child process that waits briefly.
fn idle_child() -> std::process::Child {
    let mut command = if cfg!(windows) {
        let mut command = std::process::Command::new("ping");
        command.args(["-n", "30", "127.0.0.1"]);
        command
    } else {
        let mut command = std::process::Command::new("sleep");
        command.arg("30");
        command
    };
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    command
        .stdout(std::process::Stdio::null())
        .spawn()
        .expect("Kindprozess")
}

#[test]
fn a_target_works_only_on_the_computer_and_boot_where_it_was_chosen() {
    let mut app = app_with_remote();
    let remote = remote_id(&app);
    let mut child = idle_child();
    let own = with_process(&mut app, child.id());
    let (here, _) = app.targets_of(&app.data.pick(&node_with(&[own])));
    // Check eligibility only. The target is this test process.
    assert!(app.local().unwrap().process(&here[0]).is_some());
    let fake = ProcKey {
        pid: u32::MAX - 7,
        start_time: 1,
    };
    let (unknown, _) = app.targets_of(&app.data.pick(&node_with(&[fake])));
    assert!(
        app.local().unwrap().process(&unknown[0]).is_none(),
        "nur Prozesse aus den eigenen Daten, die es hier gibt"
    );

    // Select a remote process with a deliberately matching PID and start time.
    app.switch_source(remote);
    with_process(&mut app, child.id());
    let (foreign, _) = app.targets_of(&app.data.pick(&node_with(&[own])));
    app.switch_source(mon_model::SourceId::LOCAL);
    assert!(
        app.local().unwrap().process(&foreign[0]).is_none(),
        "die Herkunft bleibt am Ziel, auch nach dem Wechsel"
    );
    assert!(
        app.act("Suspended", &foreign, crate::source::Action::Suspend)
            .is_empty()
    );
    assert!(app.status.as_ref().is_some_and(|(_, _, ok)| !ok));

    // A local target from an earlier boot is invalid.
    let mut info = app.source().clone();
    info.boot = mon_model::BootId(info.boot.0 + 10);
    app.sources.replace_for_test(info);
    assert!(app.local().unwrap().process(&here[0]).is_none());
    let _ = child.kill();
    let _ = child.wait();
    // The proof borrows the app. Calling `app.switch_source(...)` while a `Local` is still in use
    // would fail to compile, as would saving it for later.
}

#[test]
fn a_node_picked_on_another_computer_stays_foreign_after_switching() {
    let mut app = app_with_remote();
    let remote = remote_id(&app);
    // Inspect a short-lived child without acting on it.
    let mut child = idle_child();
    let key = with_process(&mut app, child.id());
    // The other machine deliberately reports the same PID and start time.
    app.switch_source(remote);
    with_process(&mut app, child.id());
    let foreign = app.data.pick(&node_with(&[key]));
    app.select(foreign.clone());
    app.switch_source(mon_model::SourceId::LOCAL);
    let (targets, _) = app.targets_of(&foreign);
    assert!(targets.is_empty(), "ein fremder Knoten wird nicht lokal");
    app.request_end(&foreign);
    assert!(app.kill_request.is_none());
    // Switching back restores the remote selection without allowing a local action.
    app.switch_source(remote);
    let selected = app.selection.clone().expect("Auswahl bleibt beim Rechner");
    assert!(app.local().is_none());
    assert!(
        app.targets_of(&selected)
            .0
            .iter()
            .all(|target| target.key() == key)
    );
    app.switch_source(mon_model::SourceId::LOCAL);
    // The same key from local data is a valid local target.
    let (here, _) = app.targets_of(&app.data.pick(&node_with(&[key])));
    assert!(app.local().unwrap().process(&here[0]).is_some());
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn a_late_selection_from_another_computer_is_not_renewed_as_local() {
    let mut app = app_with_remote();
    let remote = remote_id(&app);
    // Both demo machines share PIDs and names.
    app.switch_source(remote);
    let foreign = app.data.pick(&app.data.tree[0]);
    app.switch_source(mon_model::SourceId::LOCAL);
    assert!(
        app.data
            .tree
            .iter()
            .any(|node| node.key == foreign.key && node.label == foreign.label),
        "der gleiche Knoten existiert hier"
    );
    // Ignore delayed commands such as a late palette action.
    app.select(foreign.clone());
    assert!(app.selection.is_none());
    // Details must never refresh a stray remote selection as local.
    app.selection = Some(foreign);
    let mut driver = Driver::new();
    driver.frame(&mut app, Page::Processes, Vec::new());
    assert!(app.selection.is_none());
    assert!(app.kill_request.is_none());
}
#[test]
fn unbound_data_leads_to_no_targets() {
    let app = loaded_app();
    let unbound = crate::data::Data::default();
    let node = unbound.pick(&app.data.tree[0]);
    assert!(app.targets_of(&node).0.is_empty());
}

#[test]
fn another_computer_never_reads_the_recordings_of_this_one() {
    let mut app = app_with_remote();
    let remote = remote_id(&app);
    app.switch_source(remote);
    assert!(!app.incidents.reads_recordings());
    let mut info = app.source().clone();
    info.boot = mon_model::BootId(info.boot.0 + 1);
    app.update_source(info);
    assert!(
        !app.incidents.reads_recordings(),
        "auch nach einem Neustart nur Daten im Speicher"
    );
    // Never start a local read for another machine, even if a pending state requests it.
    app.incidents = crate::history::IncidentState::default();
    let context = egui::Context::default();
    history::refresh_incidents(&mut app, &context);
    assert!(!app.incidents.is_loading());
    // Open an incident from memory without reading recording files.
    let incident = mon_diagnose::Incident {
        start_ms: 1_100_000,
        end_ms: 1_120_000,
        symptom: mon_diagnose::Symptom::Hang,
        title: "Hang".to_string(),
        kind: None,
        consumer: None,
    };
    history::open_incident(&mut app, &incident);
    assert!(app.data.review.is_none());
    assert_eq!(app.cursor_ms, Some(1_120_000));
    history::open_period(&mut app, 1_150_000);
    assert!(app.data.review.is_none());
}

#[test]
fn process_filter_and_sort_belong_to_each_computer() {
    let mut app = app_with_remote();
    let remote = remote_id(&app);
    app.filter = "nur hier".to_string();
    app.order.ascending = true;
    app.switch_source(remote);
    assert!(app.filter.is_empty());
    assert!(!app.order.ascending);
    app.switch_source(mon_model::SourceId::LOCAL);
    assert_eq!(app.filter, "nur hier");
    assert!(app.order.ascending);
}

#[test]
fn a_reboot_of_another_computer_starts_its_view_fresh() {
    let mut app = app_with_remote();
    let remote = remote_id(&app);
    app.switch_source(remote);
    app.select(app.data.pick(&app.data.tree[0]));
    let mut info = app.source().clone();
    app.update_source(info.clone());
    assert!(app.selection.is_some(), "Gleicher Boot: Ansicht bleibt");

    info.boot = mon_model::BootId(info.boot.0 + 1);
    app.update_source(info.clone());
    assert!(
        app.selection.is_none(),
        "Nach einem Neustart gelten alte PIDs nicht mehr"
    );
    assert!(app.data.frames.is_empty());
    assert_eq!(app.source().boot, info.boot);

    // Reset the view even when inactive.
    app.switch_source(mon_model::SourceId::LOCAL);
    info.boot = mon_model::BootId(info.boot.0 + 1);
    app.update_source(info);
    app.switch_source(remote);
    assert!(app.data.frames.is_empty());
}

#[test]
fn local_capture_keeps_flowing_while_another_computer_is_shown() {
    let mut app = app_with_remote();
    let frames = app.data.frames.len();
    app.switch_source(remote_id(&app));
    app.data.frames.clear();
    app.local_data_mut().frames.push(stressed_frame(2_000_000));
    assert_eq!(app.local_data().frames.len(), frames + 1);
    assert!(app.data.frames.is_empty(), "gezeigter Rechner unverändert");
    app.switch_source(mon_model::SourceId::LOCAL);
    assert_eq!(app.data.frames.len(), frames + 1);
}

#[test]
fn every_page_renders_for_another_computer_without_local_features() {
    let mut app = app_with_remote();
    app.switch_source(remote_id(&app));
    app.selection = app.data.tree.first().map(|node| app.data.pick(node));
    for page in PAGES.into_iter().chain([Page::Storage]) {
        run_page(&mut app, page);
    }
    let storage = page_texts(&mut app, storage::show);
    assert!(
        storage.contains("The storage map is available for this computer only."),
        "{storage}"
    );
    let history = page_texts(&mut app, history::show);
    assert!(!history.contains("Recordings"), "{history}");
    let details = page_texts(&mut app, crate::details::show);
    assert!(
        details.contains("Only possible on this computer"),
        "{details}"
    );
    let top = page_texts(&mut app, crate::topbar::show);
    assert!(top.contains("build-server"), "{top}");
}

#[test]
fn a_computer_reported_by_an_extension_becomes_a_source_with_its_own_data() {
    use mon_plugin::host::Event;
    use mon_plugin::protocol::SourceDescription;
    let mut app = loaded_app();
    let source = SourceDescription {
        index: 0,
        name: "demo-server".to_string(),
        os: "Ubuntu".to_string(),
        boot: 7,
        capabilities: Vec::new(),
        platform: "linux".to_string(),
        cpu_name: None,
        gpu_names: Vec::new(),
    };
    let key = ProcKey {
        pid: 812,
        start_time: 1,
    };
    let update = mon_ipc::wire::Update {
        metas: vec![ProcMeta {
            key,
            parent: None,
            parent_pid: 1,
            name: "postgres".to_string(),
            session: 0,
            command: None,
            directory: None,
            inherited: Default::default(),
        }],
        frames: vec![mon_model::Frame {
            time_ms: mon_runtime::now_ms(),
            ..mon_model::Frame::default()
        }],
        live: vec![key],
        usage: vec![(key, mon_model::ProcUsage::default())],
        ..mon_ipc::wire::Update::default()
    };
    let changes = app.extensions.inject(
        "demo",
        vec![
            Event::Source(source),
            Event::Update {
                source: 0,
                baseline: true,
                update,
            },
        ],
    );
    app.apply_extension_changes(changes);
    let id = crate::extensions::source_id("demo", 0);
    assert!(app.sources.info(id).is_some(), "im Rechnerwechsel");
    // Store readings with the remote machine that supplied them.
    assert!(!app.local_data().catalog.contains(&key));
    app.switch_source(id);
    assert!(app.data.catalog.contains(&key));
    assert!(app.local().is_none(), "kein Eingriff in fremde Prozesse");
    let (_, note) = crate::topbar::source_label(&app, app.source());
    assert_eq!(note, "Ubuntu");
    app.extensions.inject(
        "demo",
        vec![Event::Offline {
            source: 0,
            reason: "ended".to_string(),
        }],
    );
    let (_, note) = crate::topbar::source_label(&app, app.source());
    assert!(note.contains("offline"), "{note}");

    // After reboot, reset the displayed snapshot and use the new name even with identical PID and
    // start time.
    let rebooted = SourceDescription {
        index: 0,
        name: "demo-server".to_string(),
        os: "Ubuntu".to_string(),
        boot: 8,
        capabilities: Vec::new(),
        platform: "linux".to_string(),
        cpu_name: None,
        gpu_names: Vec::new(),
    };
    let mut renamed = update_named("nginx", key);
    renamed.frames[0].time_ms = mon_runtime::now_ms() + 1000;
    let changes = app.extensions.inject(
        "demo",
        vec![
            Event::Source(rebooted),
            Event::Update {
                source: 0,
                baseline: true,
                update: renamed,
            },
        ],
    );
    app.apply_extension_changes(changes);
    assert_eq!(app.data.frames.len(), 1, "kein Takt des alten Starts");
    assert_eq!(app.data.catalog.get(&key).unwrap().name, "nginx");
}

fn update_named(name: &str, key: ProcKey) -> mon_ipc::wire::Update {
    mon_ipc::wire::Update {
        metas: vec![ProcMeta {
            key,
            parent: None,
            parent_pid: 1,
            name: name.to_string(),
            session: 0,
            command: None,
            directory: None,
            inherited: Default::default(),
        }],
        frames: vec![mon_model::Frame {
            time_ms: mon_runtime::now_ms(),
            ..mon_model::Frame::default()
        }],
        live: vec![key],
        usage: vec![(key, mon_model::ProcUsage::default())],
        ..mon_ipc::wire::Update::default()
    }
}

#[test]
fn autostarts_list_every_source_with_publisher_scope_and_state() {
    let mut app = loaded_app();
    let text = page_texts(&mut app, crate::autostarts::show);
    for expected in [
        "Registry",
        "Startup folders",
        "Scheduled tasks",
        "Cloud Sync",
        "Cloud Sync Inc.",
        "Vendor Updater",
        "This user",
        "All users",
        "Publisher",
        "Running now",
        "Locked",
        "Won't start",
        "Select an entry",
    ] {
        assert!(text.contains(expected), "{expected}: {text}");
    }
}

/// Toggle unlocked entries and leave locked ones unchanged.
#[test]
fn the_switch_turns_an_autostart_off_and_locked_ones_stay() {
    let mut app = loaded_app();
    let mut driver = Driver::new();
    let state = |app: &App, name: &str| {
        app.autostarts
            .entries
            .as_ref()
            .unwrap()
            .iter()
            .find(|entry| entry.name == name)
            .unwrap()
            .enabled
    };
    let at = driver
        .find(&mut app, Page::Autostarts, "Switch off Browser")
        .expect("Schalter");
    driver.click(&mut app, Page::Autostarts, at.x, at.y);
    assert!(!state(&app, "Browser"));
    let status = app
        .status
        .as_ref()
        .map(|(text, _, _)| text.clone())
        .unwrap();
    assert!(status.contains("Browser"), "{status}");
    let again = driver
        .find(&mut app, Page::Autostarts, "Switch on Browser")
        .expect("wieder einschaltbar");
    driver.click(&mut app, Page::Autostarts, again.x, again.y);
    assert!(state(&app, "Browser"));

    let locked = driver
        .find(&mut app, Page::Autostarts, "Switch off Security tray")
        .expect("gesperrter Schalter");
    driver.click(&mut app, Page::Autostarts, locked.x, locked.y);
    assert!(state(&app, "Security tray"));
}

/// Selecting a row shows the command, source location and any lock reason.
#[test]
fn a_chosen_autostart_shows_its_command_place_and_lock_reason() {
    let mut app = loaded_app();
    let mut driver = Driver::new();
    let row = driver
        .find(&mut app, Page::Autostarts, "Cloud Sync")
        .expect("Zeile");
    driver.click(&mut app, Page::Autostarts, row.x, row.y);
    let text = page_texts(&mut app, crate::autostarts::show);
    for expected in [
        "/background",
        "Defined in",
        "Starts automatically",
        "Switch off",
    ] {
        assert!(text.contains(expected), "{expected}: {text}");
    }
    app.autostarts.selected = Some(
        crate::demo::autostarts()
            .into_iter()
            .find(|entry| entry.name == "Vendor Updater")
            .unwrap()
            .id,
    );
    let text = page_texts(&mut app, crate::autostarts::show);
    assert!(text.contains("Needs administrator rights"), "{text}");
}

#[test]
fn the_filter_shows_only_switched_off_autostarts() {
    let mut app = loaded_app();
    app.autostarts.show = crate::autostarts::Show::Disabled;
    let text = page_texts(&mut app, crate::autostarts::show);
    assert!(text.contains("Game Launcher"), "{text}");
    assert!(!text.contains("Cloud Sync"), "{text}");
    app.autostarts.show = crate::autostarts::Show::All;
    app.autostarts.filter = "nothing like this".to_string();
    let text = page_texts(&mut app, crate::autostarts::show);
    assert!(text.contains("No entry matches the filter."), "{text}");
}

#[test]
fn autostarts_of_another_computer_are_not_mixed_with_this_one() {
    let mut app = app_with_remote();
    let remote = remote_id(&app);
    app.switch_source(remote);
    let text = page_texts(&mut app, crate::autostarts::show);
    assert!(text.contains("for this computer only"), "{text}");
    assert!(!text.contains("Cloud Sync"), "{text}");
}

/// Tall, narrow filled rectangles resembling vertical scrollbar tracks.
fn collect_bar_rects(shape: &egui::Shape, rects: &mut Vec<Rect>) {
    match shape {
        egui::Shape::Rect(rect) if rect.rect.width() <= 16.0 && rect.rect.height() >= 100.0 => {
            rects.push(rect.rect);
        }
        egui::Shape::Vec(shapes) => {
            for inner in shapes {
                collect_bar_rects(inner, rects);
            }
        }
        _ => {}
    }
}

#[test]
fn processes_vertical_scrollbar_stays_in_view_when_the_table_is_wider_than_the_window() {
    let mut app = app_with_many_programs();
    let context = egui::Context::default();
    crate::theme::install(&context);
    let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(500.0, 500.0));
    let mut rects = Vec::new();
    for pass in 0..3 {
        let input = egui::RawInput {
            screen_rect: Some(screen),
            time: Some(0.1 * (pass + 1) as f64),
            ..egui::RawInput::default()
        };
        let mut output = context.run_ui(input, |ui| processes::show(&mut app, ui));
        output.textures_delta.clear();
        rects.clear();
        for clipped in &output.shapes {
            collect_bar_rects(&clipped.shape, &mut rects);
        }
    }
    assert!(
        rects
            .iter()
            .any(|rect| rect.right() >= screen.right() - 20.0),
        "keine senkrechte Scrollbar am rechten Rand gefunden: {rects:?}"
    );
    assert!(
        rects.iter().all(|rect| rect.right() <= screen.right()),
        "senkrechte Scrollbar liegt außerhalb des Fensters: {rects:?}"
    );
}

/// Demo data ends at full CPU load, only partly explained by measured processes, with three agent
/// sessions in one project. The card shows each step, the remainder and a possible process storm.
/// The list groups the sessions into one row.
#[test]
fn overview_shows_unattributed_cpu_and_one_row_per_agent_project() {
    let mut app = App::for_test();
    crate::demo::fill(&mut app.data);
    app.data.prepare_sparks(None);
    let finding = app
        .data
        .report
        .findings
        .iter()
        .find(|finding| finding.kind == mon_diagnose::Kind::CpuSaturated)
        .expect("CPU-Befund")
        .clone();
    let roles: Vec<&str> = finding.chain.iter().map(|step| step.role).collect();
    assert!(roles.contains(&"Not attributed"), "{roles:?}");
    assert!(roles.contains(&"Process storm"), "{roles:?}");
    assert!(roles.contains(&"Most seen starts from"), "{roles:?}");
    assert!(finding.chain.len() > 3, "{roles:?}");
    app.show_all_findings = true;

    let context = egui::Context::default();
    crate::theme::install(&context);
    let mut texts = String::new();
    for _ in 0..3 {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_max(pos2(0.0, 0.0), pos2(1400.0, 2000.0))),
            ..egui::RawInput::default()
        };
        let mut output = context.run_ui(input, |ui| overview::show(&mut app, ui));
        output.textures_delta.clear();
        texts.clear();
        for clipped in &output.shapes {
            collect_texts(&clipped.shape, &mut texts);
        }
    }
    for step in &finding.chain {
        assert!(texts.contains(step.role), "{} fehlt:\n{texts}", step.role);
    }
    assert!(texts.contains("claude · web-shop  ×3"), "{texts}");
}

/// A minimized Windows window has zero width and height. The conversion used by
/// `Painter::read_screen_rgba` after `glReadPixels` must return an empty image without a “chunk
/// size must be non-zero” panic (egui_glow 0.37.0 patched in `vendor/egui_glow`). Empty images must
/// produce no file.
#[test]
fn a_capture_without_pixels_is_empty_and_writes_no_file() {
    use eframe::egui_glow::painter::image_from_gl_rows;

    let empty = image_from_gl_rows([0, 680], &[]);
    assert_eq!(empty.size, [0, 680]);
    assert!(empty.pixels.is_empty());
    assert!(image_from_gl_rows([1080, 0], &[]).pixels.is_empty());

    // Two single-pixel rows in OpenGL order, bottom first.
    let image = image_from_gl_rows([1, 2], &[1, 2, 3, 255, 4, 5, 6, 255]);
    assert_eq!(image.size, [1, 2]);
    assert_eq!(
        image.pixels,
        [
            egui::Color32::from_rgba_premultiplied(4, 5, 6, 255),
            egui::Color32::from_rgba_premultiplied(1, 2, 3, 255),
        ]
    );

    let path =
        std::env::temp_dir().join(format!("mon-empty-screenshot-{}.bmp", std::process::id()));
    crate::app::save_screenshot(&path, &empty);
    assert!(!path.exists());
}

/// `--screenshot` waits for a drawable window and exits without an image on timeout.
#[test]
fn a_screenshot_waits_for_a_window_with_pixels() {
    use crate::app::{ScreenshotJob, take_screenshot};
    use egui::{ViewportCommand, ViewportId, ViewportInfo, vec2};

    let context = egui::Context::default();
    let frame = |job: &mut ScreenshotJob, viewport: ViewportInfo| {
        let mut input = egui::RawInput::default();
        input.viewports.insert(ViewportId::ROOT, viewport);
        let mut output = context.run_ui(input, |ui| take_screenshot(job, ui.ctx()));
        output.textures_delta.clear();
        let commands = &output.viewport_output[&ViewportId::ROOT].commands;
        (
            commands
                .iter()
                .any(|command| matches!(command, ViewportCommand::Screenshot(_))),
            commands.contains(&ViewportCommand::Close),
        )
    };
    let sized = |width: f32, height: f32| ViewportInfo {
        inner_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(width, height))),
        minimized: Some(false),
        ..ViewportInfo::default()
    };
    let minimized = ViewportInfo {
        minimized: Some(true),
        ..ViewportInfo::default()
    };

    let mut job = ScreenshotJob::due("unused.bmp", std::time::Duration::ZERO);
    assert_eq!(frame(&mut job, minimized.clone()), (false, false));
    assert_eq!(frame(&mut job, sized(0.0, 680.0)), (false, false));
    assert_eq!(frame(&mut job, sized(1080.0, 680.0)), (true, false));
    // Request only one screenshot.
    assert_eq!(frame(&mut job, sized(1080.0, 680.0)), (false, false));

    let mut late = ScreenshotJob::due("unused.bmp", std::time::Duration::from_secs(31));
    assert_eq!(frame(&mut late, minimized), (false, true));
}

/// Synthetic analysis result for processes from `loaded_app`.
fn analysis_result(threads: &[(u32, &str, f32)]) -> crate::analysis::State {
    use crate::analysis::{CoreLoad, Finished, HotThread, Report, State};
    State::Done(Box::new(Finished::new(Report {
        seconds: 5.0,
        finished_ms: mon_runtime::now_ms(),
        cores: vec![
            CoreLoad {
                busy: 99.0,
                interrupts: 0.0,
            },
            CoreLoad {
                busy: 20.0,
                interrupts: 0.0,
            },
        ],
        threads: threads
            .iter()
            .map(|&(pid, name, percent)| HotThread {
                process: key(pid),
                process_name: name.to_string(),
                tid: pid * 100,
                percent,
                seen_on: Vec::new(),
                placement: Default::default(),
            })
            .collect(),
        threads_total: 55.0,
        own_cpu_ms: Some(16.0),
    })))
}

/// Screen reader name of an icon button.
fn button_label(glyph: &str, text: &str) -> String {
    format!("{glyph}  {text}")
}

#[test]
fn analysis_is_its_own_page_and_opening_it_never_measures() {
    use crate::theme::icon;
    let mut app = loaded_app();
    let mut driver = Driver::with_rail();
    let entry = driver
        .find(&mut app, Page::Overview, "Analysis")
        .expect("Eintrag in der Leiste");
    driver.click(&mut app, Page::Overview, entry.x, entry.y);
    assert_eq!(app.page, Page::Analysis);
    assert!(matches!(app.load_analysis, crate::analysis::State::Idle));

    palette_run(&mut driver, &mut app, "analysis");
    assert_eq!(app.page, Page::Analysis);
    assert!(matches!(app.load_analysis, crate::analysis::State::Idle));

    let page = page_texts(&mut app, crate::analysis::show);
    assert!(page.contains("What is causing the load?"), "{page}");
    assert!(page.contains("Analyze now"), "{page}");
    assert!(page.contains("who started it"), "{page}");
    assert!(matches!(app.load_analysis, crate::analysis::State::Idle));

    // The CPU page links to Analysis at the top and keeps results off the core charts.
    let cpu = page_texts(&mut app, resources::cpu);
    assert!(cpu.contains("What is causing the load?"), "{cpu}");
    assert!(!cpu.contains("Full logical processors"), "{cpu}");
    assert!(
        driver
            .find(
                &mut app,
                Page::Cpu,
                &button_label(icon::SEARCH, "Analyze now")
            )
            .is_some()
    );
    assert!(matches!(app.load_analysis, crate::analysis::State::Idle));
}

#[test]
fn one_measurement_runs_until_cancelled_while_moving_between_pages() {
    use crate::theme::icon;
    let mut app = loaded_app();
    let mut driver = Driver::with_rail();
    let analyze = driver
        .find(
            &mut app,
            Page::Cpu,
            &button_label(icon::SEARCH, "Analyze now"),
        )
        .expect("Knopf auf der CPU-Seite");
    driver.click(&mut app, Page::Cpu, analyze.x, analyze.y);
    assert_eq!(app.page, Page::Analysis, "zeigt die laufende Messung");
    let started = app.load_analysis.started().expect("misst");

    for page in [Page::Overview, Page::Processes, Page::Cpu, Page::Analysis] {
        driver.frame(&mut app, page, Vec::new());
        driver.frame(&mut app, page, Vec::new());
    }
    assert_eq!(
        app.load_analysis.started(),
        Some(started),
        "Seitenwechsel startet keine zweite Messung"
    );
    // While sampling, the CPU page offers only a link to the current run.
    assert!(
        driver
            .find(
                &mut app,
                Page::Cpu,
                &button_label(icon::SEARCH, "Analyze now")
            )
            .is_none()
    );
    let cpu = page_texts(&mut app, resources::cpu);
    assert!(cpu.contains("Open analysis"), "{cpu}");

    let cancel = driver
        .find(
            &mut app,
            Page::Analysis,
            &button_label(icon::STOP, "Cancel"),
        )
        .expect("Abbrechen");
    driver.click(&mut app, Page::Analysis, cancel.x, cancel.y);
    assert!(matches!(app.load_analysis, crate::analysis::State::Idle));
}

#[test]
fn analysis_shows_where_a_busy_process_comes_from_and_opens_its_details_in_place() {
    use crate::theme::icon;
    let mut app = loaded_app();
    app.load_analysis = analysis_result(&[(21, "node.exe", 100.0), (11, "firefox.exe", 30.0)]);
    let page = page_texts(&mut app, crate::analysis::show);
    for text in [
        "node.exe (21)",
        "Belongs to",
        "codex",
        "Started by",
        "codex.exe (20)",
        "explorer.exe (1)",
        "node.exe --flag",
        "Still running",
        "does not prove which of them caused its load",
    ] {
        assert!(page.contains(text), "{text} fehlt: {page}");
    }

    let mut driver = Driver::new();
    let firefox = driver
        .find(&mut app, Page::Analysis, "firefox.exe (11)")
        .expect("Zeile");
    driver.click(&mut app, Page::Analysis, firefox.x, firefox.y);
    let page = page_texts(&mut app, crate::analysis::show);
    assert!(page.contains("firefox.exe (10)"), "Starter: {page}");

    let details = driver
        .find(
            &mut app,
            Page::Analysis,
            &button_label(icon::INFO, "Show details"),
        )
        .expect("Details");
    driver.click(&mut app, Page::Analysis, details.x, details.y);
    assert_eq!(app.page, Page::Analysis, "bleibt bei der Analyse");
    let selected = app.selection.as_ref().expect("Auswahl");
    assert!(selected.members.contains(&key(11)), "{:?}", selected.key);
    assert!(!selected.members.contains(&key(21)));
}

#[test]
fn origin_stays_with_the_measured_process_and_says_when_it_is_unknown() {
    let mut app = loaded_app();
    // The collector has no record of PID 77.
    app.load_analysis = analysis_result(&[(77, "tool.exe", 90.0), (21, "node.exe", 50.0)]);
    let page = page_texts(&mut app, crate::analysis::show);
    assert!(page.contains("Origin not known"), "{page}");
    assert!(!page.contains("Show details"), "{page}");

    // The sampled process previously held PID 21. A different process owns it now.
    let crate::analysis::State::Done(finished) = &mut app.load_analysis else {
        unreachable!()
    };
    finished.report.threads[1].process.start_time += 1;
    finished.selected = 1;
    let page = page_texts(&mut app, crate::analysis::show);
    assert!(
        page.contains("Ended; PID 21 now belongs to another process"),
        "{page}"
    );
    assert!(
        !page.contains("codex.exe (20)"),
        "keine Herkunft über die PID: {page}"
    );

    // Preserve captured origins even after the catalog drops the process.
    app.load_analysis = analysis_result(&[(21, "node.exe", 50.0)]);
    crate::analysis::update(&mut app);
    app.data.catalog.retain(|_| false);
    app.data.tree.clear();
    let page = page_texts(&mut app, crate::analysis::show);
    assert!(page.contains("codex.exe (20)"), "{page}");
    assert!(page.contains("Ended since the measurement"), "{page}");
}

#[test]
fn analysis_result_stays_readable_in_a_narrow_window_and_after_navigation() {
    let mut app = loaded_app();
    app.load_analysis = analysis_result(&[(21, "node.exe", 100.0)]);
    let mut driver = Driver::with_rail();
    for page in [Page::Cpu, Page::Overview, Page::Analysis] {
        driver.frame(&mut app, page, Vec::new());
    }
    assert!(matches!(app.load_analysis, crate::analysis::State::Done(_)));
    let narrow = page_texts_sized(&mut app, crate::analysis::show, 480.0, 3000.0);
    for text in [
        "Busiest threads",
        "Started by",
        "codex.exe (20)",
        "Measure again",
    ] {
        assert!(narrow.contains(text), "{text} fehlt: {narrow}");
    }
}

#[test]
fn analysis_is_offered_only_for_live_data_of_this_computer() {
    let mut app = loaded_app();
    app.demo = true;
    let page = page_texts(&mut app, crate::analysis::show);
    assert!(page.contains("Not available with sample data"), "{page}");
    let mut driver = Driver::new();
    let analyze = driver
        .find(
            &mut app,
            Page::Analysis,
            &button_label(crate::theme::icon::SEARCH, "Analyze now"),
        )
        .expect("Knopf, gesperrt");
    driver.click(&mut app, Page::Analysis, analyze.x, analyze.y);
    assert!(matches!(app.load_analysis, crate::analysis::State::Idle));
}

fn enlarge(driver: &mut Driver, app: &mut App, page: Page, label: &str) {
    let point = driver
        .find(app, page, &format!("Enlarge chart · {label}"))
        .unwrap_or_else(|| panic!("Missing chart button for {label}"));
    driver.click(app, page, point.x, point.y);
    driver.frame(app, page, vec![]);
    assert!(
        crate::chart_view::is_open(&driver.context),
        "Did not open {label}"
    );
    assert_eq!(app.page, page);
}

#[test]
fn enlarged_chart_keeps_recorded_samples_and_its_own_cursor() {
    let mut app = loaded_app();
    app.demo = true;
    let mut driver = Driver::new();
    let mut peak = stressed_frame(6_000);
    peak.system.cpu_percent = 99.75;
    app.data.review = Some(Review {
        frames: vec![stressed_frame(5_000), peak, stressed_frame(7_000)],
        catalog: Catalog::default(),
        start_ms: 5_000,
        note: None,
    });
    app.cursor_ms = Some(5_000);
    let page = Page::Overview;
    enlarge(&mut driver, &mut app, page, "CPU");
    app.data.review.as_mut().unwrap().frames[1]
        .system
        .cpu_percent = 0.0;
    driver.key(&mut app, page, egui::Key::ArrowRight);
    let output = driver.frame(&mut app, page, vec![]);
    let mut text = String::new();
    for shape in output.shapes {
        collect_texts(&shape.shape, &mut text);
    }
    assert!(text.contains("Snapshot"));
    assert!(text.matches("99.75 %").count() >= 2, "{text}");
    driver.click(&mut app, page, 901.0, 450.0);
    let peak_button = format!("Peak  99.75 %  ·  {}", crate::theme::clock(6_000));
    let pos = driver
        .find(&mut app, page, &peak_button)
        .expect("Peak button");
    driver.click(&mut app, page, pos.x, pos.y);
    let mut selected = String::new();
    for shape in driver.frame(&mut app, page, vec![]).shapes {
        collect_texts(&shape.shape, &mut selected);
    }
    assert_eq!(selected.matches("99.75 %").count(), 2);
    driver.key(&mut app, page, egui::Key::Space);
    driver.key(&mut app, page, egui::Key::Escape);
    assert!(!crate::chart_view::is_open(&driver.context));
    assert!(app.is_reviewing());
    assert_eq!(app.cursor_ms, Some(5_000));
}

#[test]
fn enlarged_chart_opens_from_custom_views_without_changing_the_page() {
    let mut app = loaded_app();
    app.demo = true;
    app.incidents.use_demo(&app.data);
    app.memory_map = true;
    app.load_analysis = analysis_result(&[(10, "firefox", 34.0)]);
    app.storage.use_demo();
    let mut driver = Driver::new();
    for (page, label) in [
        (Page::Analysis, "Where the processor time went"),
        (Page::Storage, "C:"),
        (Page::Network, "Upload"),
        (Page::Cpu, "CPU 01"),
        (Page::Gpu, "Temperature"),
        (Page::Memory, "Physical memory"),
        (Page::History, "Timeline of the last 24 hours"),
        (Page::History, "By application · CPU"),
        (Page::History, "Response time"),
        (Page::Memory, "Memory by process group"),
        (Page::Processes, "CPU history · firefox"),
        (Page::Processes, "firefox · CPU"),
    ] {
        enlarge(&mut driver, &mut app, page, label);
        let close = driver.find(&mut app, page, "Close (Esc)").unwrap();
        driver.click(&mut app, page, close.x, close.y);
        assert!(!crate::chart_view::is_open(&driver.context), "{label}");
        assert!(app.selection.is_none());
        assert!(app.cursor_ms.is_none());
        assert!(app.incidents.window.is_none());
    }
}

#[test]
fn enlarged_chart_dismisses_empty_data_and_retains_incident_context() {
    let mut app = App::for_test();
    app.demo = true;
    let mut driver = Driver::new();
    enlarge(&mut driver, &mut app, Page::Network, "Download");
    let mut text = String::new();
    for shape in driver.frame(&mut app, Page::Network, vec![]).shapes {
        collect_texts(&shape.shape, &mut text);
    }
    assert!(text.contains("No data in this period"));
    driver.click(&mut app, Page::Network, 5.0, 430.0);
    assert!(!crate::chart_view::is_open(&driver.context));

    let mut app = loaded_app();
    app.demo = true;
    app.incidents.use_demo(&app.data);
    let incident = app.incidents.list.last().unwrap().clone();
    history::open_incident(&mut app, &incident);
    enlarge(&mut driver, &mut app, Page::History, "Disk latency");
    driver.key(&mut app, Page::History, egui::Key::Escape);
    assert!(!crate::chart_view::is_open(&driver.context));
    assert!(app.incidents.open.is_some());
    assert_eq!(app.cursor_ms, Some(incident.end_ms));
}

#[test]
fn enlarged_chart_on_a_computer_card_uses_that_machine_without_switching() {
    let mut app = loaded_app();
    app.demo = true;
    let (info, mut data) = crate::source::demo_remote();
    let name = info.name.clone();
    data.frames.last_mut().unwrap().system.cpu_percent = 43.25;
    app.add_source(info, data);
    app.cursor_ms = Some(1_250_000);
    let mut driver = Driver::new();
    enlarge(&mut driver, &mut app, Page::Computers, &name);
    let mut text = String::new();
    for shape in driver.frame(&mut app, Page::Computers, vec![]).shapes {
        collect_texts(&shape.shape, &mut text);
    }
    assert!(text.contains(&format!("Snapshot  ·  {name}")));
    assert!(text.contains("43.25 %"));
    driver.key(&mut app, Page::Computers, egui::Key::Escape);
    assert!(app.shows_local());
    assert_eq!(app.cursor_ms, Some(1_250_000));
}

#[test]
fn enlarged_daily_chart_distinguishes_minute_averages_from_the_peak_delay() {
    let mut app = loaded_app();
    app.demo = true;
    app.incidents.use_demo(&app.data);
    let time = mon_runtime::now_ms() / 60_000 * 60_000;
    app.incidents.overview = vec![history::Bucket {
        time_ms: time,
        cpu: 12.5,
        memory: Some(54.0),
        response_ms: Some(113.0),
    }];
    let mut driver = Driver::new();
    enlarge(
        &mut driver,
        &mut app,
        Page::History,
        "Timeline of the last 24 hours",
    );
    let mut text = String::new();
    for shape in driver.frame(&mut app, Page::History, vec![]).shapes {
        collect_texts(&shape.shape, &mut text);
    }
    for label in [
        "CPU (1 min average) 12.50 %",
        "RAM (1 min average) 54.00 %",
        "Response time (1 min maximum)  113.00 ms",
    ] {
        assert!(text.contains(label), "{label} missing from {text}");
    }
}

#[test]
fn enlarged_drive_charts_keep_the_selection_across_missing_samples() {
    use crate::chart_view::Unit;
    let mut app = loaded_app();
    app.demo = true;
    // C stays busy throughout. D is missing at the cursor and resumes one second later.
    let mut frames: Vec<_> = (0..=60)
        .map(|s| stressed_frame(1_000_000 + s * 1000))
        .collect();
    for (i, frame) in frames.iter_mut().enumerate() {
        if !(25..=32).contains(&i) {
            frame.system.disks.push(DiskMetric {
                label: "D".into(),
                read_per_s: 2_097_152.0,
                write_per_s: 1_048_576.0,
                latency_ms: 7.25,
                ..DiskMetric::default()
            });
        }
    }
    app.data.review = Some(Review {
        frames,
        catalog: Catalog::default(),
        start_ms: 1_000_000,
        note: None,
    });
    app.drive = Some("D".into());
    app.cursor_ms = Some(1_032_000);
    let mut driver = Driver::new();
    for (label, expected) in [
        ("Throughput", Unit::Rate.format(3_145_728.0)),
        ("Latency", "7.25 ms".into()),
    ] {
        enlarge(&mut driver, &mut app, Page::Disks, label);
        let text = driver.texts(&mut app, Page::Disks);
        assert!(text.contains(&format!("{label} · Drive D:")), "{text}");
        assert!(text.contains(&format!("Peak  {expected}  ·")), "{text}");
        let time = crate::theme::clock(1_032_000);
        assert!(text.contains(&format!("{time}\n –\n")), "{text}");
        driver.key(&mut app, Page::Disks, egui::Key::ArrowRight);
        let resumed = driver.texts(&mut app, Page::Disks);
        let next = crate::theme::clock(1_033_000);
        assert!(
            resumed.contains(&format!("{next}\n {expected}\n")),
            "{resumed}"
        );
        driver.key(&mut app, Page::Disks, egui::Key::Escape);
        assert_eq!(app.drive.as_deref(), Some("D"));
        assert_eq!(app.cursor_ms, Some(1_032_000));
    }
}

#[test]
fn enlarged_bar_charts_keep_the_time_of_the_displayed_recorded_frame() {
    let mut app = loaded_app();
    app.demo = true;
    let mut catalog = Catalog::default();
    fill_catalog(&mut catalog);
    let sample = 90_000_000;
    app.data.review = Some(Review {
        frames: vec![
            stressed_frame(5_000),
            stressed_frame(sample),
            stressed_frame(sample + 3_000),
        ],
        catalog,
        start_ms: 5_000,
        note: Some("Test recording".into()),
    });
    let mut driver = Driver::new();
    driver.topbar = true;
    for (label, value) in [("CPU", "98.00 %"), ("firefox · CPU", "60.00 %")] {
        app.cursor_ms = Some(sample + 1_500);
        enlarge(&mut driver, &mut app, Page::Processes, label);
        app.cursor_ms = Some(sample + 3_000);
        let text = driver.texts(&mut app, Page::Processes);
        assert!(text.contains(value), "{label}: {text}");
        let source = text
            .lines()
            .find(|line| line.starts_with("Snapshot"))
            .unwrap();
        let day = crate::theme::day_label(sample, mon_runtime::now_ms());
        let time = crate::theme::clock(sample);
        assert!(
            source.contains(&format!("Recording  ·  {day} {time}  ·  Test recording")),
            "{label}: {source}"
        );
        driver.key(&mut app, Page::Processes, egui::Key::Escape);
    }
}
