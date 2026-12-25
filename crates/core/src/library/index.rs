//! What a backup folder holds, read from its json files and found by ids, so
//! folders may be renamed or moved.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::library::manifest::{
    CHAPTER_FILE, MANGA_FILE, Manifest, SITE_FILE, TEMP_PREFIX, read_chapter, read_manga, read_site,
};
use crate::library::versions;
use crate::site;

const MAX_DEPTH: usize = 6;

#[derive(Debug, Clone)]
pub(crate) struct Found {
    pub dir: PathBuf,
    pub manifest: Manifest,
    /// Every page is there with its size.
    pub complete: bool,
}

/// Everything in a folder. Ids are only unique within one site.
#[derive(Debug, Default)]
pub(crate) struct Contents {
    /// By [`site::home`].
    pub sites: HashMap<String, Index>,
    /// Temporary files and folders an interrupted run left.
    pub leftovers: Vec<PathBuf>,
}

impl Contents {
    fn site(&mut self, address: &str) -> &mut Index {
        self.sites.entry(site::home(address)).or_default()
    }

    pub fn take(&mut self, home: &str) -> Index {
        self.sites.remove(home).unwrap_or_default()
    }
}

/// What there is of one site.
#[derive(Debug, Default)]
pub(crate) struct Index {
    /// By chapter id; more than one when a person copied a folder.
    pub chapters: HashMap<String, Vec<Found>>,
    /// Manga id to its folder.
    pub mangas: HashMap<String, PathBuf>,
    /// The folder of a WordPress site.
    pub folder: Option<PathBuf>,
}

impl Index {
    /// The copy to keep up to date: a complete one if there is one. Of old
    /// versions the newest.
    pub fn chapter(&self, id: &str) -> Option<&Found> {
        let newest = |f: &&Found| Reverse(f.manifest.replaced_at.unwrap_or(i64::MAX));
        let found = self.chapters.get(id)?;
        found.iter().min_by_key(|f| (!f.complete, newest(f)))
    }

    /// The chapter versions that are completely there.
    pub fn versions(&self) -> HashMap<String, HashSet<String>> {
        let mut versions: HashMap<String, HashSet<String>> = HashMap::new();
        for (id, found) in &self.chapters {
            for f in found.iter().filter(|f| f.complete) {
                versions
                    .entry(id.clone())
                    .or_default()
                    .insert(f.manifest.version.clone());
            }
        }
        versions
    }
}

/// The backup in `root`, without old versions.
pub(crate) fn scan(root: &Path) -> Contents {
    let mut index = Contents::default();
    visit(root, 0, false, &mut index);
    index
}

/// The same for a folder that a person chose to restore: old versions count when
/// it is among them.
pub(crate) fn scan_chosen(root: &Path) -> Contents {
    let old =
        versions::is_inside(root) || read_chapter(root).is_some_and(|m| m.replaced_at.is_some());
    let mut index = Contents::default();
    visit(root, 0, old, &mut index);
    index
}

fn visit(dir: &Path, depth: usize, old: bool, index: &mut Contents) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    // So that which of two copies counts never depends on the file system.
    entries.sort_by_key(|e| e.file_name());
    let has = |name: &str| entries.iter().any(|e| e.file_name() == name);
    if has(CHAPTER_FILE)
        && let Some(manifest) = read_chapter(dir)
    {
        if manifest.replaced_at.is_some() && !old {
            return;
        }
        let sizes: HashMap<_, _> = entries
            .iter()
            .filter_map(|e| Some((e.file_name(), e.metadata().ok()?.len())))
            .collect();
        let complete = manifest.complete
            && manifest
                .pages
                .iter()
                .all(|p| sizes.get(std::ffi::OsStr::new(&p.file)) == Some(&p.bytes));
        for e in &entries {
            if e.file_name().to_string_lossy().starts_with(TEMP_PREFIX) {
                index.leftovers.push(e.path());
            }
        }
        index
            .site(&manifest.site)
            .chapters
            .entry(manifest.chapter_id.clone())
            .or_default()
            .push(Found {
                dir: dir.to_path_buf(),
                manifest,
                complete,
            });
        return;
    }
    if has(MANGA_FILE)
        && let Some(manga) = read_manga(dir)
    {
        index
            .site(&manga.site)
            .mangas
            .entry(manga.id)
            .or_insert_with(|| dir.to_path_buf());
    }
    if has(SITE_FILE)
        && let Some(site) = read_site(dir)
    {
        let folder = &mut index.site(&site.site).folder;
        folder.get_or_insert_with(|| dir.to_path_buf());
    }
    for entry in &entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(TEMP_PREFIX) {
            index.leftovers.push(entry.path());
        } else if depth < MAX_DEPTH
            && !name.starts_with(['.', '$'])
            && entry.file_type().is_ok_and(|t| t.is_dir())
            && (old || !versions::is_store(&entry.path()))
        {
            visit(&entry.path(), depth + 1, old, index);
        }
    }
}
