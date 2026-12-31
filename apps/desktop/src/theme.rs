//! Colors, fonts and formatting.

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Stroke, vec2,
};

/// Semantic colors for standard widgets and custom drawing.
#[derive(Clone, Copy)]
pub struct Colors {
    pub surface: Color32,
    pub raised: Color32,
    pub raised_more: Color32,
    pub sunken: Color32,
    pub line: Color32,
    pub ink: Color32,
    pub ink_soft: Color32,
    pub ink_faint: Color32,
    pub accent: Color32,
    pub cpu: Color32,
    pub disk: Color32,
    pub heat: Color32,
    pub memory: Color32,
    pub network: Color32,
    pub critical: Color32,
    pub warning: Color32,
    pub good: Color32,
}

const DARK: Colors = Colors {
    surface: Color32::from_rgb(0x1B, 0x21, 0x2C),
    raised: Color32::from_rgb(0x22, 0x29, 0x36),
    raised_more: Color32::from_rgb(0x2A, 0x32, 0x41),
    sunken: Color32::from_rgb(0x16, 0x1B, 0x24),
    line: Color32::from_rgb(0x33, 0x3C, 0x4B),
    ink: Color32::from_rgb(0xE8, 0xEC, 0xF2),
    ink_soft: Color32::from_rgb(0xA6, 0xB0, 0xBF),
    ink_faint: Color32::from_rgb(0x7C, 0x87, 0x98),
    accent: Color32::from_rgb(0x4F, 0xB8, 0xA8),
    cpu: Color32::from_rgb(0x27, 0xA3, 0x92),
    disk: Color32::from_rgb(0xB9, 0x86, 0x2A),
    heat: Color32::from_rgb(0xBF, 0x5F, 0xA3),
    memory: Color32::from_rgb(0x5A, 0x8F, 0xD8),
    network: Color32::from_rgb(0x8A, 0x7B, 0xD8),
    critical: Color32::from_rgb(0xE0, 0x5B, 0x55),
    warning: Color32::from_rgb(0xE3, 0xA5, 0x3C),
    good: Color32::from_rgb(0x4F, 0xB8, 0x7A),
};
const LIGHT: Colors = Colors {
    surface: Color32::from_rgb(0xf4, 0xf6, 0xf8),
    raised: Color32::from_rgb(0xff, 0xff, 0xff),
    raised_more: Color32::from_rgb(0xe5, 0xeb, 0xf1),
    sunken: Color32::from_rgb(0xea, 0xf0, 0xf5),
    line: Color32::from_rgb(0xc4, 0xce, 0xd9),
    ink: Color32::from_rgb(0x20, 0x2b, 0x39),
    ink_soft: Color32::from_rgb(0x45, 0x55, 0x69),
    ink_faint: Color32::from_rgb(0x5c, 0x6b, 0x7d),
    // Keep the color saturated but dark enough for text on every light surface (tested below).
    accent: Color32::from_rgb(0x0f, 0x76, 0x6e),
    cpu: Color32::from_rgb(0x0f, 0x76, 0x6e),
    disk: Color32::from_rgb(0xc2, 0x41, 0x0c),
    heat: Color32::from_rgb(0xbe, 0x18, 0x5d),
    memory: Color32::from_rgb(0x1d, 0x4e, 0xd8),
    network: Color32::from_rgb(0x6d, 0x28, 0xd9),
    critical: Color32::from_rgb(0xb9, 0x1c, 0x1c),
    warning: Color32::from_rgb(0x91, 0x60, 0x00),
    good: Color32::from_rgb(0x23, 0x75, 0x40),
};

pub fn colors(context: &egui::Context) -> &'static Colors {
    if context.theme() == egui::Theme::Light {
        &LIGHT
    } else {
        &DARK
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Appearance {
    #[default]
    Dark,
    Light,
    System,
}

impl Appearance {
    pub const ALL: [Self; 3] = [Self::Dark, Self::Light, Self::System];

    pub fn label(self) -> &'static str {
        match self {
            Self::Dark => "Dark",
            Self::Light => "Light",
            Self::System => "System",
        }
    }

    fn encode(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
            Self::System => "system",
        }
    }

    fn decode(text: &str) -> Option<Self> {
        match text.trim() {
            "dark" => Some(Self::Dark),
            "light" => Some(Self::Light),
            "system" => Some(Self::System),
            _ => None,
        }
    }

    fn preference(self) -> egui::ThemePreference {
        match self {
            Self::Dark => egui::ThemePreference::Dark,
            Self::Light => egui::ThemePreference::Light,
            Self::System => egui::ThemePreference::System,
        }
    }
}

fn appearance_id() -> egui::Id {
    egui::Id::unique("appearance-preference")
}

pub fn appearance(context: &egui::Context) -> Appearance {
    context
        .data_mut(|data| data.get_temp(appearance_id()))
        .unwrap_or_default()
}

pub fn choose(context: &egui::Context, value: Appearance, persist: bool) -> std::io::Result<()> {
    context.data_mut(|data| data.insert_temp(appearance_id(), value));
    context.set_theme(value.preference());
    context.request_repaint();
    if persist {
        let directory = mon_collect::data_dir();
        std::fs::create_dir_all(&directory)?;
        std::fs::write(directory.join("appearance.txt"), value.encode())?;
    }
    Ok(())
}

/// For test screenshots, use `--theme light`, `--theme dark` or `--theme system` without saving the
/// choice.
pub fn load(context: &egui::Context, automated: bool) {
    let args: Vec<String> = std::env::args().collect();
    let explicit = args
        .windows(2)
        .find(|pair| pair[0] == "--theme")
        .and_then(|pair| Appearance::decode(&pair[1]));
    let saved = if automated {
        None
    } else {
        std::fs::read_to_string(mon_collect::data_dir().join("appearance.txt"))
            .ok()
            .and_then(|text| Appearance::decode(&text))
    };
    let _ = choose(context, explicit.or(saved).unwrap_or_default(), false);
}

#[cfg(windows)]
pub mod icon {
    pub const HOME: &str = "\u{EC4A}";
    pub const SETTINGS: &str = "\u{E713}";
    pub const LIST: &str = "\u{E8FD}";
    pub const CPU: &str = "\u{E950}";
    pub const MEMORY: &str = "\u{E964}";
    pub const DISK: &str = "\u{EDA2}";
    pub const GPU: &str = "\u{E7F4}";
    pub const NETWORK: &str = "\u{E968}";
    pub const STORAGE: &str = "\u{E8A9}";
    pub const HISTORY: &str = "\u{E81C}";
    pub const WARNING: &str = "\u{E7BA}";
    pub const CHECK: &str = "\u{E73E}";
    pub const LOCK: &str = "\u{E72E}";
    pub const PAUSE: &str = "\u{E769}";
    pub const PLAY: &str = "\u{E768}";
    pub const SEARCH: &str = "\u{E721}";
    pub const EXPANDED: &str = "\u{E70D}";
    pub const CHEVRON_UP: &str = "\u{E70E}";
    pub const COLLAPSED: &str = "\u{E76C}";
    pub const STOP: &str = "\u{E71A}";
    pub const CLOSE: &str = "\u{E711}";
    pub const BACK: &str = "\u{E72B}";
    pub const UP: &str = "\u{E74A}";
    pub const DOWN: &str = "\u{E74B}";
    pub const THROTTLE: &str = "\u{E9E9}";
    pub const REFRESH: &str = "\u{E72C}";
    pub const INFO: &str = "\u{E946}";
    pub const BOLT: &str = "\u{E945}";
    pub const DROP: &str = "\u{EB42}";
    pub const FOLDER: &str = "\u{F12B}";
    pub const FILE: &str = "\u{E7C3}";
    pub const PROCESS: &str = "\u{E9F5}";
    pub const COPY: &str = "\u{E8C8}";
    pub const COMPUTER: &str = "\u{E977}";
    pub const AUTOSTART: &str = "\u{E7E8}";
    pub const TESTS: &str = "\u{E9D5}";
    pub const RENDER: &str = "\u{E8B2}";
    pub const BUILD: &str = "\u{EC7A}";
    pub const CHECKS: &str = "\u{EBE8}";
    pub const SERVER: &str = "\u{E8F9}";
    pub const INSTALL: &str = "\u{E896}";
    pub const SUBAGENT: &str = "\u{E716}";
    pub const BRANCH: &str = "\u{F003}";
    pub const SCRIPT: &str = "\u{E943}";
    pub const CONSOLE: &str = "\u{E756}";
    pub const CLOCK: &str = "\u{E916}";
    pub const APPS: &str = "\u{ECAA}";
    pub const UNKNOWN: &str = "\u{E9CE}";
    pub const SLEEP: &str = "\u{E708}";
    pub const MESSAGE: &str = "\u{E8BD}";
}

/// Use Unicode symbols from egui's bundled fonts on Linux. Segoe MDL2 is unavailable there and
/// cannot be redistributed.
#[cfg(not(windows))]
pub mod icon {
    pub const HOME: &str = "🏠";
    pub const SETTINGS: &str = "⚙";
    pub const LIST: &str = "☰";
    pub const CPU: &str = "▦";
    pub const MEMORY: &str = "🗄";
    pub const DISK: &str = "🖴";
    pub const GPU: &str = "🖵";
    pub const NETWORK: &str = "🖧";
    pub const STORAGE: &str = "💾";
    pub const HISTORY: &str = "🕓";
    pub const WARNING: &str = "⚠";
    pub const CHECK: &str = "✔";
    pub const LOCK: &str = "🔒";
    pub const PAUSE: &str = "⏸";
    pub const PLAY: &str = "▶";
    pub const SEARCH: &str = "🔍";
    pub const EXPANDED: &str = "⏷";
    pub const CHEVRON_UP: &str = "⏶";
    pub const COLLAPSED: &str = "⏵";
    pub const STOP: &str = "⏹";
    pub const CLOSE: &str = "✖";
    pub const BACK: &str = "⬅";
    pub const UP: &str = "⬆";
    pub const DOWN: &str = "⬇";
    pub const THROTTLE: &str = "🐢";
    pub const REFRESH: &str = "🔄";
    pub const INFO: &str = "ℹ";
    pub const BOLT: &str = "⚡";
    pub const DROP: &str = "💧";
    pub const FOLDER: &str = "📁";
    pub const FILE: &str = "🗋";
    pub const PROCESS: &str = "▣";
    pub const COPY: &str = "📋";
    pub const COMPUTER: &str = "🖥";
    pub const AUTOSTART: &str = "🚀";
    pub const TESTS: &str = "☑";
    pub const RENDER: &str = "🎬";
    pub const BUILD: &str = "🔨";
    pub const CHECKS: &str = "🐛";
    pub const SERVER: &str = "🌐";
    pub const INSTALL: &str = "📥";
    pub const SUBAGENT: &str = "👥";
    pub const BRANCH: &str = "🔀";
    pub const SCRIPT: &str = "📜";
    pub const CONSOLE: &str = "💻";
    pub const CLOCK: &str = "⏳";
    pub const APPS: &str = "🗖";
    pub const UNKNOWN: &str = "❓";
    pub const SLEEP: &str = "💤";
    pub const MESSAGE: &str = "💬";
}

/// Fonts by role for regular text, semibold text and icons.
#[cfg(windows)]
const SYSTEM_FONTS: &[(&str, &[&str])] = &[
    ("segoe", &[r"C:\Windows\Fonts\segoeui.ttf"]),
    ("segoe-semibold", &[r"C:\Windows\Fonts\seguisb.ttf"]),
    ("icons", &[r"C:\Windows\Fonts\segmdl2.ttf"]),
];

/// Common Linux distribution fonts. Icons come from egui's fonts.
#[cfg(not(windows))]
const SYSTEM_FONTS: &[(&str, &[&str])] = &[
    (
        "segoe",
        &[
            "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
            "/usr/share/fonts/noto/NotoSans-Regular.ttf",
            "/usr/share/fonts/google-noto/NotoSans-Regular.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/TTF/DejaVuSans.ttf",
            "/usr/share/fonts/dejavu-sans-fonts/DejaVuSans.ttf",
            "/usr/share/fonts/truetype/ubuntu/Ubuntu-R.ttf",
        ],
    ),
    (
        "segoe-semibold",
        &[
            "/usr/share/fonts/truetype/noto/NotoSans-SemiBold.ttf",
            "/usr/share/fonts/noto/NotoSans-SemiBold.ttf",
            "/usr/share/fonts/google-noto/NotoSans-SemiBold.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
            "/usr/share/fonts/TTF/DejaVuSans-Bold.ttf",
            "/usr/share/fonts/dejavu-sans-fonts/DejaVuSans-Bold.ttf",
            "/usr/share/fonts/truetype/ubuntu/Ubuntu-M.ttf",
        ],
    ),
];

pub fn install(context: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    // Use the first available system font for each role and fall back to egui's bundled fonts.
    for (name, paths) in SYSTEM_FONTS {
        if let Some(bytes) = paths.iter().find_map(|path| std::fs::read(path).ok()) {
            fonts
                .font_data
                .insert(name.to_string(), FontData::from_owned(bytes).into());
        }
    }
    if fonts.font_data.contains_key("segoe")
        && let Some(family) = fonts.families.get_mut(&FontFamily::Proportional)
    {
        family.insert(0, "segoe".to_string());
    }
    let proportional = fonts.families[&FontFamily::Proportional].clone();
    let mut semibold = proportional.clone();
    if fonts.font_data.contains_key("segoe-semibold") {
        semibold.insert(0, "segoe-semibold".to_string());
    }
    fonts
        .families
        .insert(FontFamily::Name("semibold".into()), semibold);
    let mut icons = proportional;
    if fonts.font_data.contains_key("icons") {
        icons.insert(0, "icons".to_string());
    }
    fonts
        .families
        .insert(FontFamily::Name("icons".into()), icons);
    context.set_fonts(fonts);

    for (theme, palette) in [(egui::Theme::Dark, &DARK), (egui::Theme::Light, &LIGHT)] {
        context.set_visuals_of(theme, theme.default_visuals());
        context.style_mut_of(theme, |style| {
            let visuals = &mut style.visuals;
            visuals.panel_fill = palette.surface;
            visuals.window_fill = palette.raised;
            visuals.window_stroke = Stroke::new(1.0, palette.line);
            visuals.window_corner_radius = CornerRadius::same(6);
            visuals.extreme_bg_color = palette.sunken;
            visuals.override_text_color = Some(palette.ink);
            visuals.selection.bg_fill = with_alpha(palette.accent, 70);
            visuals.selection.stroke = Stroke::new(1.0, palette.accent);
            visuals.widgets.noninteractive.corner_radius = CornerRadius::same(4);
            visuals.widgets.inactive.corner_radius = CornerRadius::same(4);
            visuals.widgets.inactive.weak_bg_fill = palette.raised_more;
            visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, palette.line);
            visuals.widgets.hovered.weak_bg_fill = palette.line;
            visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, palette.ink_faint);
            visuals.widgets.hovered.corner_radius = CornerRadius::same(4);
            visuals.widgets.active.weak_bg_fill = palette.line;
            visuals.widgets.active.corner_radius = CornerRadius::same(4);
            style.spacing.item_spacing = vec2(8.0, 6.0);
            style.spacing.button_padding = vec2(10.0, 5.0);
            // Keep scrollbars visible so users can see more content is available without hovering.
            style.spacing.scroll = egui::style::ScrollStyle {
                bar_width: 8.0,
                dormant_background_opacity: 0.6,
                dormant_handle_opacity: 0.8,
                ..egui::style::ScrollStyle::solid()
            };
        });
    }
    context.set_theme(egui::Theme::Dark);
}

pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("semibold".into()))
}

pub fn regular(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

pub fn icons(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("icons".into()))
}

pub fn with_alpha(color: Color32, alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha)
}

pub fn bytes(value: f64) -> String {
    let text = mon_diagnose::bytes_text(value);
    if crate::i18n::is_german() {
        text.replace('.', ",")
    } else {
        text
    }
}

pub fn rate(value: f32) -> String {
    if value < 1.0 {
        "–".to_string()
    } else {
        format!("{}/s", bytes(f64::from(value)))
    }
}

/// Local time with seconds, for example 14:32:24.
pub fn clock(unix_ms: u64) -> String {
    crate::platform::local_time(unix_ms).map_or_else(
        || "–".to_string(),
        |time| format!("{:02}:{:02}:{:02}", time.hour, time.minute, time.second),
    )
}

/// Time without seconds, for example 14:32.
pub fn clock_short(unix_ms: u64) -> String {
    crate::platform::local_time(unix_ms).map_or_else(
        || "–".to_string(),
        |time| format!("{:02}:{:02}", time.hour, time.minute),
    )
}

/// Label list groups with Today, Yesterday or the date.
pub fn day_label(unix_ms: u64, now_ms: u64) -> String {
    let day =
        |ms: u64| crate::platform::local_time(ms).map(|time| (time.year, time.month, time.day));
    match (
        day(unix_ms),
        day(now_ms),
        day(now_ms.saturating_sub(86_400_000)),
    ) {
        (Some(when), Some(today), _) if when == today => crate::i18n::t("Today").to_string(),
        (Some(when), _, Some(yesterday)) if when == yesterday => {
            crate::i18n::t("Yesterday").to_string()
        }
        (Some((year, month, day)), _, _) => format!("{day:02}.{month:02}.{year}"),
        _ => "–".to_string(),
    }
}

pub fn duration(seconds: u64) -> String {
    if seconds >= 3600 {
        format!("{} h {} min", seconds / 3600, seconds % 3600 / 60)
    } else if seconds >= 60 {
        format!("{} min {} s", seconds / 60, seconds % 60)
    } else {
        format!("{seconds} s")
    }
}

/// Like [`duration`] without the seconds of longer times, for places with little room.
pub fn brief(seconds: u64) -> String {
    if (60..3600).contains(&seconds) {
        format!("{} min", seconds / 60)
    } else {
        duration(seconds)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Require a real glyph for every icon in the app's fonts.
    #[test]
    fn every_icon_has_a_glyph() {
        let ctx = egui::Context::default();
        install(&ctx);
        // The first pass initializes the fonts.
        let mut output = ctx.run_ui(egui::RawInput::default(), |_| {});
        output.textures_delta.clear();
        let icons = [
            icon::HOME,
            icon::SETTINGS,
            icon::LIST,
            icon::CPU,
            icon::MEMORY,
            icon::DISK,
            icon::GPU,
            icon::NETWORK,
            icon::STORAGE,
            icon::HISTORY,
            icon::WARNING,
            icon::CHECK,
            icon::LOCK,
            icon::PAUSE,
            icon::PLAY,
            icon::SEARCH,
            icon::EXPANDED,
            icon::CHEVRON_UP,
            icon::COLLAPSED,
            icon::STOP,
            icon::CLOSE,
            icon::BACK,
            icon::UP,
            icon::DOWN,
            icon::THROTTLE,
            icon::REFRESH,
            icon::INFO,
            icon::BOLT,
            icon::DROP,
            icon::FOLDER,
            icon::FILE,
            icon::PROCESS,
            icon::COPY,
            icon::COMPUTER,
            icon::TESTS,
            icon::RENDER,
            icon::BUILD,
            icon::CHECKS,
            icon::SERVER,
            icon::INSTALL,
            icon::SUBAGENT,
            icon::BRANCH,
            icon::SCRIPT,
            icon::CONSOLE,
            icon::CLOCK,
            icon::APPS,
            icon::UNKNOWN,
            icon::SLEEP,
            icon::MESSAGE,
        ];
        let font = FontId::new(14.0, FontFamily::Name("icons".into()));
        let missing: Vec<&str> = ctx.fonts_mut(|fonts| {
            icons
                .iter()
                .copied()
                .filter(|glyph| !fonts.has_glyphs(&font, glyph))
                .collect()
        });
        // On Windows, Segoe MDL2 is missing only if the font is not installed.
        if cfg!(not(windows)) || std::path::Path::new(r"C:\Windows\Fonts\segmdl2.ttf").exists() {
            assert!(missing.is_empty(), "ohne Zeichen: {missing:?}");
        }
    }

    #[test]
    fn preferences_round_trip_and_system_changes_update_both_palettes() {
        for value in Appearance::ALL {
            assert_eq!(Appearance::decode(value.encode()), Some(value));
        }
        assert_eq!(Appearance::decode("invalid"), None);
        let ctx = egui::Context::default();
        install(&ctx);
        choose(&ctx, Appearance::System, false).unwrap();
        for system in [egui::Theme::Light, egui::Theme::Dark, egui::Theme::Light] {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    system_theme: Some(system),
                    ..Default::default()
                },
                |ui| {
                    assert_eq!(ui.visuals().dark_mode, system == egui::Theme::Dark);
                    assert_eq!(ui.visuals().panel_fill, colors(ui.ctx()).surface);
                    assert_eq!(appearance(ui.ctx()), Appearance::System);
                },
            );
            output.textures_delta.clear();
        }
        choose(&ctx, Appearance::Dark, false).unwrap();
        assert_eq!(ctx.theme(), egui::Theme::Dark);
        choose(&ctx, Appearance::Light, false).unwrap();
        assert_eq!(ctx.theme(), egui::Theme::Light);
    }

    #[test]
    fn light_text_and_semantic_colors_are_readable_on_surfaces() {
        fn luminance(color: Color32) -> f64 {
            let channel = |value: u8| {
                let value = f64::from(value) / 255.0;
                if value <= 0.04045 {
                    value / 12.92
                } else {
                    ((value + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * channel(color.r()) + 0.7152 * channel(color.g()) + 0.0722 * channel(color.b())
        }
        for background in [LIGHT.surface, LIGHT.raised, LIGHT.sunken] {
            for foreground in [
                LIGHT.ink,
                LIGHT.ink_soft,
                LIGHT.ink_faint,
                LIGHT.critical,
                LIGHT.warning,
                LIGHT.good,
                LIGHT.cpu,
                LIGHT.memory,
                LIGHT.disk,
                LIGHT.network,
                LIGHT.heat,
            ] {
                let contrast = (luminance(background) + 0.05) / (luminance(foreground) + 0.05);
                assert!(
                    contrast >= 4.5,
                    "{foreground:?} on {background:?}: {contrast}"
                );
            }
        }
    }
}
