//! Copies chapters into the backup folder. A chapter is put together in a
//! temporary folder and only then given its name, so a named folder is whole.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use futures_util::{StreamExt, stream};
use image::{ImageFormat, ImageReader};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::api::{ChapterPages, LibraryChapter, LibraryData, RemotePage};
use crate::engine::SiteId;
use crate::error::{Error, Result};
use crate::library::index::{self, Contents, Found, Index};
use crate::library::manifest::{
    self, CHAPTER_FILE, FORMAT, MANGA_FILE, MangaManifest, Manifest, ManifestPage, SITE_FILE,
    SiteManifest, TEMP_PREFIX,
};
use crate::library::{Failed, Job, Report, is_disk_full, label, names, versions};
use crate::schedule;
use crate::secret::Secret;
use crate::site;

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
    pub sites: Vec<SiteOrder>,
    /// How long old versions stay; `None` is for good.
    pub keep_days: Option<u32>,
    /// While this says so, the next chapter waits.
    pub uploading: Option<watch::Receiver<bool>>,
    /// How long one site that cannot be reached is waited for.
    pub patience: Option<Duration>,
}

pub(crate) struct SiteOrder {
    pub site: SiteId,
    pub name: String,
    pub job: Job,
    /// Manga ids; `None` is all of them.
    pub mangas: Option<Vec<String>>,
    /// Only chapters of groups the account is a member of.
    pub only_mine: bool,
    /// Chapters that lacked pages the last time, as in [`Miss::lacks_page`].
    pub known: HashMap<String, String>,
}

/// What a backup could not save of one site.
#[derive(Debug, Default)]
pub(crate) struct Missed {
    pub chapters: Vec<Miss>,
    /// Ids of the chapters that were not there yet.
    pub tried: HashSet<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct Miss {
    pub chapter: String,
    pub name: String,
    pub message: String,
    /// This version of the chapter and one of its pages, when all that went wrong
    /// is that the website has no such pages any more.
    pub lacks_page: Option<(String, String)>,
    /// So it was the last time.
    pub known: bool,
}

/// Why a chapter is not completely saved.
enum Lack {
    Failed(Failed),
    Pages {
        message: String,
        /// As in [`Miss::lacks_page`].
        lacks: (String, String),
    },
}

impl From<Failed> for Lack {
    fn from(failed: Failed) -> Self {
        Self::Failed(failed)
    }
}

impl From<Error> for Lack {
    fn from(error: Error) -> Self {
        Self::Failed(error.into())
    }
}

impl From<io::Error> for Lack {
    fn from(error: io::Error) -> Self {
        Self::Failed(error.into())
    }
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

/// Whether the other sites have the same trouble.
fn ends_all(error: &Error) -> bool {
    is_disk_full(error) || matches!(error, Error::Folder(_) | Error::Database(_))
}

/// Backs up one site after the other. Fails only where that ends all of them,
/// with nothing said of the sites it did not get through; what became of each
/// other one is reported.
pub(crate) async fn run(root: &Path, order: Order, cancel: &CancellationToken) -> Result<()> {
    check_folder(root)?;
    let several = order.sites.len() > 1;
    let run = Run {
        root,
        several,
        keep_days: order.keep_days,
        uploading: order.uploading,
        cancel,
    };
    let (mut ready, mut later) = (Vec::new(), Vec::new());
    for site in order.sites {
        // One that does not answer must not keep the others waiting.
        site.job
            .set_patience(several.then_some(Duration::ZERO).or(order.patience));
        match wanted(&site).await {
            Ok((library, groups)) => ready.push((site, library, groups)),
            Err(Error::Network(_)) if several => later.push(site),
            Err(error) => run.done(&site, Err(error), Missed::default())?,
        }
    }
    for (site, ..) in &ready {
        site.job.set_patience(order.patience);
    }
    run.copy(ready).await?;
    let mut patience = order.patience;
    for site in later {
        site.job.set_patience(patience);
        match wanted(&site).await {
            Ok((library, groups)) => run.copy(vec![(site, library, groups)]).await?,
            Err(error) => {
                if matches!(error, Error::Network(_)) {
                    // Waited long enough for the next one as well.
                    patience = Some(Duration::ZERO);
                }
                run.done(&site, Err(error), Missed::default())?;
            }
        }
    }
    Ok(())
}

/// What is in the library of a site, and the groups it is limited to.
async fn wanted(site: &SiteOrder) -> Result<(LibraryData, Option<HashSet<i64>>)> {
    let library = site.job.online(|| site.job.api.library()).await?;
    if !site.only_mine {
        return Ok((library, None));
    }
    let groups = site.job.online(|| site.job.api.groups()).await?;
    let mine = groups.iter().filter(|g| g.is_member()).map(|g| g.id);
    Ok((library, Some(mine.collect())))
}

struct Run<'a> {
    root: &'a Path,
    several: bool,
    keep_days: Option<u32>,
    uploading: Option<watch::Receiver<bool>>,
    /// Of all sites; each job has its own too.
    cancel: &'a CancellationToken,
}

impl Run<'_> {
    fn done(&self, site: &SiteOrder, result: Result<()>, missed: Missed) -> Result<()> {
        match result {
            Err(Error::Cancelled) if self.cancel.is_cancelled() => Err(Error::Cancelled),
            Err(error) if ends_all(&error) => Err(error),
            result => {
                site.job.report(Report::SiteDone(site.site, result, missed));
                Ok(())
            }
        }
    }

    async fn copy(&self, sites: Vec<(SiteOrder, LibraryData, Option<HashSet<i64>>)>) -> Result<()> {
        let Some((first, ..)) = sites.first() else {
            return Ok(());
        };
        let (folder, at) = (self.root.to_path_buf(), now(&first.job));
        let mut contents = blocking(move || {
            let contents = index::scan(&folder);
            if contents.leftovers.is_empty() {
                return contents;
            }
            clean(&folder, &contents, at);
            index::scan(&folder)
        })
        .await?;
        let mut writers = Vec::new();
        for (site, library, groups) in &sites {
            let home = site::home(site.job.api.base().as_str());
            let index = contents.take(&home);
            let versions = index.versions();
            let (current, todo): (Vec<&LibraryChapter>, Vec<&LibraryChapter>) = library
                .chapters
                .iter()
                .filter(|c| {
                    let wanted = site.mangas.as_ref();
                    let of_group =
                        |mine: &HashSet<i64>| c.group_id.is_some_and(|group| mine.contains(&group));
                    wanted.is_none_or(|w| w.contains(&c.manga_id))
                        && groups.as_ref().is_none_or(of_group)
                })
                .partition(|c| versions.get(&c.id).is_some_and(|v| v.contains(&c.version)));
            site.job.report(Report::Totals {
                chapters: todo.len(),
                pages: todo.iter().map(|c| c.pages).sum(),
            });
            let writer = Writer {
                job: &site.job,
                name: &site.name,
                root: self.root,
                home,
                library,
                index,
                folders: HashMap::new(),
            };
            for chapter in current {
                writer.describe_again(chapter);
            }
            writers.push((site, writer, todo));
        }
        for (site, mut writer, todo) in writers {
            let mut missed = Missed {
                tried: todo.iter().map(|c| c.id.clone()).collect(),
                ..Missed::default()
            };
            let result = self.site(site, &mut writer, todo, &mut missed).await;
            self.done(site, result, missed)?;
        }
        Ok(())
    }

    async fn site(
        &self,
        site: &SiteOrder,
        writer: &mut Writer<'_>,
        todo: Vec<&LibraryChapter>,
        missed: &mut Missed,
    ) -> Result<()> {
        let job = &site.job;
        for chapter in todo {
            job.check()?;
            if let Some(uploading) = &self.uploading {
                job.wait_for_uploads(&mut uploading.clone()).await?;
            }
            let mut name = label(writer.title(&chapter.manga_id), chapter.number);
            if self.several {
                name = format!("{name} ({})", site.name);
            }
            job.report(Report::Current(name.clone()));
            let (message, lacks_page) = match writer.chapter(chapter, &site.known).await {
                Ok(()) => (None, None),
                Err(Lack::Failed(Failed::Job(error))) => return Err(error),
                Err(Lack::Failed(Failed::Chapter(message))) => (Some(message), None),
                Err(Lack::Pages { message, lacks }) => (Some(message), Some(lacks)),
            };
            if let Some(message) = message {
                // Such as a drive that was unplugged.
                check_folder(self.root)?;
                if job.gave_up() {
                    return Err(Error::Network(message.into()));
                }
                let known = lacks_page.as_ref();
                let known = known.is_some_and(|(of, _)| site.known.contains_key(of));
                job.report(Report::Failure {
                    chapter: name.clone(),
                    message: message.clone(),
                    known,
                });
                missed.chapters.push(Miss {
                    chapter: chapter.id.clone(),
                    name,
                    message,
                    lacks_page,
                    known,
                });
            }
            job.connected();
            job.report(Report::ChapterDone);
        }
        if let Some(days) = self.keep_days
            && let Some(now) = trusted_now(job.api.server_now(), schedule::now())
        {
            let (folder, home) = (self.root.to_path_buf(), writer.home.clone());
            // A chapter that failed keeps what there is of it.
            let failed = missed.chapters.iter().map(|miss| miss.chapter.clone());
            let failed: HashSet<String> = failed.collect();
            blocking(move || versions::purge(&folder, &home, &failed, days, now)).await?;
        }
        Ok(())
    }
}

struct Writer<'a> {
    job: &'a Job,
    /// Of the site.
    name: &'a str,
    /// See [`site::home`].
    home: String,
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

    /// Where new mangas go: a WordPress site has a folder of its own.
    fn site_folder(&mut self) -> io::Result<PathBuf> {
        if self.home.is_empty() {
            return Ok(self.root.to_path_buf());
        }
        if let Some(folder) = self.index.folder.as_ref().filter(|d| d.is_dir()) {
            return Ok(folder.clone());
        }
        let name = names::unique(&names::safe(self.name), &names::taken_in(self.root));
        let folder = self.root.join(name);
        std::fs::create_dir(&folder)?;
        let site = SiteManifest {
            format: FORMAT,
            site: self.job.api.base().to_string(),
            name: self.name.to_string(),
        };
        if let Err(error) = manifest::write_json(&folder.join(SITE_FILE), &site) {
            let _ = std::fs::remove_dir(&folder);
            return Err(error);
        }
        self.index.folder = Some(folder.clone());
        Ok(folder)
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
                let home = self.site_folder()?;
                let name = names::unique(&names::safe(&title), &names::taken_in(&home));
                let folder = home.join(name);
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
                    && Some(*d) != self.index.folder.as_deref()
                    && d.file_name()
                        .is_some_and(|n| n.to_string_lossy().to_lowercase() == wanted)
            })
            .map(Path::to_path_buf)
    }

    async fn chapter(
        &mut self,
        chapter: &LibraryChapter,
        known: &HashMap<String, String>,
    ) -> std::result::Result<(), Lack> {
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

        // Nothing would come of loading all the others once more.
        if old.as_ref().is_some_and(|old| old.complete)
            && let Some(lacks) = self.still_lacks(chapter, known, &temp.0).await?
        {
            return Err(Lack::Pages {
                message: "Masih ada halaman yang tidak bisa diambil, jadi cadangan lama dibiarkan. Dicoba lagi pada pencadangan berikutnya.".into(),
                lacks,
            });
        }

        let (detail, pages) = self.pages(chapter, old.as_ref(), &temp.0).await?;
        let total = detail.pages.len();
        let complete = pages.len() == total;
        let missing = total - pages.len();
        let gone = (0..total).find(|index| !pages.contains_key(index));
        let gone = gone.map_or("", |index| &detail.pages[index].entry);
        let lacks = (at_version(&detail.id, &detail.version), gone.to_string());
        if pages.is_empty() {
            return Err(Lack::Pages {
                message: "Halaman chapter ini tidak bisa diambil dari situs.".into(),
                lacks,
            });
        }
        if !complete && old.as_ref().is_some_and(|o| o.complete) {
            return Err(Lack::Pages {
                message: format!(
                    "{missing} halaman tidak bisa diambil, jadi cadangan lama dibiarkan. Dicoba lagi pada pencadangan berikutnya."
                ),
                lacks,
            });
        }
        let incomplete = Lack::Pages {
            message: format!(
                "{missing} halaman tidak bisa diambil, jadi cadangannya belum lengkap. Dicoba lagi pada pencadangan berikutnya."
            ),
            lacks,
        };
        let entries = |pages: &[ManifestPage]| -> Vec<_> {
            pages.iter().map(|p| (p.entry.clone(), p.bytes)).collect()
        };
        let pages: Vec<ManifestPage> = pages.into_values().collect();
        if let Some(old) = old.as_ref().filter(|_| !complete)
            && old.manifest.version == detail.version
            && entries(&old.manifest.pages) == entries(&pages)
        {
            // Just as little as the last time.
            self.describe_again(chapter);
            return Err(incomplete);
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
            pages,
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
            let home = self.site_folder().unwrap_or(self.root.to_path_buf());
            put_away(&home, &aside, &target, now(self.job));
        }

        if complete {
            self.job.report(Report::BackedUp {
                home: self.home.clone(),
                chapter: detail.id,
                version: detail.version,
            });
            return Ok(());
        }
        Err(incomplete)
    }

    /// Whether the website has no such page any more. The addresses of WordPress
    /// never expire, and hosts that are gone for good often answer with a page of
    /// advertisements.
    fn is_gone(&self, error: &Error) -> bool {
        match error {
            Error::Storage(404) => true,
            Error::Storage(403) | Error::BadResponse(_) => self.job.api.is_wordpress(),
            _ => false,
        }
    }

    /// Asks only for the page that was gone the last time, if this is still the
    /// same version.
    async fn still_lacks(
        &self,
        chapter: &LibraryChapter,
        known: &HashMap<String, String>,
        temp: &Path,
    ) -> Result<Option<(String, String)>> {
        if !known.contains_key(&at_version(&chapter.id, &chapter.version)) {
            return Ok(None);
        }
        let job = self.job;
        let detail = job.online(|| job.api.library_chapter(&chapter.id)).await;
        // What else is wrong shows on the usual way.
        let Ok(detail) = detail else {
            return Ok(None);
        };
        let version = at_version(&chapter.id, &detail.version);
        let Some(entry) = known.get(&version) else {
            return Ok(None);
        };
        let Some(page) = detail.pages.iter().find(|page| page.entry == *entry) else {
            return Ok(None);
        };
        let gone = match &page.url {
            None => true,
            Some(url) => {
                let to = temp.join("periksa.part");
                let got = job.guard(job.api.get_page(url, &to)).await?;
                let got = got.and_then(|_| extension(&to));
                let _ = std::fs::remove_file(&to);
                got.is_err_and(|error| self.is_gone(&error))
            }
        };
        Ok(gone.then(|| (version, entry.clone())))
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
                    Err(error) if self.is_gone(&error) => {
                        absent.insert(index);
                    }
                    Err(Error::Storage(403)) => expired = true,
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
        let extension = extension(&part).inspect_err(|_| {
            // The chapter may be kept without this page.
            let _ = std::fs::remove_file(&part);
        })?;
        let file = format!("{stem}.{extension}");
        std::fs::rename(&part, temp.join(&file))?;
        Ok((file, bytes, copied))
    }
}

fn at_version(chapter: &str, version: &str) -> String {
    format!("{chapter}@{version}")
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

/// What an interrupted run left behind, of any site.
fn clean(root: &Path, contents: &Contents, now: i64) {
    for path in &contents.leftovers {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if let Some(original) = name.strip_prefix(ASIDE) {
            let original = path.with_file_name(original);
            match original.exists() {
                true => {
                    let manifest = manifest::read_chapter(path);
                    let site = manifest.map(|m| site::home(&m.site));
                    let index = site.and_then(|home| contents.sites.get(&home));
                    let folder = index.and_then(|index| index.folder.as_deref());
                    put_away(folder.unwrap_or(root), path, &original, now);
                }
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
