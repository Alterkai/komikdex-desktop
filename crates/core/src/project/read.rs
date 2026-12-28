//! Finds titles, their chapters and what each chapter has in a project folder.
//!
//! People arrange these folders in their own way. Both "Title/Chapter 12/Raw" and
//! "Title/Raw/Chapter 12" are read, and files are only looked at, never moved.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::engine::names::{self, normalise};
use crate::pages::natural_cmp;

/// Levels of folders below a title.
const MAX_DEPTH: usize = 5;
/// Enough for any project folder; stops someone's whole drive from being read.
const MAX_ENTRIES: usize = 300_000;

const RAW: &[&str] = &[
    "raw", "raws", "mentah", "ori", "original", "sumber", "scan", "scans",
];
const TRANSLATION: &[&str] = &[
    "terjemahan",
    "terjemah",
    "tl",
    "tln",
    "translate",
    "translated",
    "translation",
    "translations",
    "trans",
    "naskah",
    "script",
    "skrip",
    "teks",
    "text",
];
const CLEAN: &[&str] = &[
    "clean", "cleans", "cleaned", "cleaning", "cl", "bersih", "redraw", "rd",
];
const DONE: &[&str] = &[
    "hasil",
    "jadi",
    "final",
    "finals",
    "typeset",
    "typesetting",
    "ts",
    "qc",
    "done",
    "selesai",
    "rilis",
    "release",
    "upload",
    "export",
];
/// Words that may stand beside those without changing what they say.
const BESIDE: &[&str] = &[
    "siap", "sudah", "file", "files", "folder", "gambar", "dan", "chapter", "chapters", "ch",
    "bab", "v", "psd", "png", "jpg", "webp", "indo", "id", "eng", "en", "jp", "kr", "cn",
];
/// Folders that sort titles.
const SHELVES: &[&str] = &[
    "ongoing",
    "aktif",
    "berjalan",
    "tamat",
    "selesai",
    "completed",
    "complete",
    "hiatus",
    "drop",
    "dropped",
    "proyek",
    "project",
    "projects",
    "oneshot",
    "oneshots",
    "manga",
    "manhwa",
    "manhua",
];
/// Text files that are no translation.
const NOTES: &[&str] = &[
    "readme", "catatan", "link", "links", "password", "credit", "credits", "kredit",
];

const PICTURES: &[&str] = &["jpg", "jpeg", "png", "webp"];
const WORKING: &[&str] = &[
    "psd", "psb", "clip", "sai", "sai2", "kra", "xcf", "tif", "tiff", "bmp",
];
const ARCHIVES: &[&str] = &["zip", "rar", "7z", "cbz", "cbr", "pdf"];
const TEXTS: &[&str] = &["txt", "docx", "md", "doc", "rtf", "odt", "gdoc"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StageKind {
    Raw,
    Translation,
    Clean,
    Done,
}

impl StageKind {
    pub const ALL: [Self; 4] = [Self::Raw, Self::Translation, Self::Clean, Self::Done];

    fn key(self) -> &'static str {
        match self {
            Self::Raw => "raw",
            Self::Translation => "tl",
            Self::Clean => "clean",
            Self::Done => "done",
        }
    }
}

/// A title is a folder.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Title {
    /// The folder name.
    pub name: String,
    pub folder: PathBuf,
    /// The highest number first.
    pub chapters: Vec<Chapter>,
    /// Text files that belong to no chapter, such as a list of names.
    pub notes: Vec<Version>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Chapter {
    /// Unique in its title.
    pub key: String,
    /// Such as "12.5"; empty when it has none.
    pub number: String,
    /// Such as "Chapter 12", or the folder name.
    pub name: String,
    /// The folder that says most about it.
    pub folder: PathBuf,
    pub raw: Stage,
    pub translation: Stage,
    pub clean: Stage,
    pub done: Stage,
}

impl Chapter {
    pub fn stage(&self, kind: StageKind) -> &Stage {
        match kind {
            StageKind::Raw => &self.raw,
            StageKind::Translation => &self.translation,
            StageKind::Clean => &self.clean,
            StageKind::Done => &self.done,
        }
    }

    fn stage_mut(&mut self, kind: StageKind) -> &mut Stage {
        match kind {
            StageKind::Raw => &mut self.raw,
            StageKind::Translation => &mut self.translation,
            StageKind::Clean => &mut self.clean,
            StageKind::Done => &mut self.done,
        }
    }

    /// Everything is there, whichever version it is.
    pub fn complete(&self) -> bool {
        StageKind::ALL
            .iter()
            .all(|kind| !self.stage(*kind).versions.is_empty())
    }
}

/// One step of the work on a chapter.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stage {
    /// The newest first: files of a translation, otherwise folders.
    pub versions: Vec<Version>,
    /// Which one the person chose.
    pub chosen: Option<usize>,
}

impl Stage {
    /// The chosen one, or the only one.
    pub fn current(&self) -> Option<&Version> {
        match (&self.versions[..], self.chosen) {
            ([only], _) => Some(only),
            (all, Some(at)) => all.get(at),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Version {
    pub path: PathBuf,
    /// Of the file, or of the folder below its title.
    pub name: String,
    /// Of the newest file in it, in Unix seconds.
    pub modified: i64,
    /// Of a file.
    pub size: u64,
    /// Files in it.
    pub files: usize,
}

/// Names a stage of a chapter in the settings.
pub(crate) fn pick_key(title: &Path, chapter: &str, kind: StageKind) -> String {
    format!("{}\n{chapter}\n{}", title.display(), kind.key())
}

fn words(name: &str) -> Vec<String> {
    name.split(|c: char| !c.is_alphabetic())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
}

fn stage_of_word(word: &str) -> Option<StageKind> {
    let lists = [
        (RAW, StageKind::Raw),
        (TRANSLATION, StageKind::Translation),
        (CLEAN, StageKind::Clean),
        (DONE, StageKind::Done),
    ];
    lists
        .iter()
        .find(|(list, _)| list.contains(&word))
        .map(|(_, kind)| *kind)
}

/// What a folder holds going by its name, when that says nothing else: "Final" but
/// not "Final Battle".
fn stage_of(name: &str) -> Option<StageKind> {
    let words = words(name);
    let mut found = None;
    for word in &words {
        match stage_of_word(word) {
            // "Typeset final" is one thing, "Clean dan TL" the first of both.
            Some(kind) => found = found.or(Some(kind)),
            None if BESIDE.contains(&word.as_str()) => {}
            None => return None,
        }
    }
    found
}

/// "Chapter 12 [RAW]": the stage in brackets, or after the chapter number.
fn stage_beside(name: &str) -> Option<StageKind> {
    let open = name.rfind(['[', '(', '{'])?;
    stage_of(&name[open..])
}

/// The chapter number that a folder for one step of the work has, if any. "01 Raw"
/// only sorts folders.
fn number_of_stage(name: &str) -> Option<String> {
    let number = names::parse(name, &[]).number;
    let sorts = name.trim_start().starts_with(|c: char| c.is_ascii_digit())
        && number.parse::<f64>().is_ok_and(|n| n < 10.0);
    (!number.is_empty() && !sorts).then_some(number)
}

fn kind_of(path: &Path) -> String {
    path.extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

fn is_hidden(name: &str) -> bool {
    name.starts_with(['.', '$', '~'])
        || ["__macosx", "thumbs.db", "desktop.ini"]
            .iter()
            .any(|n| name.eq_ignore_ascii_case(n))
}

struct Entry {
    path: PathBuf,
    name: String,
    folder: bool,
    modified: i64,
    size: u64,
}

struct Walk {
    left: usize,
}

impl Walk {
    fn entries(&mut self, folder: &Path) -> Vec<Entry> {
        let Ok(entries) = std::fs::read_dir(folder) else {
            return Vec::new();
        };
        let mut list = Vec::new();
        for entry in entries.flatten() {
            if self.left == 0 {
                break;
            }
            self.left -= 1;
            let name = entry.file_name().to_string_lossy().into_owned();
            // Links are not followed, as they may lead back up.
            let Ok(meta) = entry.metadata() else { continue };
            if is_hidden(&name) || !(meta.is_dir() || meta.is_file()) {
                continue;
            }
            let modified = meta.modified().ok();
            let modified = modified.and_then(|t| t.duration_since(UNIX_EPOCH).ok());
            list.push(Entry {
                path: entry.path(),
                name,
                folder: meta.is_dir(),
                modified: modified.map_or(0, |d| d.as_secs() as i64),
                size: meta.len(),
            });
        }
        list.sort_by(|a, b| natural_cmp(&a.name, &b.name));
        list
    }
}

/// Where the walk is, below a title.
#[derive(Clone, Default)]
struct Place {
    stage: Option<StageKind>,
    /// From a folder for a chapter.
    number: String,
    /// From a folder for a step of the work.
    weak: String,
    /// The folder the chapter is known by, when it has no number.
    own: String,
    folder: PathBuf,
    /// Folder names below the title.
    trail: String,
}

#[derive(Default)]
struct Reading {
    title: String,
    folder: PathBuf,
    chapters: BTreeMap<String, Chapter>,
    notes: Vec<Version>,
}

impl Reading {
    fn chapter(&mut self, number: &str, own: &str, folder: &Path) -> &mut Chapter {
        let (key, name) = match (number, own) {
            ("", "") => (String::new(), "Tanpa nomor".to_string()),
            ("", own) => (normalise(own), own.to_string()),
            (number, _) => (number.to_string(), format!("Chapter {number}")),
        };
        self.chapters.entry(key.clone()).or_insert_with(|| Chapter {
            key,
            number: number.to_string(),
            name,
            folder: folder.to_path_buf(),
            ..Chapter::default()
        })
    }

    /// Adds a file to a version, which for all but texts is its folder.
    fn add(&mut self, place: &Place, number: &str, kind: StageKind, version: Version) {
        let folder = match place.folder.as_os_str().is_empty() {
            true => self.folder.clone(),
            false => place.folder.clone(),
        };
        let stage = self.chapter(number, &place.own, &folder).stage_mut(kind);
        match stage.versions.iter_mut().find(|v| v.path == version.path) {
            Some(known) => {
                known.modified = known.modified.max(version.modified);
                known.files += version.files;
            }
            None => stage.versions.push(version),
        }
    }

    fn step(&self, place: &Place, name: &str, path: &Path) -> Place {
        let mut next = place.clone();
        next.trail = match place.trail.as_str() {
            "" => name.to_string(),
            trail => format!("{trail}/{name}"),
        };
        if let Some(stage) = stage_of(name) {
            next.stage = Some(stage);
            if let Some(number) = number_of_stage(name) {
                next.weak = number;
            }
            return next;
        }
        if let Some(stage) = stage_beside(name) {
            next.stage = Some(stage);
        }
        let number = names::parse(name, &[&self.title]).number;
        if !number.is_empty() {
            next.number = number;
            next.folder = path.to_path_buf();
        } else if place.number.is_empty() && !is_volume(name) {
            next.own = name.to_string();
            next.folder = path.to_path_buf();
        }
        next
    }

    fn file(&mut self, place: &Place, within: &Path, entry: Entry) {
        let kind = kind_of(&entry.path);
        let is = |list: &[&str]| list.contains(&kind.as_str());
        let file = |path: PathBuf, name: String| Version {
            path,
            name,
            modified: entry.modified,
            size: entry.size,
            files: 1,
        };
        let folder_number = match place.number.is_empty() {
            true => place.weak.clone(),
            false => place.number.clone(),
        };
        let stem = entry.path.file_stem().unwrap_or_default().to_string_lossy();

        if is(TEXTS) {
            let parsed = names::parse(&stem, &[&self.title]).number;
            let marked = names::has_marker(&stem);
            let says = words(&stem)
                .iter()
                .any(|w| stage_of_word(w) == Some(StageKind::Translation));
            let note = NOTES.contains(&normalise(&stem).as_str());
            let elsewhere = place.stage.is_some_and(|s| s != StageKind::Translation);
            if note || (elsewhere && !says && !marked) {
                return;
            }
            let number = match (marked || folder_number.is_empty()) && !parsed.is_empty() {
                true => parsed,
                false => folder_number,
            };
            let version = file(entry.path, entry.name);
            if number.is_empty() && place.own.is_empty() {
                self.notes.push(version);
            } else {
                self.add(place, &number, StageKind::Translation, version);
            }
            return;
        }

        if is(ARCHIVES) {
            let stage = stage_of(&stem)
                .or_else(|| stage_beside(&stem))
                .or(place.stage);
            let Some(stage) = stage.filter(|s| *s != StageKind::Translation) else {
                return;
            };
            let parsed = names::parse(&stem, &[&self.title]).number;
            let number = match folder_number.is_empty() {
                true => parsed,
                false => folder_number,
            };
            // Only pictures can be uploaded.
            if stage != StageKind::Done && !(number.is_empty() && place.own.is_empty()) {
                self.add(place, &number, stage, file(entry.path, entry.name));
            }
            return;
        }

        let stage = match place.stage {
            Some(StageKind::Translation) => return,
            // Work in progress is no result.
            Some(StageKind::Done) if is(WORKING) => return,
            Some(stage) if is(PICTURES) || is(WORKING) => stage,
            None if is(PICTURES) => StageKind::Done,
            None if is(WORKING) => StageKind::Clean,
            _ => return,
        };
        // A cover beside the chapters.
        if place.stage.is_none() && folder_number.is_empty() && place.own.is_empty() {
            return;
        }
        let version = file(within.to_path_buf(), place.trail.clone());
        self.add(place, &folder_number, stage, Version { size: 0, ..version });
    }

    fn visit(&mut self, walk: &mut Walk, folder: &Path, place: &Place, depth: usize) {
        for entry in walk.entries(folder) {
            if !entry.folder {
                self.file(place, folder, entry);
            } else if depth < MAX_DEPTH {
                let next = self.step(place, &entry.name, &entry.path);
                self.visit(walk, &entry.path, &next, depth + 1);
            }
        }
    }

    fn finish(self) -> Title {
        let mut chapters: Vec<Chapter> = self.chapters.into_values().collect();
        for chapter in &mut chapters {
            for kind in StageKind::ALL {
                let versions = &mut chapter.stage_mut(kind).versions;
                versions.sort_by(|a, b| {
                    b.modified
                        .cmp(&a.modified)
                        .then_with(|| natural_cmp(&a.name, &b.name))
                });
            }
        }
        chapters.sort_by(|a, b| {
            let number = |c: &Chapter| c.number.parse::<f64>().unwrap_or(-1.0);
            number(b)
                .total_cmp(&number(a))
                .then_with(|| natural_cmp(&a.name, &b.name))
        });
        Title {
            name: self.title,
            folder: self.folder,
            chapters,
            notes: self.notes,
        }
    }
}

fn is_volume(name: &str) -> bool {
    let words = words(name);
    let volume = ["volume", "vol", "v", "jilid", "season", "s", "arc", "part"];
    words.len() == 1 && volume.contains(&words[0].as_str())
}

fn read_title(walk: &mut Walk, name: String, folder: &Path) -> Title {
    let mut reading = Reading {
        title: name,
        folder: folder.to_path_buf(),
        ..Reading::default()
    };
    reading.visit(walk, folder, &Place::default(), 0);
    reading.finish()
}

/// Whether folders like these are inside a title rather than titles themselves.
fn of_title(names: &[String]) -> bool {
    let part = |name: &&String| {
        let parsed = names::parse(name, &[]);
        stage_of(name).is_some() || (parsed.series.is_empty() && !parsed.number.is_empty())
    };
    let parts = names.iter().filter(part).count();
    parts > 0 && parts * 2 >= names.len()
}

/// Everything in a project folder; an error when it cannot be opened.
pub(crate) fn read(root: &Path) -> std::io::Result<Vec<Title>> {
    std::fs::read_dir(root)?;
    let mut walk = Walk { left: MAX_ENTRIES };
    let name_of = |path: &Path| {
        let name = path.file_name().unwrap_or(path.as_os_str());
        name.to_string_lossy().into_owned()
    };
    let folders = |walk: &mut Walk, folder: &Path| -> Vec<Entry> {
        let entries = walk.entries(folder);
        entries.into_iter().filter(|entry| entry.folder).collect()
    };
    let first = folders(&mut walk, root);
    let names: Vec<String> = first.iter().map(|entry| entry.name.clone()).collect();
    if of_title(&names) {
        return Ok(vec![read_title(&mut walk, name_of(root), root)]);
    }
    let mut titles = Vec::new();
    for entry in first {
        let shelf = SHELVES.contains(&normalise(&entry.name).as_str());
        let below = match shelf {
            true => folders(&mut walk, &entry.path),
            false => Vec::new(),
        };
        let names: Vec<String> = below.iter().map(|entry| entry.name.clone()).collect();
        if below.is_empty() || of_title(&names) {
            titles.push(read_title(&mut walk, entry.name, &entry.path));
        } else {
            for title in below {
                titles.push(read_title(&mut walk, title.name, &title.path));
            }
        }
    }
    titles.sort_by(|a, b| natural_cmp(&a.name, &b.name));
    Ok(titles)
}

/// Marks the versions that were chosen before.
pub(crate) fn mark(titles: &mut [Title], picks: &BTreeMap<String, PathBuf>) {
    for title in titles {
        for chapter in &mut title.chapters {
            for kind in StageKind::ALL {
                let pick = picks.get(&pick_key(&title.folder, &chapter.key, kind));
                let stage = chapter.stage_mut(kind);
                stage.chosen =
                    pick.and_then(|pick| stage.versions.iter().position(|v| v.path == *pick));
            }
        }
    }
}

#[cfg(test)]
mod tests;
