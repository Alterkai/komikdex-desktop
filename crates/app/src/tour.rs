//! Remembering that the tour was seen, so that it starts by itself only once.

use crate::geometry;

const FILE: &str = "tour-seen";

/// Without a place to remember it the tour would come back at every start.
pub fn seen() -> bool {
    geometry::folder().is_none_or(|folder| folder.join(FILE).exists())
}

pub fn remember() {
    let Some(folder) = geometry::folder() else {
        return;
    };
    let _ = std::fs::create_dir_all(&folder);
    let _ = std::fs::write(folder.join(FILE), "");
}
