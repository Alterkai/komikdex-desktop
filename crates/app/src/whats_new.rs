//! What changed, told once after an update. The texts are the release notes.

use crate::{geometry, tour};

const FILE: &str = "seen-version";

/// Newest first, and the version that runs has to be here.
const NOTES: [(&str, &str); 6] = [
    ("1.6.0", include_str!("../../../docs/releases/1.6.0.md")),
    ("1.5.0", include_str!("../../../docs/releases/1.5.0.md")),
    ("1.4.0", include_str!("../../../docs/releases/1.4.0.md")),
    ("1.3.0", include_str!("../../../docs/releases/1.3.0.md")),
    ("1.2.0", include_str!("../../../docs/releases/1.2.0.md")),
    ("1.1.0", include_str!("../../../docs/releases/1.1.0.md")),
];
/// After a long pause the oldest of them are no news worth reading.
const AT_MOST: usize = 3;

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    /// The first one of its version.
    pub version: Option<&'static str>,
    pub title: String,
    pub text: String,
}

fn parse(version: &str) -> Option<[u32; 3]> {
    let mut parts = version.trim().split('.').map(|part| part.parse().ok());
    let parsed = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(parsed)
}

/// The list under "Yang baru": `- **Title.** text`, or only text.
fn entries(version: &'static str, notes: &str) -> Vec<Entry> {
    let mut found: Vec<Entry> = notes
        .lines()
        .skip_while(|line| line.trim() != "## Yang baru")
        .skip(1)
        .take_while(|line| !line.starts_with("## "))
        .filter_map(|line| line.strip_prefix("- "))
        .map(|line| {
            let bold = line.strip_prefix("**").and_then(|l| l.split_once("**"));
            let (title, text) = bold.unwrap_or(("", line));
            Entry {
                version: None,
                title: title.trim_end_matches('.').to_string(),
                text: text.trim().replace("**", "").replace('`', ""),
            }
        })
        .collect();
    if let Some(first) = found.first_mut() {
        first.version = Some(version);
    }
    found
}

/// What came after `seen`, or with the running version when that is unknown.
pub fn since(seen: Option<&str>) -> Vec<Entry> {
    let seen = seen.and_then(parse);
    NOTES
        .iter()
        .take(if seen.is_some() { AT_MOST } else { 1 })
        .filter(|(version, _)| parse(version) > seen)
        .flat_map(|(version, notes)| entries(version, notes))
        .collect()
}

/// What to tell now; nothing on a computer where the app is new.
pub fn due() -> Vec<Entry> {
    let Some(file) = geometry::folder().map(|folder| folder.join(FILE)) else {
        return Vec::new();
    };
    match std::fs::read_to_string(file) {
        Ok(seen) => since(Some(seen.trim()).filter(|seen| parse(seen).is_some())),
        // Versions before 1.6.0 did not write it, but they had the tour.
        Err(_) if tour::seen() => since(None),
        Err(_) => {
            remember();
            Vec::new()
        }
    }
}

pub fn remember() {
    if let Some(folder) = geometry::folder() {
        let _ = std::fs::create_dir_all(&folder);
        let _ = std::fs::write(folder.join(FILE), env!("CARGO_PKG_VERSION"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_running_version_has_its_news() {
        assert_eq!(NOTES[0].0, env!("CARGO_PKG_VERSION"));
        for (version, notes) in NOTES {
            let entries = entries(version, notes);
            assert!(!entries.is_empty(), "{version}");
            assert_eq!(entries[0].version, Some(version));
            assert!(entries.iter().all(|e| !e.text.contains("**")), "{version}");
        }
        assert!(NOTES.is_sorted_by(|a, b| parse(a.0) > parse(b.0)));
    }

    #[test]
    fn only_what_came_after_the_last_version_is_told() {
        let versions = |seen| -> Vec<_> { since(seen).iter().filter_map(|e| e.version).collect() };
        let known: Vec<_> = NOTES.iter().map(|(version, _)| *version).collect();
        assert_eq!(versions(Some(known[1])), known[..1]);
        assert_eq!(versions(Some(known[2])), known[..2]);
        assert_eq!(versions(Some("1.0.0")), known[..AT_MOST]);
        assert!(versions(Some(known[0])).is_empty());
        // Back to an older version.
        assert!(versions(Some("999.0.0")).is_empty());
        assert_eq!(versions(None), known[..1]);
    }

    #[test]
    fn titles_and_texts_are_taken_apart() {
        let read = entries(
            "1.0.0",
            "Halo\n\n## Yang baru\n\n- **Satu.** Klik **Ya**.\n- Dua.\n\n## Lain\n- Tiga",
        );
        let read: Vec<_> = read
            .iter()
            .map(|e| (e.title.as_str(), e.text.as_str()))
            .collect();
        assert_eq!(read, [("Satu", "Klik Ya."), ("", "Dua.")]);
    }
}
