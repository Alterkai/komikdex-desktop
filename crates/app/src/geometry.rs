//! Remembering where the window was.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub const DEFAULT_SIZE: (f32, f32) = (1080.0, 720.0);
pub const MIN_SIZE: (f32, f32) = (860.0, 560.0);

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

fn file() -> Option<PathBuf> {
    let base = if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
    };
    Some(base?.join("KomikDex Desktop").join("window.json"))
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
    fn a_window_on_a_screen_that_is_gone_is_not_restored_there() {
        let screen = [(0, 0, 1920, 1080)];
        assert!(SAVED.visible_on(&screen));
        assert!(!Geometry { x: 2500, ..SAVED }.visible_on(&screen));
        assert!(!Geometry { y: -400, ..SAVED }.visible_on(&screen));
    }
}
