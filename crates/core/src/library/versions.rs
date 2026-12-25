//! Old versions: what a chapter held before it changed on the website. They have
//! a folder of their own inside the backup, and are removed once they were
//! replaced long enough ago. The newest copy of a chapter never is.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::library::index;
use crate::library::manifest::{self, CHAPTER_FILE, FORMAT, Manifest};
use crate::library::names;
use crate::schedule::Zone;
use crate::site;

const FOLDER: &str = "Versi lama";
/// Says what the folder is, whatever a person calls it.
const MARKER: &str = "versi-lama.json";
/// Manga, then chapter; one more in case a person sorted them.
const MAX_DEPTH: usize = 3;
const DAY: i64 = 24 * 60 * 60;

#[derive(Serialize)]
struct Marker {
    format: u32,
    catatan: &'static str,
}

/// A real folder: neither a symlink nor a junction.
fn is_folder(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_dir())
}

fn is_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file())
}

fn folders_in(dir: &Path) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
    let folders = entries.filter(|e| e.file_type().is_ok_and(|t| t.is_dir()));
    let mut folders: Vec<PathBuf> = folders.map(|e| e.path()).collect();
    folders.sort();
    folders
}

/// Whether this folder is the one for old versions.
pub(crate) fn is_store(dir: &Path) -> bool {
    is_file(&dir.join(MARKER))
}

/// Whether `dir` is that folder or somewhere in it.
pub(crate) fn is_inside(dir: &Path) -> bool {
    dir.ancestors().any(is_store)
}

fn find(root: &Path) -> Option<PathBuf> {
    folders_in(root).into_iter().find(|dir| is_store(dir))
}

fn find_or_make(root: &Path) -> io::Result<PathBuf> {
    if let Some(store) = find(root) {
        return Ok(store);
    }
    let store = root.join(names::unique(FOLDER, &names::taken_in(root)));
    std::fs::create_dir(&store)?;
    let marker = Marker {
        format: FORMAT,
        catatan: "Isi folder ini versi lama dari chapter yang sudah berubah di situs. KomikDex menghapusnya setelah lewat masa simpan.",
    };
    if let Err(error) = manifest::write_json(&store.join(MARKER), &marker) {
        let _ = std::fs::remove_dir(&store);
        return Err(error);
    }
    Ok(store)
}

/// Moves `old`, whose place `new` has taken at `now`, to the old versions of
/// `root`, the folder of its site.
pub(crate) fn keep(
    root: &Path,
    old: &Path,
    mut manifest: Manifest,
    new: &Path,
    now: i64,
) -> io::Result<()> {
    let store = find_or_make(root)?;
    let manga: std::ffi::OsString = match new.parent().filter(|p| *p != root) {
        Some(folder) => folder.file_name().unwrap_or_default().into(),
        None => names::safe(&manifest.manga_title).into(),
    };
    let mut place = store.join(&manga);
    if !is_folder(&place) {
        let name = names::unique(&manga.to_string_lossy(), &names::taken_in(&store));
        place = store.join(name);
        std::fs::create_dir(&place)?;
    }
    if manifest.replaced_at.is_none() {
        manifest.replaced_at = Some(now);
        manifest::write_json(&old.join(CHAPTER_FILE), &manifest)?;
    }
    let day = Zone::default().to_wall(manifest.replaced_at.unwrap_or(now));
    let suffix = format!(" (diganti {:04}-{:02}-{:02})", day.year, day.month, day.day);
    let name = new.file_name().unwrap_or_default().to_string_lossy();
    let name = names::with_suffix(&name, &suffix);
    std::fs::rename(
        old,
        place.join(names::unique(&name, &names::taken_in(&place))),
    )
}

/// Removes old versions of one site that were replaced more than `days` ago, as
/// long as the chapter has a complete copy outside of them and is not among those
/// that `failed`. `now` has to be a time that can be trusted: by a clock that runs
/// years ahead, everything is old.
pub(crate) fn purge(root: &Path, home: &str, failed: &HashSet<String>, days: u32, now: i64) {
    let index = index::scan(root).take(home);
    let current = index.versions();
    let expired = |m: &Manifest| {
        m.replaced_at
            .is_some_and(|at| now.saturating_sub(at) > i64::from(days) * DAY)
            && site::home(&m.site) == home
            && current.contains_key(&m.chapter_id)
            && !failed.contains(&m.chapter_id)
    };
    let own = index.folder.as_deref().filter(|folder| *folder != root);
    for store in [Some(root), own].into_iter().flatten().filter_map(find) {
        visit(&store, 0, &expired);
    }
}

fn visit(dir: &Path, depth: usize, expired: &dyn Fn(&Manifest) -> bool) {
    for folder in folders_in(dir) {
        match manifest::read_chapter(&folder) {
            Some(manifest) => {
                if expired(&manifest) && remove(&folder, &manifest) && depth > 0 {
                    // The manga's folder, once it is empty.
                    let _ = std::fs::remove_dir(dir);
                }
            }
            None if depth < MAX_DEPTH => visit(&folder, depth + 1, expired),
            None => {}
        }
    }
}

/// Only what the app put there; a folder with anything else in it stays.
fn remove(dir: &Path, manifest: &Manifest) -> bool {
    let mut all = true;
    for page in &manifest.pages {
        let path = dir.join(&page.file);
        let ours = std::fs::symlink_metadata(&path)
            .is_ok_and(|m| m.file_type().is_file() && m.len() == page.bytes);
        all &= !ours || std::fs::remove_file(&path).is_ok();
    }
    // Last, so that what could not be removed is tried again.
    all && std::fs::remove_file(dir.join(CHAPTER_FILE)).is_ok() && std::fs::remove_dir(dir).is_ok()
}

#[cfg(test)]
mod tests;
