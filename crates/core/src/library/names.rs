//! File and folder names that are safe on Windows.

use std::collections::HashSet;
use std::path::Path;

/// In UTF-16 units, which is what Windows counts.
const MAX: usize = 80;
const UNNAMED: &str = "Tanpa judul";

fn length(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

fn cut(text: &str, max: usize) -> &str {
    let mut used = 0;
    for (at, c) in text.char_indices() {
        used += c.len_utf16();
        if used > max {
            return &text[..at];
        }
    }
    text
}

/// Device names, with or without an extension.
fn is_reserved(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    let numbered = |prefix| {
        stem.strip_prefix(prefix).is_some_and(|rest: &str| {
            matches!(rest.chars().collect::<Vec<_>>()[..], [c] if c.is_ascii_digit() || "¹²³".contains(c))
        })
    };
    ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&stem.as_str())
        || numbered("COM")
        || numbered("LPT")
}

fn trim(name: &str) -> &str {
    // A leading dot or dollar would hide the folder when it is added again.
    name.trim_start_matches([' ', '.', '$'])
        .trim_end_matches([' ', '.'])
}

pub(crate) fn safe(name: &str) -> String {
    let replaced: String = name
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => ' ',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    let spaced = replaced.split_whitespace().collect::<Vec<_>>().join(" ");
    let name = trim(cut(trim(&spaced), MAX));
    match name {
        "" => UNNAMED.into(),
        name if is_reserved(name) => format!("_{}", trim(cut(name, MAX - 1))),
        name => name.into(),
    }
}

/// `name`, or with " (2)" and so on; `taken` holds lowercase names.
pub(crate) fn unique(name: &str, taken: &HashSet<String>) -> String {
    let mut candidate = name.to_string();
    for n in 2.. {
        if !taken.contains(&candidate.to_lowercase()) {
            break;
        }
        candidate = with_suffix(name, &format!(" ({n})"));
    }
    candidate
}

/// `name` with `suffix`, which stays whole when that gets too long.
pub(crate) fn with_suffix(name: &str, suffix: &str) -> String {
    format!("{}{suffix}", trim(cut(name, MAX - length(suffix))))
}

/// The lowercase names already in a folder, whoever made them.
pub(crate) fn taken_in(dir: &Path) -> HashSet<String> {
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|e| e.file_name().to_string_lossy().to_lowercase())
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn chapter(number: f64, group: Option<&str>) -> String {
    let start = format!("Chapter {number}");
    match group {
        Some(group) => {
            // The group is shortened rather than losing the closing bracket.
            let room = MAX.saturating_sub(length(&start) + 3);
            let group = safe(group);
            safe(&format!("{start} [{}]", cut(&group, room).trim_end()))
        }
        None => safe(&start),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_safe_on_windows() {
        let long = "a".repeat(200);
        let wide = "😀".repeat(60);
        for (given, wanted) in [
            ("Judul Manga", "Judul Manga"),
            ("Re:Zero / Part?", "Re Zero Part"),
            ("a<b>c\"d\\e|f*g", "a b c d e f g"),
            ("  spasi \t ganda\n", "spasi ganda"),
            ("Titik di akhir... ", "Titik di akhir"),
            ("...tersembunyi", "tersembunyi"),
            ("$recycle", "recycle"),
            ("", UNNAMED),
            ("???", UNNAMED),
            (". .", UNNAMED),
            ("CON", "_CON"),
            ("con", "_con"),
            ("Aux.txt", "_Aux.txt"),
            ("nul .x", "_nul .x"),
            ("COM1", "_COM1"),
            ("lpt9", "_lpt9"),
            ("COM¹", "_COM¹"),
            ("COM10", "COM10"),
            ("Console", "Console"),
            (long.as_str(), &long[..80]),
            (wide.as_str(), &wide[..40 * 4]),
        ] {
            assert_eq!(safe(given), wanted, "{given:?}");
        }
        // Cutting may leave a dot at the end.
        assert_eq!(safe(&format!("{}.b", "a".repeat(79))), "a".repeat(79));
    }

    #[test]
    fn chapter_folders_name_the_number_and_group() {
        assert_eq!(chapter(12.5, Some("Grup")), "Chapter 12.5 [Grup]");
        assert_eq!(chapter(12.0, None), "Chapter 12");
        let long = chapter(1.0, Some(&"g".repeat(100)));
        assert!(long.ends_with("g]") && long.len() == 80, "{long}");
    }

    #[test]
    fn collisions_ignore_case_and_stay_short() {
        let taken: HashSet<String> = ["judul".into(), "judul (2)".into()].into();
        assert_eq!(unique("JUDUL", &taken), "JUDUL (3)");
        assert_eq!(unique("Lain", &taken), "Lain");
        let long = "a".repeat(80);
        let other = unique(&long, &[long.clone()].into());
        assert_eq!(other, "a".repeat(76) + " (2)");
    }
}
