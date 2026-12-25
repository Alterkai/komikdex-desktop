//! Copies chapters into the backup folder. A chapter is put together in a
//! temporary folder and only then given its name, so a named folder is whole.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use futures_util::{StreamExt, stream};
use image::{ImageFormat, ImageReader};
use tokio::sync::watch;

use crate::api::{ChapterPages, LibraryChapter, LibraryData, RemotePage};
use crate::error::{Error, Result};
use crate::library::index::{self, Found, Index};
use crate::library::manifest::{
    self, CHAPTER_FILE, FORMAT, MANGA_FILE, MangaManifest, Manifest, ManifestPage, TEMP_PREFIX,
};
use crate::library::{Failed, Job, Report, label, names, versions};
use crate::schedule;
use crate::secret::Secret;

const PARALLEL: usize = 4;
/// Times the addresses of one chapter are asked for again after they expire.
const REFRESHES: usize = 3;
const ASIDE: &str = ".kdx-tmp-old-";
/// Further than this from the website's clock, the one here is not trusted.
const CLOCK_ERROR: i64 = 24 * 60 * 60;

/// A folder that is removed again unless it got its final name.
struct Temp(PathBuf);

impl Drop for Temp {
    fn drop(&mut self) {
        if self.0.exists() {
            // What stays is cleaned at the next backup.
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| Error::Io(io::Error::other(e)))
}

pub(crate) struct Order {
    /// Manga ids; `None` is all of them.
    pub mangas: Option<Vec<String>>,
    /// How long old versions stay; `None` is for good.
    pub keep_days: Option<u32>,
    /// While this says so, the next chapter waits.
    pub uploading: Option<watch::Receiver<bool>>,
}

fn check_folder(root: &Path) -> Result<()> {
    match root.is_dir() {
        true => Ok(()),
        false => Err(Error::Folder(io::ErrorKind::NotFound.into())),
    }
}

/// What time it is, by the website's clock where possible.
fn now(job: &Job) -> i64 {
    job.api.server_now().unwrap_or_else(schedule::now)
}

/// The same, unless the clock here and that of the website disagree.
fn trusted_now(server: Option<i64>, here: i64) -> Option<i64> {
    server.filter(|server| (server - here).abs() <= CLOCK_ERROR)
}

pub(crate) async fn run(job: &Job, root: &Path, mut order: Order) -> Result<()> {
    check_folder(root)?;
    let library = job.online(|| job.api.library()).await?;
    let (folder, at) = (root.to_path_buf(), now(job));
    let index = blocking(move || {
        let index = index::scan(&folder);
        if index.leftovers.is_empty() {
            return index;
        }
        clean(&folder, &index.leftovers, at);
        index::scan(&folder)
    })
    .await?;

    let versions = index.versions();
    let (current, todo): (Vec<&LibraryChapter>, Vec<&LibraryChapter>) = library
        .chapters
        .iter()
        .filter(|c| {
            let wanted = order.mangas.as_ref();
            wanted.is_none_or(|w| w.contains(&c.manga_id))
        })
        .partition(|c| versions.get(&c.id).is_some_and(|v| v.contains(&c.version)));
    job.report(Report::Totals {
        chapters: todo.len(),
        pages: todo.iter().map(|c| c.pages).sum(),
    });
    let mut writer = Writer {
        job,
        root,
        library: &library,
        index,
        folders: HashMap::new(),
    };
    for chapter in current {
        writer.describe_again(chapter);
    }
    let mut failed = false;
    for chapter in todo {
        job.check()?;
        if let Some(uploading) = &mut order.uploading {
            job.wait_for_uploads(uploading).await?;
        }
        let name = label(writer.title(&chapter.manga_id), chapter.number);
        job.report(Report::Current(name.clone()));
        match writer.chapter(chapter).await {
            Ok(()) => {}
            Err(Failed::Chapter(message)) => {
                // Such as a drive that was unplugged.
                check_folder(root)?;
                if job.gave_up() {
                    return Err(Error::Network(message.into()));
                }
                failed = true;
                job.report(Report::Failure {
                    chapter: name,
                    message,
                });
            }
            Err(Failed::Job(error)) => return Err(error),
        }
        job.connected();
        job.report(Report::ChapterDone);
    }
    if let Some(days) = order.keep_days
        && !failed
        && let Some(now) = trusted_now(job.api.server_now(), schedule::now())
    {
        let folder = root.to_path_buf();
        blocking(move || versions::purge(&folder, days, now)).await?;
    }
    Ok(())
}

struct Writer<'a> {
    job: &'a Job,
    root: &'a Path,
    library: &'a LibraryData,
    index: Index,
    /// Manga folders whose manga.json was written by this run.
    folders: HashMap<String, PathBuf>,
}

/// How one page gets into the new folder.
enum Source {
    /// Unchanged, so taken from the old copy.
    Copy(PathBuf),
    Download(Secret),
}

impl Writer<'_> {
    fn title<'b>(&'b self, manga: &'b str) -> &'b str {
        let found = self.library.mangas.iter().find(|m| m.id == manga);
        found.map_or(manga, |m| m.title.as_str())
    }

    fn group_name(&self, id: Option<i64>) -> Option<String> {
        let id = id?;
        let found = self.library.groups.iter().find(|g| g.id == id);
        Some(found.map_or_else(|| format!("Grup {id}"), |g| g.name.clone()))
    }

    /// The number, title or group of an unchanged chapter may have been edited.
    fn describe_again(&self, chapter: &LibraryChapter) {
        let Some(found) = self.index.chapter(&chapter.id) else {
            return;
        };
        let mut manifest = found.manifest.clone();
        manifest.number = chapter.number;
        manifest.title = chapter.title.clone().unwrap_or_default();
        manifest.group_id = chapter.group_id;
        manifest.group_name = self.group_name(chapter.group_id);
        if manifest != found.manifest {
            // Only the labels are stale if this fails.
            let _ = manifest::write_json(&found.dir.join(CHAPTER_FILE), &manifest);
        }
    }

    async fn manga_folder(&mut self, id: &str) -> std::result::Result<PathBuf, Failed> {
        if let Some(folder) = self.folders.get(id) {
            return Ok(folder.clone());
        }
        let title = self.title(id).to_string();
        let found = self.index.mangas.get(id).filter(|d| d.is_dir()).cloned();
        let folder = match found.or_else(|| self.folder_without_manga_json(id, &title)) {
            Some(folder) => folder,
            None => {
                let name = names::unique(&names::safe(&title), &names::taken_in(self.root));
                let folder = self.root.join(name);
                std::fs::create_dir(&folder)?;
                folder
            }
        };
        let api = &self.job.api;
        let details = match self.job.online(|| api.manga_details(id)).await {
            Ok(details) => Some(details).filter(|d| d.is_object()),
            Err(Error::Cancelled) => return Err(Error::Cancelled.into()),
            // Extra information only; the old one is better than none.
            Err(_) => manifest::read_manga(&folder).and_then(|m| m.details),
        };
        let manga = MangaManifest {
            format: FORMAT,
            site: self.job.api.base().to_string(),
            id: id.to_string(),
            title,
            details,
        };
        manifest::write_json(&folder.join(MANGA_FILE), &manga)?;
        self.folders.insert(id.to_string(), folder.clone());
        Ok(folder)
    }

    /// A folder with the manga's name and chapters whose manga.json was lost.
    fn folder_without_manga_json(&self, id: &str, title: &str) -> Option<PathBuf> {
        let wanted = names::safe(title).to_lowercase();
        self.index
            .chapters
            .values()
            .flatten()
            .filter(|f| f.manifest.manga_id == id)
            .filter_map(|f| f.dir.parent())
            .find(|d| {
                *d != self.root
                    && d.file_name()
                        .is_some_and(|n| n.to_string_lossy().to_lowercase() == wanted)
            })
            .map(Path::to_path_buf)
    }

    async fn chapter(&mut self, chapter: &LibraryChapter) -> std::result::Result<(), Failed> {
        let manga = self.manga_folder(&chapter.manga_id).await?;
        // The chosen folder itself cannot be replaced from inside.
        let old = self.index.chapter(&chapter.id).cloned();
        let old = old.filter(|o| o.dir != self.root);
        let parent = match old.as_ref().and_then(|o| o.dir.parent()) {
            Some(parent) => parent.to_path_buf(),
            None => manga.clone(),
        };
        let temp = Temp(parent.join(manifest::temp_name()));
        std::fs::create_dir(&temp.0)?;

        let (detail, pages) = self.pages(chapter, old.as_ref(), &temp.0).await?;
        let total = detail.pages.len();
        let complete = pages.len() == total;
        let missing = total - pages.len();
        if pages.is_empty() {
            return Err(Failed::Chapter(
                "Halaman chapter ini tidak bisa diambil dari situs.".into(),
            ));
        }
        if !complete && old.as_ref().is_some_and(|o| o.complete) {
            return Err(Failed::Chapter(format!(
                "{missing} halaman tidak bisa diambil, jadi cadangan lama dibiarkan. Dicoba lagi pada pencadangan berikutnya."
            )));
        }
        let manifest = Manifest {
            format: FORMAT,
            site: self.job.api.base().to_string(),
            manga_id: detail.manga_id.clone(),
            manga_title: self.title(&detail.manga_id).to_string(),
            chapter_id: detail.id.clone(),
            number: detail.number,
            title: detail.title.clone().unwrap_or_default(),
            group_id: detail.group_id,
            group_name: self.group_name(detail.group_id),
            version: detail.version.clone(),
            complete,
            pages: pages.into_values().collect(),
            replaced_at: None,
        };
        manifest::write_json(&temp.0.join(CHAPTER_FILE), &manifest)?;

        let target = match old {
            Some(old) => old.dir,
            None => {
                let name = names::chapter(manifest.number, manifest.group_name.as_deref());
                manga.join(names::unique(&name, &names::taken_in(&manga)))
            }
        };
        let rename = |from: &Path, to: &Path| std::fs::rename(from, to);
        if let Some(aside) = swap(&temp.0, &target, &rename)? {
            put_away(self.root, &aside, &target, now(self.job));
        }

        if complete {
            self.job.report(Report::BackedUp {
                chapter: detail.id,
                version: detail.version,
            });
            return Ok(());
        }
        Err(Failed::Chapter(format!(
            "{missing} halaman tidak bisa diambil, jadi cadangannya belum lengkap. Dicoba lagi pada pencadangan berikutnya."
        )))
    }

    /// Fills `temp` with every page that can be had, keyed by reading position.
    async fn pages(
        &self,
        chapter: &LibraryChapter,
        old: Option<&Found>,
        temp: &Path,
    ) -> std::result::Result<(ChapterPages, BTreeMap<usize, ManifestPage>), Failed> {
        let job = self.job;
        let mut have: BTreeMap<usize, ManifestPage> = BTreeMap::new();
        let mut absent = HashSet::new();
        let mut version = None;
        let mut refreshes = 0;
        loop {
            let detail = job.online(|| job.api.library_chapter(&chapter.id)).await?;
            if version.as_ref().is_some_and(|v| v != &detail.version) {
                for page in std::mem::take(&mut have).into_values() {
                    std::fs::remove_file(temp.join(page.file))?;
                }
                absent.clear();
            }
            version = Some(detail.version.clone());

            let width = detail.pages.len().to_string().len().max(3);
            let mut wanted = Vec::new();
            for (index, page) in detail.pages.iter().enumerate() {
                if have.contains_key(&index) || absent.contains(&index) {
                    continue;
                }
                match source(page, old) {
                    Some(source) => wanted.push((index, page.entry.clone(), source)),
                    None => {
                        absent.insert(index);
                    }
                }
            }
            let fetches: Vec<_> = wanted
                .into_iter()
                .map(|(index, entry, source)| {
                    let stem = format!("{:0width$}", index + 1);
                    async move { (index, entry, self.fetch(source, temp, &stem).await) }
                })
                .collect();
            let mut fetches = stream::iter(fetches).buffer_unordered(PARALLEL);
            let (mut expired, mut offline) = (false, false);
            while let Some((index, entry, fetched)) = job.guard(fetches.next()).await? {
                match fetched {
                    Ok((file, bytes, copied)) => {
                        have.insert(index, ManifestPage { entry, file, bytes });
                        if !copied {
                            job.connected();
                        }
                        job.report(Report::Page);
                        if !copied {
                            job.report(Report::Bytes(bytes));
                        }
                    }
                    Err(Error::Storage(403)) => expired = true,
                    Err(Error::Storage(404)) => {
                        absent.insert(index);
                    }
                    Err(error) if crate::engine::is_offline(&error) => offline = true,
                    Err(Error::BadResponse(_)) => {
                        return Err(Failed::Chapter(format!(
                            "Halaman {} di situs bukan gambar yang bisa dibaca.",
                            index + 1
                        )));
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            if offline {
                job.wait_for_connection().await?;
            } else if expired {
                refreshes += 1;
                if refreshes > REFRESHES {
                    return Err(Error::Storage(403).into());
                }
            } else {
                return Ok((detail, have));
            }
        }
    }

    /// Returns the file name, its size and whether it was copied.
    async fn fetch(&self, source: Source, temp: &Path, stem: &str) -> Result<(String, u64, bool)> {
        let part = temp.join(format!("{stem}.part"));
        let (bytes, copied) = match source {
            Source::Copy(from) => {
                let to = part.clone();
                let bytes = blocking(move || -> io::Result<u64> {
                    let bytes = std::fs::copy(from, &to)?;
                    std::fs::File::options().write(true).open(to)?.sync_all()?;
                    Ok(bytes)
                })
                .await??;
                (bytes, true)
            }
            Source::Download(url) => (self.job.api.get_page(&url, &part).await?, false),
        };
        let file = format!("{stem}.{}", extension(&part)?);
        std::fs::rename(&part, temp.join(&file))?;
        Ok((file, bytes, copied))
    }
}

fn source(page: &RemotePage, old: Option<&Found>) -> Option<Source> {
    let kept = old.and_then(|old| {
        let same = old.manifest.pages.iter().find(|p| p.entry == page.entry)?;
        let path = old.dir.join(&same.file);
        std::fs::metadata(&path)
            .is_ok_and(|m| m.len() == same.bytes)
            .then_some(Source::Copy(path))
    });
    kept.or_else(|| page.url.clone().map(Source::Download))
}

/// From what the file is, whatever the address called it.
fn extension(path: &Path) -> Result<&'static str> {
    let not_an_image = || Error::BadResponse("not an image".into());
    let mut start = [0; 32];
    let read = std::fs::File::open(path)?.read(&mut start)?;
    let format = image::guess_format(&start[..read]).map_err(|_| not_an_image())?;
    if matches!(
        format,
        ImageFormat::Jpeg | ImageFormat::Png | ImageFormat::WebP
    ) {
        ImageReader::with_format(io::BufReader::new(std::fs::File::open(path)?), format)
            .into_dimensions()
            .map_err(|_| not_an_image())?;
    }
    Ok(match format {
        ImageFormat::Jpeg => "jpg",
        other => other.extensions_str().first().copied().unwrap_or("img"),
    })
}

/// Gives `temp` the name `target`. An old folder there is set aside first and
/// put back if that fails, so the chapter is never left without a copy. Returns
/// where it is now.
fn swap(
    temp: &Path,
    target: &Path,
    rename: &dyn Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<Option<PathBuf>> {
    if !target.exists() {
        return rename(temp, target).map(|()| None);
    }
    let name = target.file_name().unwrap_or_default().to_string_lossy();
    let aside = target.with_file_name(format!("{ASIDE}{name}"));
    rename(target, &aside)?;
    if let Err(error) = rename(temp, target) {
        // If even this fails, the next backup puts it back.
        rename(&aside, target)?;
        return Err(error);
    }
    Ok(Some(aside))
}

/// Decides what becomes of a replaced folder: with other contents it joins the
/// old versions, and without it is not needed any more.
fn put_away(root: &Path, old: &Path, new: &Path, now: i64) {
    let (Some(before), Some(after)) = (manifest::read_chapter(old), manifest::read_chapter(new))
    else {
        keep(old, new);
        return;
    };
    if before.chapter_id == after.chapter_id
        && before.version == after.version
        && (after.complete || !before.complete)
    {
        retire(old, new, &before);
        return;
    }
    move_added(old, new, &before);
    // Where this fails, the next backup tries it again.
    let _ = versions::keep(root, old, before, new, now);
}

/// Files a person added belong to the chapter, not to one version of it.
fn move_added(old: &Path, new: &Path, manifest: &Manifest) {
    for entry in std::fs::read_dir(old).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let ours = name == CHAPTER_FILE || manifest.pages.iter().any(|p| name == p.file.as_str());
        let to = new.join(&name);
        if !ours && !to.exists() {
            let _ = std::fs::rename(entry.path(), to);
        }
    }
}

/// Removes a replaced folder, but only what the app put there: files a person
/// added move into the new one.
fn retire(old: &Path, new: &Path, manifest: &Manifest) {
    move_added(old, new, manifest);
    for page in &manifest.pages {
        let _ = std::fs::remove_file(old.join(&page.file));
    }
    let _ = std::fs::remove_file(old.join(CHAPTER_FILE));
    if std::fs::remove_dir(old).is_err() {
        keep(old, new);
    }
}

/// Gives a folder that cannot be removed a name a person can see.
fn keep(old: &Path, new: &Path) {
    let name = new.file_name().unwrap_or_default().to_string_lossy();
    let parent = new.parent().unwrap_or(new);
    let name = names::unique(
        &names::safe(&format!("{name} (lama)")),
        &names::taken_in(parent),
    );
    let _ = std::fs::rename(old, parent.join(name));
}

/// Back in its place, a copy is the newest there is.
fn put_back(aside: &Path, original: &Path) {
    if let Some(mut manifest) = manifest::read_chapter(aside)
        && manifest.replaced_at.take().is_some()
        && manifest::write_json(&aside.join(CHAPTER_FILE), &manifest).is_err()
    {
        return;
    }
    let _ = std::fs::rename(aside, original);
}

/// What an interrupted run left behind.
fn clean(root: &Path, leftovers: &[PathBuf], now: i64) {
    for path in leftovers {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if let Some(original) = name.strip_prefix(ASIDE) {
            let original = path.with_file_name(original);
            match original.exists() {
                true => put_away(root, path, &original, now),
                false => put_back(path, &original),
            }
            continue;
        }
        let ours = name
            .strip_prefix(TEMP_PREFIX)
            .is_some_and(|r| r.len() == 16 && r.bytes().all(|b| b.is_ascii_hexdigit()));
        if ours {
            let _ = match path.is_dir() {
                true => std::fs::remove_dir_all(path),
                false => std::fs::remove_file(path),
            };
        }
    }
}

#[cfg(test)]
mod tests;
