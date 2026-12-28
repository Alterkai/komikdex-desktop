//! Finds the chapter folders among whatever was dropped on the window.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::engine::Problem;
use crate::error::Error;
use crate::library::manifest::{Manifest, read_chapter};
use crate::library::versions;
use crate::pages::{list_pages, natural_cmp};

/// Levels below a dropped folder: series, volume, chapter.
const MAX_DEPTH: usize = 3;
/// Enough for any library; stops someone's whole drive from being read.
const MAX_FOLDERS: usize = 5_000;
const NAMED: usize = 3;

#[derive(Debug)]
pub(super) struct Chapter {
    pub folder: PathBuf,
    /// The same folder however it was reached, to add it only once.
    pub key: PathBuf,
    pub pages: usize,
    pub bytes: u64,
    pub problem: Option<Problem>,
    pub warnings: Vec<String>,
    /// What the folder says about itself, when it is part of a backup.
    pub backup: Option<Box<Manifest>>,
}

#[derive(Debug, Default)]
pub(super) struct Scanned {
    pub chapters: Vec<Chapter>,
    pub notice: Option<String>,
}

pub(super) fn folder_key(folder: &Path) -> PathBuf {
    folder
        .canonicalize()
        .unwrap_or_else(|_| folder.to_path_buf())
}

#[derive(Default)]
struct Walk {
    chapters: Vec<Chapter>,
    seen: HashSet<PathBuf>,
    skipped: Vec<String>,
    visited: usize,
}

fn name_of(folder: &Path) -> String {
    folder
        .file_name()
        .unwrap_or(folder.as_os_str())
        .to_string_lossy()
        .into_owned()
}

fn is_hidden(path: &Path) -> bool {
    let name = name_of(path);
    if name.starts_with(['.', '$'])
        || name.eq_ignore_ascii_case("__macosx")
        || name.eq_ignore_ascii_case("System Volume Information")
    {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Hidden or system.
        std::fs::metadata(path).is_ok_and(|m| m.file_attributes() & 0x6 != 0)
    }
    #[cfg(not(windows))]
    false
}

fn subfolders(folder: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut folders: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir() && !is_hidden(p) && !versions::is_store(p))
        .collect();
    folders.sort_by(|a, b| natural_cmp(&name_of(a), &name_of(b)));
    folders
}

impl Walk {
    /// Returns whether a chapter was found here or below.
    fn visit(&mut self, folder: &Path, depth: usize) -> bool {
        let key = folder_key(folder);
        if self.visited >= MAX_FOLDERS || !self.seen.insert(key.clone()) {
            // Already listed, which is as good as found.
            return true;
        }
        self.visited += 1;
        let listed = list_pages(folder);
        let at = self.chapters.len();
        let mut below = false;
        if depth < MAX_DEPTH {
            for child in subfolders(folder) {
                below |= self.visit(&child, depth + 1);
            }
        }
        match listed {
            Ok(list) => {
                let mut warnings = list.warnings;
                if below {
                    warnings.retain(|w| !w.starts_with("Folder \""));
                }
                let backup = read_chapter(folder);
                if backup.as_ref().is_some_and(|b| {
                    !b.complete || b.pages.iter().any(|p| !folder.join(&p.file).is_file())
                }) {
                    warnings.push(
                        "Cadangan ini tidak lengkap: ada halaman yang tidak tersalin. Cek dulu sebelum diunggah."
                            .into(),
                    );
                }
                let chapter = Chapter {
                    backup: backup.map(Box::new),
                    folder: folder.to_path_buf(),
                    key,
                    pages: list.pages.len(),
                    bytes: list.pages.iter().map(|p| p.size).sum(),
                    problem: None,
                    warnings,
                };
                // Before the chapters inside it.
                self.chapters.insert(at, chapter);
                true
            }
            Err(error) => {
                if !below && depth > 0 {
                    self.skipped.push(name_of(folder));
                }
                below || {
                    if depth == 0 {
                        self.chapters.push(broken(folder, key, &error));
                    }
                    false
                }
            }
        }
    }
}

fn broken(folder: &Path, key: PathBuf, error: &Error) -> Chapter {
    Chapter {
        folder: folder.to_path_buf(),
        key,
        pages: 0,
        bytes: 0,
        problem: Some(match error {
            Error::NoPages => Problem::NoPages,
            _ => Problem::Unreadable,
        }),
        warnings: Vec::new(),
        backup: None,
    }
}

fn skipped_notice(skipped: &[String]) -> String {
    let names: Vec<String> = skipped
        .iter()
        .take(NAMED)
        .map(|n| format!("\"{n}\""))
        .collect();
    let more = match skipped.len() > NAMED {
        true => " dan lainnya",
        false => "",
    };
    format!(
        "{} folder dilewati karena tidak ada gambar yang bisa dibaca: {}{more}. Cek isinya kalau itu chapter.",
        skipped.len(),
        names.join(", ")
    )
}

/// Each of these folders as one chapter, without looking further down.
pub(super) fn scan_only(folders: &[PathBuf]) -> Scanned {
    let mut walk = Walk::default();
    for folder in folders {
        walk.visit(folder, MAX_DEPTH);
    }
    Scanned {
        notice: (!walk.skipped.is_empty()).then(|| skipped_notice(&walk.skipped)),
        chapters: walk.chapters,
    }
}

pub(super) fn scan(paths: &[PathBuf]) -> Scanned {
    let mut walk = Walk::default();
    let mut notices = Vec::new();
    for path in paths {
        let folder = match path.parent() {
            Some(parent) if path.is_file() => parent,
            _ => path,
        };
        let before = walk.skipped.len();
        let found = walk.visit(folder, 0);
        // Alone it became a draft with the problem; its empty folders need no notice.
        if !found {
            walk.skipped.truncate(before);
        }
    }
    if !walk.skipped.is_empty() {
        notices.push(skipped_notice(&walk.skipped));
    }
    if walk.visited >= MAX_FOLDERS {
        notices.push(
            "Foldernya terlalu banyak, jadi tidak semua dibaca. Pilih folder yang lebih kecil."
                .into(),
        );
    }
    Scanned {
        chapters: walk.chapters,
        notice: (!notices.is_empty()).then(|| notices.join(" ")),
    }
}

#[cfg(test)]
mod tests;
