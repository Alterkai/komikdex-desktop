//! Remembering where the window was.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub const DEFAULT_SIZE: (f32, f32) = (1080.0, 720.0);
/// Also in `ui/app.slint`. Low enough for a full HD screen at 200 percent.
pub const MIN_SIZE: (f32, f32) = (860.0, 460.0);
/// What the taskbar takes from the height of a screen.
const TASKBAR: f32 = 48.0;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Geometry {
    /// Logical size of the unmaximised window.
    pub width: f32,
    pub height: f32,
    /// Physical position of its top left corner.
    pub x: i32,
    pub y: i32,
    pub maximized: bool,
}

impl Geometry {
    /// Reads saved text; anything unusable gives `None` and the defaults apply.
    pub fn parse(text: &str) -> Option<Self> {
        let mut geometry: Self = serde_json::from_str(text).ok()?;
        if !(geometry.width.is_finite() && geometry.height.is_finite()) {
            return None;
        }
        geometry.width = geometry.width.clamp(MIN_SIZE.0, 8000.0);
        geometry.height = geometry.height.clamp(MIN_SIZE.1, 8000.0);
        Some(geometry)
    }

    /// Whether enough of the title bar is on one of the screens (x, y, width, height).
    pub fn visible_on(&self, screens: &[(i32, i32, u32, u32)]) -> bool {
        screens.iter().any(|&(x, y, width, height)| {
            self.x + 100 > x
                && self.x < x + width as i32 - 100
                && self.y >= y - 10
                && self.y < y + height as i32 - 50
        })
    }
}

/// A window on a screen, in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placed {
    /// Its top left corner.
    pub at: (i32, i32),
    /// With the title bar and borders.
    pub outer: (u32, u32),
    pub inner: (u32, u32),
}

impl Placed {
    /// Made small enough for the screen (x, y, width, height) and moved onto it, so
    /// that the buttons at the bottom can be reached.
    pub fn fitted(self, (x, y, width, height): (i32, i32, u32, u32), scale: f32) -> Self {
        let taskbar = (TASKBAR * scale) as u32;
        let fit = |outer: u32, inner: u32, room: u32, least: f32| {
            let over = outer.saturating_sub(room);
            let least = ((least * scale).ceil() as u32).min(inner);
            let less = over.min(inner - least);
            (outer - less, inner - less)
        };
        let (wide, inner_wide) = fit(self.outer.0, self.inner.0, width, MIN_SIZE.0);
        let room = height.saturating_sub(taskbar);
        let (high, inner_high) = fit(self.outer.1, self.inner.1, room, MIN_SIZE.1);
        let within = |at: i32, from: i32, size: u32, room: u32| {
            at.min(from + room as i32 - size as i32).max(from)
        };
        // Borders reach past the edge of the screen, and a window may be meant to
        // stand partly beside it: only the height matters, unless it was too wide.
        let left = match self.outer.0 > width {
            true => within(self.at.0, x, wide, width),
            false => self.at.0,
        };
        Self {
            at: (left, within(self.at.1, y, high, room)),
            outer: (wide, high),
            inner: (inner_wide, inner_high),
        }
    }
}

/// Where the window keeps what it remembers.
pub fn folder() -> Option<PathBuf> {
    let base = if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
    };
    Some(base?.join("KomikDex Desktop"))
}

fn file() -> Option<PathBuf> {
    Some(folder()?.join("window.json"))
}

pub fn load() -> Option<Geometry> {
    Geometry::parse(&std::fs::read_to_string(file()?).ok()?)
}

/// Losing the window position is not worth telling anyone about.
pub fn save(geometry: Geometry) {
    let Some(file) = file() else { return };
    let Ok(text) = serde_json::to_string(&geometry) else {
        return;
    };
    if let Some(folder) = file.parent() {
        let _ = std::fs::create_dir_all(folder);
    }
    let _ = std::fs::write(file, text);
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAVED: Geometry = Geometry {
        width: 1200.0,
        height: 800.0,
        x: 40,
        y: 60,
        maximized: false,
    };

    #[test]
    fn saved_text_reads_back() {
        let text = serde_json::to_string(&SAVED).unwrap();
        assert_eq!(Geometry::parse(&text), Some(SAVED));
        assert_eq!(Geometry::parse("not json"), None);
    }

    #[test]
    fn a_tiny_saved_size_is_raised_to_the_minimum() {
        let small = Geometry {
            width: 10.0,
            height: 10.0,
            ..SAVED
        };
        let read = Geometry::parse(&serde_json::to_string(&small).unwrap()).unwrap();
        assert_eq!((read.width, read.height), MIN_SIZE);
    }

    #[test]
    fn a_window_fits_on_the_screen_it_is_on() {
        let placed = |at, inner: (u32, u32)| Placed {
            at,
            outer: (inner.0 + 16, inner.1 + 39),
            inner,
        };
        // Enough room: left alone, also partly beside the screen.
        let full_hd = (0, 0, 1920, 1080);
        let fine = placed((-300, 100), (1080, 720));
        assert_eq!(fine.fitted(full_hd, 1.0), fine);
        // Too low only for where it is.
        let low = placed((100, 400), (1080, 720)).fitted(full_hd, 1.0);
        assert_eq!((low.at, low.inner), ((100, 273), (1080, 720)));
        // The usual cheap laptop.
        let laptop = placed((50, 50), (1080, 720)).fitted((0, 0, 1366, 768), 1.0);
        assert_eq!((laptop.at, laptop.outer.1), ((50, 0), 720));
        assert_eq!(laptop.inner, (1080, 681));
        // Full HD at 200 percent, on a second screen.
        let small = placed((2000, 90), (2160, 1440)).fitted((1920, 0, 1920, 1080), 2.0);
        assert_eq!(small.at, (1920, 0));
        assert_eq!(small.inner, (1904, 945));
        // Never below what the window needs.
        let tiny = placed((0, 0), (1080, 720)).fitted((0, 0, 640, 480), 1.0);
        assert_eq!(tiny.inner, (860, 460));
    }

    #[test]
    fn a_window_on_a_screen_that_is_gone_is_not_restored_there() {
        let screen = [(0, 0, 1920, 1080)];
        assert!(SAVED.visible_on(&screen));
        assert!(!Geometry { x: 2500, ..SAVED }.visible_on(&screen));
        assert!(!Geometry { y: -400, ..SAVED }.visible_on(&screen));
    }
}
