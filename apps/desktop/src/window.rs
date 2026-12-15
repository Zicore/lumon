//! Restore the last window placement while keeping the window on screen.

use std::path::PathBuf;

use mon_collect::data_dir;

const DEFAULT_SIZE: [f32; 2] = [1400.0, 900.0];
pub const MIN_SIZE: [f32; 2] = [1000.0, 620.0];
/// Leave room for the taskbar and window frame when fitting an oversized window.
const SCREEN_MARGIN: [f32; 2] = [40.0, 90.0];
/// Minimum visible title bar width needed to drag the window.
const MIN_VISIBLE: f32 = 80.0;

/// Saved window placement.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Saved {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub maximized: bool,
}

/// Screen bounds across all monitors.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Screen {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// Initial window placement.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    pub size: [f32; 2],
    pub position: Option<[f32; 2]>,
    pub maximized: bool,
}

fn fit(size: [f32; 2], screen: Screen) -> [f32; 2] {
    [
        size[0]
            .min(screen.width - SCREEN_MARGIN[0])
            .max(MIN_SIZE[0]),
        size[1]
            .min(screen.height - SCREEN_MARGIN[1])
            .max(MIN_SIZE[1]),
    ]
}

/// Let Windows choose a position if a disconnected monitor left the previous one out of reach.
pub fn placement(saved: Option<Saved>, screen: Screen) -> Placement {
    let Some(saved) = saved else {
        return Placement {
            size: fit(DEFAULT_SIZE, screen),
            position: None,
            maximized: false,
        };
    };
    let size = fit([saved.width, saved.height], screen);
    let reachable = saved.x + size[0] >= screen.x + MIN_VISIBLE
        && saved.x <= screen.x + screen.width - MIN_VISIBLE
        && saved.y >= screen.y
        && saved.y <= screen.y + screen.height - MIN_VISIBLE;
    Placement {
        size,
        position: reachable.then_some([saved.x, saved.y]),
        maximized: saved.maximized,
    }
}

fn path() -> PathBuf {
    data_dir().join("window.txt")
}

fn parse(text: &str) -> Option<Saved> {
    let mut parts = text.split_whitespace();
    let mut number = || parts.next()?.parse::<f32>().ok().filter(|v| v.is_finite());
    let (x, y, width, height) = (number()?, number()?, number()?, number()?);
    let maximized = number()? != 0.0;
    Some(Saved {
        x,
        y,
        width,
        height,
        maximized,
    })
}

pub fn load() -> Option<Saved> {
    parse(&std::fs::read_to_string(path()).ok()?)
}

pub fn save(saved: Saved) {
    let text = format!(
        "{} {} {} {} {}",
        saved.x,
        saved.y,
        saved.width,
        saved.height,
        u8::from(saved.maximized)
    );
    let _ = std::fs::write(path(), text);
}

#[cfg(test)]
mod tests {
    use super::{MIN_SIZE, Saved, Screen, parse, placement};

    const LAPTOP: Screen = Screen {
        x: 0.0,
        y: 0.0,
        width: 1366.0,
        height: 768.0,
    };
    const DESKTOP: Screen = Screen {
        x: 0.0,
        y: 0.0,
        width: 2560.0,
        height: 1440.0,
    };

    #[test]
    fn first_start_fits_a_small_screen() {
        let result = placement(None, LAPTOP);
        assert_eq!(result.size, [1326.0, 678.0]);
        assert!(result.size[1] >= MIN_SIZE[1]);
        assert_eq!(result.position, None);
    }

    #[test]
    fn restores_the_last_place() {
        let saved = Saved {
            x: 100.0,
            y: 50.0,
            width: 1600.0,
            height: 1000.0,
            maximized: true,
        };
        let result = placement(Some(saved), DESKTOP);
        assert_eq!(result.size, [1600.0, 1000.0]);
        assert_eq!(result.position, Some([100.0, 50.0]));
        assert!(result.maximized);
    }

    #[test]
    fn ignores_a_place_on_a_monitor_that_is_gone() {
        let saved = Saved {
            x: 3000.0,
            y: 100.0,
            width: 1400.0,
            height: 900.0,
            maximized: false,
        };
        assert_eq!(placement(Some(saved), DESKTOP).position, None);
    }

    #[test]
    fn broken_file_counts_as_no_file() {
        assert_eq!(parse("kaputt"), None);
        assert_eq!(parse("1 2 3"), None);
        assert_eq!(parse("1 2 NaN 4 0"), None);
        assert!(parse("1 2 3 4 1").is_some_and(|saved| saved.maximized));
    }
}
