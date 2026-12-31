//! Device selection and time series for logical processors and sensors.

use eframe::egui::{self, Align2, Color32, Rect, RichText, Sense, Stroke, pos2, vec2};
use mon_model::{Frame, GpuMetric, SystemMetric};

use crate::app::{App, Page};
use crate::chart_view::{Plot, Unit};
use crate::charts::{self, TimeRange};
use crate::i18n::{t, tf};
use crate::kit::{self, Stat};
use crate::theme::{self, colors, icon, icons, regular, semibold, with_alpha};

#[derive(Clone, Copy, Debug)]
pub enum Metric<'a> {
    Cpu,
    Core(usize),
    Memory,
    Disk(DiskKey),
    Network,
    Gpu(GpuIndex),
    Temperature(GpuIndex),
    Fan(GpuIndex),
    Power(GpuIndex),
    Thermal,
    Delay,
    /// From the sensor sidecar (ADR 0003).
    CpuTemperature,
    CpuPower,
    BoardTemperature,
    /// Keep names associated with sensors even when they disappear or change order.
    BoardFan(&'a str),
}

impl Metric<'_> {
    pub fn value(self, frame: &Frame) -> Option<f32> {
        let system = &frame.system;
        let value = match self {
            Self::Cpu => Some(system.cpu_percent),
            Self::Core(index) => system.cpu_cores.get(index).copied(),
            Self::Memory => (system.memory_total_bytes > 0).then(|| system.memory_used_percent()),
            Self::Disk(wanted) => system
                .disks
                .iter()
                .find(|disk| DiskKey::of(&disk.label) == wanted)
                .map(|disk| disk.busy_percent),
            Self::Network => Some(system.net_down_per_s + system.net_up_per_s),
            Self::Gpu(index) => gpu_at(system, index).and_then(|gpu| gpu.utilization_percent),
            Self::Temperature(index) => gpu_at(system, index).and_then(|gpu| gpu.temperature_c),
            Self::Fan(index) => gpu_at(system, index).and_then(|gpu| gpu.fan_percent),
            Self::Power(index) => gpu_at(system, index).and_then(|gpu| gpu.power_w),
            Self::Thermal => system.thermal_zone_c,
            Self::Delay => Some(system.probes.sched_normal_ms),
            Self::CpuTemperature => system.sensors.as_ref().and_then(|item| item.cpu_c),
            Self::CpuPower => system.sensors.as_ref().and_then(|item| item.cpu_power_w),
            Self::BoardTemperature => system.sensors.as_ref().and_then(|item| item.board_c),
            Self::BoardFan(name) => system
                .sensors
                .as_ref()
                .and_then(|item| item.fans.iter().find(|fan| fan.name == name))
                .map(|fan| fan.rpm),
        };
        value.filter(|value| value.is_finite())
    }

    fn unit(self) -> Unit {
        match self {
            Self::Network => Unit::Rate,
            Self::Temperature(_)
            | Self::Thermal
            | Self::CpuTemperature
            | Self::BoardTemperature => Unit::Celsius,
            Self::Power(_) | Self::CpuPower => Unit::Watts,
            Self::BoardFan(_) => Unit::Rpm,
            Self::Delay => Unit::Milliseconds,
            _ => Unit::Percent,
        }
    }

    fn text(self, value: Option<f32>) -> String {
        value.map_or_else(
            || "–".to_string(),
            |value| match self {
                Self::Network => theme::rate(value),
                Self::Temperature(_)
                | Self::Thermal
                | Self::CpuTemperature
                | Self::BoardTemperature => format!("{value:.0} °C"),
                Self::Power(_) | Self::CpuPower => format!("{value:.0} W"),
                Self::BoardFan(_) => format!("{value:.0} rpm"),
                Self::Delay => format!("{} ms", crate::i18n::decimal(value, 1)),
                _ => format!("{value:.0} %"),
            },
        )
    }

    fn max(self, app: &App) -> f32 {
        match self {
            Self::Network => charts::auto_max(
                app.data.source_frames(),
                app.range(),
                &|frame| self.value(frame).unwrap_or(f32::NAN),
                1024.0 * 1024.0,
            ),
            Self::Power(_) | Self::CpuPower => charts::auto_max(
                app.data.source_frames(),
                app.range(),
                &|frame| self.value(frame).unwrap_or(f32::NAN),
                100.0,
            ),
            Self::BoardFan(_) => charts::auto_max(
                app.data.source_frames(),
                app.range(),
                &|frame| self.value(frame).unwrap_or(f32::NAN),
                1000.0,
            ),
            _ => 100.0,
        }
    }
}

fn at(app: &App, metric: Metric<'_>) -> Option<f32> {
    app.data
        .index_at(app.cursor_ms)
        .and_then(|index| metric.value(&app.data.source_frames()[index]))
}

/// Select the primary GPU or an adapter by index, such as GPU 0 or GPU 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuIndex {
    Main,
    At(usize),
}

/// Represent a disk by a fixed value derived from its ID so the metric needs no borrowed data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiskKey(u64);

impl DiskKey {
    pub fn of(label: &str) -> Self {
        Self(label.bytes().fold(0xcbf2_9ce4_8422_2325u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        }))
    }
}

struct Device {
    page: Page,
    drive: Option<String>,
    /// Adapter for a GPU entry.
    gpu: Option<usize>,
    title: String,
    subtitle: String,
    glyph: &'static str,
    color: Color32,
    metric: Metric<'static>,
}

impl Device {
    fn chart_title(&self) -> &str {
        match self.metric {
            Metric::Temperature(_) => t("GPU temperature"),
            _ => &self.title,
        }
    }
}

fn devices(app: &App, context: &egui::Context) -> Vec<Device> {
    let system = app
        .data
        .index_at(app.cursor_ms)
        .map(|index| &app.data.source_frames()[index].system);
    let mut list = vec![
        Device {
            page: Page::Cpu,
            drive: None,
            gpu: None,
            title: "CPU".into(),
            subtitle: system.map_or_else(String::new, |s| {
                format!(
                    "{} · {}",
                    at(app, Metric::Cpu).map_or_else(|| "–".into(), |v| format!("{v:.0} %")),
                    crate::i18n::ghz(s.cpu_mhz)
                )
            }),
            glyph: icon::CPU,
            color: colors(context).cpu,
            metric: Metric::Cpu,
        },
        Device {
            page: Page::Memory,
            drive: None,
            gpu: None,
            title: t("Memory").into(),
            subtitle: Metric::Memory.text(at(app, Metric::Memory)),
            glyph: icon::MEMORY,
            color: colors(context).memory,
            metric: Metric::Memory,
        },
    ];
    if let Some(system) = system {
        for disk in &system.disks {
            list.push(Device {
                page: Page::Disks,
                drive: Some(disk.label.clone()),
                gpu: None,
                title: tf("Drive {}", &[&disk.name()]),
                subtitle: format!(
                    "{:.0} % · {}",
                    disk.busy_percent,
                    theme::rate(disk.read_per_s + disk.write_per_s)
                ),
                glyph: icon::DISK,
                color: colors(context).disk,
                metric: Metric::Disk(DiskKey::of(&disk.label)),
            });
        }
    }
    // List each adapter separately as in Task Manager. Keep a placeholder page when no GPU is
    // present. Older sources that report only the primary GPU get a single entry.
    let main_only = system.is_some_and(|system| system.gpu_main_only);
    let gpus = system.map_or(0, |system| system.gpus.len()).max(1);
    let shown: Vec<GpuIndex> = if main_only {
        vec![GpuIndex::Main]
    } else {
        (0..gpus).map(GpuIndex::At).collect()
    };
    for index in shown {
        let load = Metric::Gpu(index);
        let temperature = at(app, Metric::Temperature(index));
        list.push(Device {
            page: Page::Gpu,
            drive: None,
            gpu: match index {
                GpuIndex::At(index) => Some(index),
                GpuIndex::Main => None,
            },
            title: match index {
                GpuIndex::At(index) if gpus > 1 => format!("GPU {index}"),
                _ => "GPU".to_string(),
            },
            // Integrated graphics often lack temperature readings. Show load alone in that case.
            subtitle: match temperature {
                Some(_) => format!(
                    "{} · {}",
                    load.text(at(app, load)),
                    Metric::Temperature(index).text(temperature)
                ),
                None => load.text(at(app, load)),
            },
            glyph: icon::GPU,
            color: colors(context).heat,
            metric: load,
        });
    }
    list.extend([
        Device {
            page: Page::Network,
            drive: None,
            gpu: None,
            title: t("Network").into(),
            subtitle: tf(
                "All adapters · {}",
                &[&Metric::Network.text(at(app, Metric::Network))],
            ),
            glyph: icon::NETWORK,
            color: colors(context).network,
            metric: Metric::Network,
        },
        Device {
            page: Page::Sensors,
            drive: None,
            gpu: None,
            title: t("Sensors").into(),
            subtitle: t("Temperature · fan · power").into(),
            glyph: icon::BOLT,
            color: colors(context).heat,
            metric: Metric::Temperature(GpuIndex::Main),
        },
    ]);
    list
}

fn selected(app: &App, device: &Device) -> bool {
    app.page == device.page
        && match device.page {
            Page::Disks => app.drive == device.drive,
            Page::Gpu => shown_gpu(app) == device.gpu.map_or(GpuIndex::Main, GpuIndex::At),
            _ => true,
        }
}

fn choose(app: &mut App, device: &Device) {
    app.open(device.page);
    if device.page == Page::Disks {
        app.drive.clone_from(&device.drive);
    }
    if device.page == Page::Gpu {
        app.gpu = device.gpu;
    }
}

/// Show the selected GPU or default to the primary one. If the source currently reports only its
/// primary GPU, use it without an index.
pub fn shown_gpu(app: &App) -> GpuIndex {
    let system = app
        .data
        .index_at(app.cursor_ms)
        .map(|index| &app.data.source_frames()[index].system);
    if system.is_some_and(|system| system.gpu_main_only) {
        return GpuIndex::Main;
    }
    let count = system.map_or(0, |system| system.gpus.len());
    GpuIndex::At(
        app.gpu
            .filter(|index| *index < count)
            .or_else(|| system.and_then(SystemMetric::main_gpu_index))
            .unwrap_or(0),
    )
}

/// Readings for one GPU index. [`GpuIndex::Main`] selects the primary GPU. Leave older primary-only
/// samples unindexed to avoid joining different adapters' histories.
pub fn gpu_at(system: &SystemMetric, index: GpuIndex) -> Option<GpuMetric> {
    match index {
        GpuIndex::Main => system.main_gpu(),
        GpuIndex::At(_) if system.gpu_main_only => None,
        GpuIndex::At(index) => system.gpus.get(index).copied(),
    }
}

pub fn selector(app: &mut App, ui: &mut egui::Ui) {
    ui.add_space(8.0);
    ui.label(
        RichText::new(t("Devices & sensors"))
            .font(semibold(13.0))
            .color(colors(ui.ctx()).ink_soft),
    );
    ui.add_space(8.0);
    egui::ScrollArea::vertical()
        .id_salt("device_selector")
        .show(ui, |ui| {
            for device in devices(app, ui.ctx()) {
                let chosen = selected(app, &device);
                let (rect, response) =
                    ui.allocate_exact_size(vec2(ui.available_width(), 88.0), Sense::click());
                let painter = ui.painter_at(rect);
                let body = rect.shrink(1.0);
                painter.rect_filled(
                    body,
                    8.0,
                    if chosen {
                        with_alpha(device.color, 28)
                    } else {
                        colors(ui.ctx()).raised
                    },
                );
                painter.rect_stroke(
                    body,
                    8.0,
                    Stroke::new(
                        if chosen { 1.5 } else { 1.0 },
                        if chosen || response.hovered() {
                            device.color
                        } else {
                            colors(ui.ctx()).line
                        },
                    ),
                    egui::StrokeKind::Inside,
                );
                painter.text(
                    pos2(body.left() + 10.0, body.top() + 13.0),
                    Align2::LEFT_TOP,
                    device.glyph,
                    icons(17.0),
                    device.color,
                );
                painter.text(
                    pos2(body.left() + 36.0, body.top() + 10.0),
                    Align2::LEFT_TOP,
                    &device.title,
                    semibold(14.0),
                    colors(ui.ctx()).ink,
                );
                painter.with_clip_rect(body.shrink(8.0)).text(
                    pos2(body.left() + 36.0, body.top() + 31.0),
                    Align2::LEFT_TOP,
                    &device.subtitle,
                    regular(11.5),
                    colors(ui.ctx()).ink_soft,
                );
                let plot = Rect::from_min_max(
                    pos2(body.left() + 10.0, body.top() + 57.0),
                    pos2(body.right() - 10.0, body.bottom() - 8.0),
                );
                charts::draw_series(
                    &painter,
                    plot,
                    app.data.source_frames(),
                    app.range(),
                    &|frame| device.metric.value(frame).unwrap_or(f32::NAN),
                    device.metric.max(app),
                    device.color,
                );
                kit::describe(
                    ui,
                    &response,
                    &format!("{}: {}", device.title, device.subtitle),
                );
                if kit::expand_button(ui, body.shrink(6.0), device.chart_title()) {
                    Plot::frames(
                        app.data.source_frames(),
                        app.range(),
                        &|frame| device.metric.value(frame).unwrap_or(f32::NAN),
                        device.color,
                        device.metric.unit(),
                        device.metric.max(app),
                    )
                    .open(ui, device.chart_title(), app.cursor_ms);
                }
                let response = response.on_hover_text(&device.subtitle);
                if response.clicked() {
                    choose(app, &device);
                }
                ui.add_space(5.0);
            }
        });
}

pub fn compact_selector(app: &mut App, ui: &mut egui::Ui) {
    let list = devices(app, ui.ctx());
    let current = list
        .iter()
        .find(|device| selected(app, device))
        .map_or_else(
            || t("Devices & sensors").to_string(),
            |device| device.title.clone(),
        );
    ui.horizontal(|ui| {
        ui.label(RichText::new(t("Performance")).color(colors(ui.ctx()).ink_soft));
        egui::ComboBox::from_id_salt("device_picker")
            .selected_text(current)
            .show_ui(ui, |ui| {
                for device in list {
                    if ui
                        .selectable_label(selected(app, &device), &device.title)
                        .clicked()
                    {
                        choose(app, &device);
                    }
                }
            });
    });
    ui.add_space(8.0);
}

fn grid(painter: &egui::Painter, plot: Rect, color: Color32) {
    painter.rect_filled(plot, 3.0, colors(painter.ctx()).sunken);
    for step in 0..=4 {
        let y = plot.top() + plot.height() * step as f32 / 4.0;
        painter.line_segment(
            [pos2(plot.left(), y), pos2(plot.right(), y)],
            Stroke::new(1.0, with_alpha(color, 23)),
        );
    }
    for step in 0..=8 {
        let x = plot.left() + plot.width() * step as f32 / 8.0;
        painter.line_segment(
            [pos2(x, plot.top()), pos2(x, plot.bottom())],
            Stroke::new(1.0, with_alpha(color, 23)),
        );
    }
}

fn graph_input(
    app: &mut App,
    response: &egui::Response,
    plot: Rect,
    range: TimeRange,
    metric: Metric<'_>,
) {
    if let Some(pointer) = response
        .hover_pos()
        .filter(|pointer| plot.contains(*pointer))
    {
        let time = range.time(plot, pointer.x);
        let frames = app.data.source_frames();
        let value = frames
            .partition_point(|frame| frame.time_ms <= time)
            .checked_sub(1)
            .and_then(|index| frames.get(index))
            .filter(|frame| time.saturating_sub(frame.time_ms) <= 4000)
            .and_then(|frame| metric.value(frame));
        response
            .clone()
            .on_hover_text_at_pointer(metric.text(value));
    }
    if response.double_clicked() {
        app.cursor_ms = None;
    } else if (response.clicked() || response.dragged())
        && let Some(pointer) = response
            .interact_pointer_pos()
            .filter(|pointer| plot.contains(*pointer))
    {
        app.cursor_ms = Some(range.time(plot, pointer.x));
    }
}

fn graph(
    app: &mut App,
    ui: &mut egui::Ui,
    title: &str,
    metric: Metric<'_>,
    color: Color32,
    height: f32,
) {
    let value = at(app, metric);
    let input = charts::panel(
        ui,
        &charts::Track {
            unit: metric.unit(),
            title,
            value_text: metric.text(value),
            color,
            max: metric.max(app),
            scale_text: Some(metric.text(Some(metric.max(app)))),
            value: &|frame| metric.value(frame).unwrap_or(f32::NAN),
            threshold: None,
        },
        app.data.source_frames(),
        app.range(),
        app.cursor_ms,
        !app.is_frozen() && !app.is_reviewing(),
        height,
        "",
        "Sensor unavailable",
    );
    if let Some(time) = input.set_cursor {
        app.cursor_ms = Some(time);
    }
    if input.clear_cursor {
        app.cursor_ms = None;
    }
}

/// Explain missing CPU temperature. Windows usually needs sensor setup. Linux reads `hwmon`
/// directly, so the machine may provide no reading.
#[cfg(windows)]
fn sensor_hint(app: &App) -> Option<&'static str> {
    (!app.sensors.installed && !app.demo)
        .then_some("CPU temperature and fans need sensor access: Settings → Sensor access.")
}

#[cfg(not(windows))]
fn sensor_hint(app: &App) -> Option<&'static str> {
    (!app.demo).then_some("This computer reports no CPU temperature or fans.")
}

fn cursor(app: &App, painter: &egui::Painter, plot: Rect, range: TimeRange) {
    if let Some(time) = app
        .cursor_ms
        .filter(|time| *time >= range.from_ms && *time <= range.to_ms)
    {
        let x = range.x(plot, time);
        painter.line_segment(
            [pos2(x, plot.top()), pos2(x, plot.bottom())],
            Stroke::new(1.0, colors(painter.ctx()).ink),
        );
    }
}

pub fn core_columns(width: f32) -> usize {
    (((width + 8.0) / 126.0).floor() as usize).clamp(1, 8)
}

pub fn core_grid(app: &mut App, ui: &mut egui::Ui) {
    let range = app.range();
    let count = app
        .data
        .source_frames()
        .iter()
        .filter(|frame| frame.time_ms >= range.from_ms && frame.time_ms <= range.to_ms)
        .map(|frame| {
            frame
                .system
                .cpu_cores
                .len()
                .max(frame.system.logical_cpus as usize)
        })
        .max()
        .unwrap_or(0);
    ui.horizontal(|ui| {
        ui.label(RichText::new(t("Logical processors")).font(semibold(15.0)));
        ui.label(
            RichText::new(format!("{count} · 0–100 %"))
                .font(regular(12.0))
                .color(colors(ui.ctx()).ink_soft),
        );
    });
    ui.add_space(6.0);
    if count == 0 {
        ui.label(t("No processor data available"));
        return;
    }
    let columns = core_columns(ui.available_width()).min(count);
    let width = (ui.available_width() - 8.0 * (columns - 1) as f32) / columns as f32;
    for row in 0..count.div_ceil(columns) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            for index in row * columns..((row + 1) * columns).min(count) {
                let metric = Metric::Core(index);
                let value = at(app, metric);
                let color = if value.is_some_and(|value| value >= 90.0) {
                    theme::colors(ui.ctx()).warning
                } else {
                    colors(ui.ctx()).cpu
                };
                let (rect, response) =
                    ui.allocate_exact_size(vec2(width, 93.0), Sense::click_and_drag());
                let painter = ui.painter_at(rect);
                painter.rect_filled(rect, 6.0, colors(ui.ctx()).raised);
                painter.rect_stroke(
                    rect,
                    6.0,
                    Stroke::new(
                        1.0,
                        if response.hovered() {
                            color
                        } else {
                            with_alpha(color, 90)
                        },
                    ),
                    egui::StrokeKind::Inside,
                );
                painter.text(
                    pos2(rect.left() + 9.0, rect.top() + 7.0),
                    Align2::LEFT_TOP,
                    format!("CPU {:02}", index + 1),
                    semibold(11.5),
                    colors(ui.ctx()).ink,
                );
                painter.text(
                    pos2(rect.right() - 30.0, rect.top() + 7.0),
                    Align2::RIGHT_TOP,
                    metric.text(value),
                    semibold(11.5),
                    color,
                );
                let plot = Rect::from_min_max(
                    pos2(rect.left() + 6.0, rect.top() + 30.0),
                    pos2(rect.right() - 6.0, rect.bottom() - 7.0),
                );
                grid(&painter, plot, color);
                charts::draw_series(
                    &painter,
                    plot,
                    app.data.source_frames(),
                    range,
                    &|frame| metric.value(frame).unwrap_or(f32::NAN),
                    100.0,
                    color,
                );
                cursor(app, &painter, plot, range);
                kit::describe(
                    ui,
                    &response,
                    &tf(
                        "Logical processor {}: {}",
                        &[&(index + 1).to_string(), &metric.text(value)],
                    ),
                );
                let title = format!("CPU {:02}", index + 1);
                if kit::expand_button(ui, rect.shrink(3.0), &title) {
                    Plot::frames(
                        app.data.source_frames(),
                        range,
                        &|frame| metric.value(frame).unwrap_or(f32::NAN),
                        color,
                        metric.unit(),
                        100.0,
                    )
                    .open(ui, &title, app.cursor_ms);
                }
                graph_input(app, &response, plot, range, metric);
            }
        });
        ui.add_space(4.0);
    }
}

pub fn cpu(app: &mut App, ui: &mut egui::Ui) {
    app.page_header(ui, icon::CPU, "CPU");
    ui.add_space(10.0);
    egui::ScrollArea::vertical()
        .id_salt("cpu_dashboard")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let frame = app
                .data
                .index_at(app.cursor_ms)
                .map(|index| app.data.source_frames()[index].clone());
            let detail = frame
                .as_ref()
                .filter(|frame| frame.system.logical_cpus > 0)
                .map_or_else(
                    || t("Processor details unavailable").to_string(),
                    |frame| {
                        tf(
                            "{} logical processors",
                            &[&frame.system.logical_cpus.to_string()],
                        )
                    },
                );
            kit::device_header(
                ui,
                icon::CPU,
                colors(ui.ctx()).cpu,
                &crate::resources::cpu_name(app),
                &detail,
            );
            if let Some(frame) = &frame {
                let s = &frame.system;
                kit::stat_row(
                    ui,
                    &[
                        Stat {
                            label: "Load".into(),
                            value: format!("{} %", crate::i18n::decimal(s.cpu_percent, 1)),
                            color: Some(colors(ui.ctx()).cpu),
                            warning: false,
                        },
                        Stat::new("Clock", crate::i18n::ghz(s.cpu_mhz)),
                        Stat::new("Processes", frame.usage.len().to_string()),
                        Stat::new(
                            "Threads",
                            frame
                                .usage
                                .iter()
                                .map(|(_, usage)| u64::from(usage.threads))
                                .sum::<u64>()
                                .to_string(),
                        ),
                    ],
                );
            }
            ui.add_space(10.0);
            crate::analysis::cpu_entry(app, ui);
            ui.add_space(10.0);
            graph(
                app,
                ui,
                "Total utilization",
                Metric::Cpu,
                colors(ui.ctx()).cpu,
                165.0,
            );
            ui.add_space(14.0);
            core_grid(app, ui);
            ui.add_space(12.0);
            if let Some(frame) = &frame {
                let s = &frame.system;
                kit::stat_row(
                    ui,
                    &[
                        Stat::warn(
                            "Threads waiting",
                            s.ready_threads.to_string(),
                            s.ready_threads > s.logical_cpus,
                        ),
                        Stat::warn(
                            "DPC + IRQ",
                            format!(
                                "{} %",
                                crate::i18n::decimal(s.dpc_percent + s.interrupt_percent, 1)
                            ),
                            s.dpc_percent + s.interrupt_percent >= 15.0,
                        ),
                        Stat::warn(
                            "Performance limit",
                            if s.cpu_limit_percent > 0.0 {
                                format!("{:.0} %", s.cpu_limit_percent)
                            } else {
                                "–".into()
                            },
                            s.cpu_limit_percent > 0.0 && s.cpu_limit_percent < 95.0,
                        ),
                        Stat::new("Process starts", format!("{:.0}/s", s.process_starts_per_s)),
                    ],
                );
                if let Some(sensors) = &s.sensors {
                    ui.add_space(12.0);
                    cpu_sensor_stats(ui, sensors);
                }
            }
            ui.add_space(12.0);
            if sensor_frames(app).next().is_some() {
                graph(
                    app,
                    ui,
                    "CPU temperature",
                    Metric::CpuTemperature,
                    colors(ui.ctx()).heat,
                    130.0,
                );
                ui.add_space(12.0);
            } else if let Some(hint) = sensor_hint(app) {
                ui.label(
                    RichText::new(t(hint))
                        .font(regular(12.0))
                        .color(colors(ui.ctx()).ink_soft),
                );
                ui.add_space(12.0);
            }
            graph(
                app,
                ui,
                "Timer delay",
                Metric::Delay,
                colors(ui.ctx()).ink_soft,
                130.0,
            );
            ui.add_space(12.0);
            crate::resources::cpu_consumers(app, ui);
        });
}

/// CPU heat threshold. AMD and Intel CPUs typically throttle between 95 and 100 °C.
const HOT_CPU_C: f32 = 90.0;

fn cpu_sensor_stats(ui: &mut egui::Ui, sensors: &mon_model::SensorMetric) {
    let mut stats = Vec::new();
    if let Some(cpu_c) = sensors.cpu_c {
        stats.push(Stat::warn(
            "Temperature",
            format!("{cpu_c:.0} °C"),
            cpu_c >= HOT_CPU_C,
        ));
    }
    if !sensors.ccd_c.is_empty() {
        let text: Vec<String> = sensors.ccd_c.iter().map(|c| format!("{c:.0}")).collect();
        stats.push(Stat::warn(
            "CCDs",
            format!("{} °C", text.join(" / ")),
            sensors.ccd_c.iter().any(|c| *c >= HOT_CPU_C),
        ));
    }
    if let Some(power) = sensors.cpu_power_w {
        stats.push(Stat::new("Package power", format!("{power:.0} W")));
    }
    if let Some(fan) = sensors.fans.iter().find(|fan| fan.name == "CPU Fan") {
        stats.push(Stat::new("CPU fan", format!("{:.0} rpm", fan.rpm)));
    }
    if !stats.is_empty() {
        kit::stat_row(ui, &stats);
    }
}

/// Base device selection on the visible history across frames, independent of the cursor.
fn sensor_frames(app: &App) -> impl Iterator<Item = &mon_model::SensorMetric> {
    let range = app.range();
    app.data
        .source_frames()
        .iter()
        .filter(move |frame| frame.time_ms >= range.from_ms && frame.time_ms <= range.to_ms)
        .filter_map(|frame| frame.system.sensors.as_ref())
}

fn sensor_history(app: &App) -> (bool, Vec<String>) {
    let mut present = false;
    let mut names = std::collections::BTreeSet::new();
    for sensors in sensor_frames(app) {
        present = true;
        names.extend(sensors.fans.iter().map(|fan| fan.name.as_str()));
    }
    (present, names.into_iter().map(str::to_owned).collect())
}

pub fn sensors(app: &mut App, ui: &mut egui::Ui) {
    app.page_header(ui, icon::BOLT, "Sensors");
    ui.add_space(8.0);
    ui.label(
        RichText::new(t("Available sensors · missing readings leave gaps"))
            .font(regular(12.0))
            .color(colors(ui.ctx()).ink_soft),
    );
    ui.add_space(12.0);
    egui::ScrollArea::vertical().id_salt("sensor_graphs").show(ui, |ui| {
        let (has_board, fan_names) = sensor_history(app);
        let mut metrics: Vec<(&str, Metric<'_>, Color32)> = Vec::new();
        if has_board {
            metrics.extend([
                ("CPU temperature", Metric::CpuTemperature, colors(ui.ctx()).heat),
                ("CPU power", Metric::CpuPower, colors(ui.ctx()).disk),
                ("Mainboard temperature", Metric::BoardTemperature, colors(ui.ctx()).network),
            ]);
            for name in &fan_names {
                metrics.push((name, Metric::BoardFan(name), colors(ui.ctx()).cpu));
            }
        }
        metrics.extend([
            (
                "GPU temperature",
                Metric::Temperature(GpuIndex::Main),
                colors(ui.ctx()).heat,
            ),
            ("GPU fan", Metric::Fan(GpuIndex::Main), colors(ui.ctx()).cpu),
            ("GPU power", Metric::Power(GpuIndex::Main), colors(ui.ctx()).disk),
            ("Thermal zone", Metric::Thermal, colors(ui.ctx()).network),
        ]);
        let count = if ui.available_width() >= 740.0 { 2 } else { 1 };
        for row in metrics.chunks(count) {
            ui.columns(count, |columns| {
                for (column, (title, metric, color)) in columns.iter_mut().zip(row) {
                    graph(app, column, title, *metric, *color, 205.0);
                }
            });
            ui.add_space(12.0);
        }
        if !has_board {
            ui.label(RichText::new(t("Thermal zone is not a CPU package temperature. CPU and motherboard sensors require the optional sensor provider.")).color(colors(ui.ctx()).ink_soft));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sensor_frame(time_ms: u64, fans: &[(&str, f32)]) -> Frame {
        Frame {
            time_ms,
            system: mon_model::SystemMetric {
                sensors: Some(mon_model::SensorMetric {
                    cpu_c: Some(55.0),
                    fans: fans
                        .iter()
                        .map(|(name, rpm)| mon_model::FanMetric {
                            name: (*name).into(),
                            rpm: *rpm,
                            ..Default::default()
                        })
                        .collect(),
                    ..Default::default()
                }),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    /// Keep readings separate. The GPU with the most dedicated memory is primary even if integrated
    /// graphics appear first as GPU 0.
    #[test]
    fn each_gpu_keeps_its_own_values_and_the_main_card_is_the_dedicated_one() {
        let integrated = mon_model::GpuMetric {
            utilization_percent: Some(4.0),
            temperature_c: None,
            memory_total_bytes: Some(512 << 20),
            ..Default::default()
        };
        let dedicated = mon_model::GpuMetric {
            utilization_percent: Some(80.0),
            temperature_c: Some(70.0),
            memory_total_bytes: Some(16 << 30),
            ..Default::default()
        };
        let frame = Frame {
            system: mon_model::SystemMetric {
                gpus: vec![integrated, dedicated],
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(Metric::Gpu(GpuIndex::At(0)).value(&frame), Some(4.0));
        assert_eq!(Metric::Gpu(GpuIndex::At(1)).value(&frame), Some(80.0));
        assert_eq!(Metric::Temperature(GpuIndex::At(0)).value(&frame), None);
        assert_eq!(
            Metric::Temperature(GpuIndex::Main).value(&frame),
            Some(70.0)
        );
        assert_eq!(Metric::Gpu(GpuIndex::At(2)).value(&frame), None);
        assert_eq!(frame.system.main_gpu_index(), Some(1));
        // A legacy recording with only the primary GPU has no adapter index.
        let older = Frame {
            system: mon_model::SystemMetric {
                gpus: vec![dedicated],
                gpu_main_only: true,
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(Metric::Gpu(GpuIndex::At(0)).value(&older), None);
        assert_eq!(Metric::Gpu(GpuIndex::Main).value(&older), Some(80.0));
    }

    #[test]
    fn fan_history_follows_the_name_across_reordering_and_missing_readings() {
        let cpu = Metric::BoardFan("CPU Fan");
        let pump = Metric::BoardFan("AIO Pump");
        let frames = [
            sensor_frame(1000, &[("CPU Fan", 1200.0), ("AIO Pump", 2800.0)]),
            sensor_frame(2000, &[("AIO Pump", 2900.0), ("CPU Fan", 1300.0)]),
            sensor_frame(3000, &[("AIO Pump", 3000.0)]),
            Frame {
                time_ms: 4000,
                ..Default::default()
            },
            sensor_frame(5000, &[("CPU Fan", 0.0), ("AIO Pump", 2800.0)]),
        ];
        assert_eq!(
            frames.iter().map(|f| cpu.value(f)).collect::<Vec<_>>(),
            vec![Some(1200.0), Some(1300.0), None, None, Some(0.0)]
        );
        assert_eq!(
            frames.iter().map(|f| pump.value(f)).collect::<Vec<_>>(),
            vec![Some(2800.0), Some(2900.0), Some(3000.0), None, Some(2800.0)]
        );
    }

    #[test]
    fn sensor_cards_remain_visible_when_the_selected_frame_has_no_sensors() {
        let mut app = App::for_test();
        app.range_seconds = 60;
        app.data.frames = vec![
            sensor_frame(1_000, &[("Expired fan", 800.0)]),
            sensor_frame(80_000, &[("Case fan", 900.0)]),
            Frame {
                time_ms: 90_000,
                ..Default::default()
            },
            sensor_frame(100_000, &[("CPU Fan", 1200.0)]),
        ];
        app.cursor_ms = Some(90_000);
        assert_eq!(
            sensor_history(&app),
            (true, vec!["CPU Fan".into(), "Case fan".into()])
        );
        assert_eq!(at(&app, Metric::BoardFan("Case fan")), None);
        assert_eq!(at(&app, Metric::CpuTemperature), None);

        // The rendered page must still show the failed fan.
        let context = egui::Context::default();
        theme::install(&context);
        let mut output = context.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1200.0, 1600.0))),
                ..Default::default()
            },
            |ui| sensors(&mut app, ui),
        );
        output.textures_delta.clear();
        assert!(output.shapes.iter().any(|shape| matches!(&shape.shape,
            egui::Shape::Text(text) if text.galley.job.text == "Case fan")));

        // A paused view must exclude sensors that appeared later.
        app.frozen_end_ms = Some(90_000);
        assert_eq!(sensor_history(&app), (true, vec!["Case fan".into()]));
        app.frozen_end_ms = Some(200_000);
        assert_eq!(sensor_history(&app), (false, Vec::new()));
    }

    fn recorded_app() -> App {
        let mut app = App::for_test();
        app.data.frames = [(100_000, vec![10.0, 80.0]), (160_000, vec![90.0, 20.0])]
            .into_iter()
            .map(|(time_ms, cpu_cores)| Frame {
                time_ms,
                system: mon_model::SystemMetric {
                    cpu_cores,
                    logical_cpus: 2,
                    ..Default::default()
                },
                ..Default::default()
            })
            .collect();
        app
    }

    #[test]
    fn processor_cards_follow_the_selected_recorded_time() {
        let mut app = recorded_app();
        assert_eq!(at(&app, Metric::Core(0)), Some(90.0));
        app.cursor_ms = Some(100_000);
        assert_eq!(at(&app, Metric::Core(0)), Some(10.0));
        assert_eq!(at(&app, Metric::Core(1)), Some(80.0));
        assert_eq!(at(&app, Metric::Core(2)), None);
        assert_eq!(at(&app, Metric::Fan(GpuIndex::Main)), None);
        assert_eq!(at(&app, Metric::Power(GpuIndex::Main)), None);
    }

    #[test]
    fn clicking_a_logical_processor_selects_a_time_for_the_whole_app() {
        let mut app = recorded_app();
        let context = egui::Context::default();
        theme::install(&context);
        let position = pos2(100.0, 70.0);
        for events in [
            Vec::new(),
            vec![egui::Event::PointerMoved(position)],
            vec![egui::Event::PointerButton {
                pos: position,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }],
            vec![egui::Event::PointerButton {
                pos: position,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
        ] {
            let mut output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 300.0))),
                    events,
                    ..Default::default()
                },
                |ui| core_grid(&mut app, ui),
            );
            output.textures_delta.clear();
        }
        let selected = app.cursor_ms.expect("Zeitpunkt nach Klick in CPU-Karte");
        assert!((100_000..160_000).contains(&selected));
        assert_eq!(at(&app, Metric::Core(0)), Some(10.0));
    }

    #[test]
    fn device_picker_targets_actual_drives_and_distinguishes_missing_sensors() {
        let mut app = recorded_app();
        app.data.frames.last_mut().unwrap().system.disks = vec![
            mon_model::DiskMetric {
                label: "D".to_string(),
                busy_percent: 25.0,
                ..Default::default()
            },
            mon_model::DiskMetric {
                label: "nvme0n1".to_string(),
                busy_percent: 7.0,
                ..Default::default()
            },
        ];
        let list = devices(&app, &egui::Context::default());
        let sensors = list.iter().find(|item| item.page == Page::Sensors).unwrap();
        assert_eq!(sensors.chart_title(), t("GPU temperature"));
        let drive = list
            .iter()
            .find(|device| device.drive.as_deref() == Some("D"))
            .unwrap();
        assert!(drive.title.contains("D:"), "{}", drive.title);
        choose(&mut app, drive);
        assert_eq!(app.page, Page::Disks);
        assert_eq!(app.drive.as_deref(), Some("D"));
        assert!(selected(&app, drive));
        assert_eq!(at(&app, drive.metric), Some(25.0));
        let device = list
            .iter()
            .find(|device| device.drive.as_deref() == Some("nvme0n1"))
            .unwrap();
        assert!(device.title.contains("nvme0n1") && !device.title.contains("nvme0n1:"));
        assert_eq!(at(&app, device.metric), Some(7.0));
        assert!(
            !list
                .iter()
                .any(|device| device.drive.as_deref() == Some("C"))
        );
    }
}
