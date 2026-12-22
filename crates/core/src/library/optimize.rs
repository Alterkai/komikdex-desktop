//! Replaces heavy JPEG and PNG pages on the website with smaller WebP ones of
//! the same picture.

use std::collections::{HashMap, HashSet};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures_util::{StreamExt, stream};
use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::api::{ChapterPages, LibraryChapter, ReplaceOutcome, Replacement};
use crate::engine::is_offline;
use crate::error::{Error, Result};
use crate::library::store::{LibraryStore, Skip, now};
use crate::library::{Failed, Job, Report, label, time};
use crate::process::{self, Budget, ProcessOptions};
use crate::rules::{ImageRules, WEBP};
use crate::secret::Secret;

const BATCH: usize = 50;
const PARALLEL: usize = 4;
/// Times a chapter is redone because someone else changed its pages.
const CONFLICTS: usize = 2;
const REFRESHES: usize = 3;
/// How long the server keeps replaced files, assumed until it says so.
const KEPT_SECS: u64 = 30 * 24 * 60 * 60;

pub(crate) struct Optimize<'a> {
    pub job: &'a Job,
    pub store: LibraryStore,
    pub data_dir: PathBuf,
    pub options: ProcessOptions,
    /// True while chapters are being uploaded; they come first.
    pub uploading: watch::Receiver<bool>,
}

fn is_heavy(entry: &str) -> bool {
    let entry = entry.to_ascii_lowercase();
    [".jpg", ".jpeg", ".png"]
        .iter()
        .any(|end| entry.ends_with(end))
}

/// An animated PNG says so before its first picture. Only that one would be kept.
fn is_animated_png(data: &[u8]) -> bool {
    let mut rest = data.get(8..).unwrap_or_default();
    while let Some((head, body)) = rest.split_first_chunk::<8>() {
        let [a, b, c, d, kind @ ..] = *head;
        match &kind {
            b"acTL" => return true,
            b"IDAT" => return false,
            _ => {}
        }
        let next = u32::from_be_bytes([a, b, c, d]) as usize + 4;
        rest = body.get(next..).unwrap_or_default();
    }
    false
}

#[derive(Debug)]
pub(crate) enum Converted {
    Smaller(Vec<u8>),
    /// Too little to gain, or impossible without changing the page.
    NotWorth,
    Unreadable,
}

/// The same picture as WebP, never sliced and only scaled when wider than allowed.
pub(crate) fn convert(
    data: &[u8],
    rules: &ImageRules,
    budget: &Budget,
    cancel: &CancellationToken,
) -> Result<Converted> {
    let Ok(format @ (ImageFormat::Jpeg | ImageFormat::Png)) = image::guess_format(data) else {
        return Ok(Converted::NotWorth);
    };
    if format == ImageFormat::Png && is_animated_png(data) {
        return Ok(Converted::NotWorth);
    }
    let mut reader = ImageReader::with_format(Cursor::new(data), format);
    // The pixel check below replaces the decoder's own allocation limit.
    reader.no_limits();
    let Ok(mut decoder) = reader.into_decoder() else {
        return Ok(Converted::Unreadable);
    };
    let (raw_width, raw_height) = decoder.dimensions();
    let pixels = u64::from(raw_width) * u64::from(raw_height);
    if pixels > process::MAX_INPUT_PIXELS {
        return Ok(Converted::NotWorth);
    }
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    // The website knows about turned JPEGs only and would refuse the page.
    if format == ImageFormat::Png && orientation != Orientation::NoTransforms {
        return Ok(Converted::NotWorth);
    }
    let (width, height) = match orientation {
        Orientation::Rotate90
        | Orientation::Rotate270
        | Orientation::Rotate90FlipH
        | Orientation::Rotate270FlipH => (raw_height, raw_width),
        _ => (raw_width, raw_height),
    };
    let max_width = rules.max_width as u32;
    let size = if max_width > 0 && width > max_width {
        let scaled = f64::from(height) * f64::from(max_width) / f64::from(width);
        (max_width, (scaled.round() as u32).max(1))
    } else {
        (width, height)
    };
    if size.0 > process::WEBP_MAX_SIDE || size.1 > process::WEBP_MAX_SIDE {
        return Ok(Converted::NotWorth);
    }

    let mut estimate = decoder.total_bytes().max(pixels * 4);
    if orientation != Orientation::NoTransforms {
        estimate += pixels * 4;
    }
    if size != (width, height) {
        let resized = u64::from(size.0) * u64::from(size.1) * 4;
        estimate += resized
            + if decoder.color_type().has_alpha() {
                pixels * 4
            } else {
                0
            };
    }
    let Some(_permit) = budget.acquire(estimate, cancel) else {
        return Err(Error::Cancelled);
    };
    let Ok(mut image) = DynamicImage::from_decoder(decoder) else {
        return Ok(Converted::Unreadable);
    };
    image.apply_orientation(orientation);
    let (mut pixels, layout) = process::into_pixels(image);
    if size != (width, height) {
        pixels = match process::resize(pixels, layout, (width, height), size) {
            Ok(pixels) => pixels,
            Err(_) => return Ok(Converted::Unreadable),
        };
    }
    let Ok(encoded) = webp::Encoder::new(&pixels, layout.webp(), size.0, size.1)
        .encode_simple(false, rules.webp_quality as f32)
    else {
        return Ok(Converted::Unreadable);
    };
    let small_enough = encoded.len() as u64 * 4 <= data.len() as u64 * 3
        && encoded.len() as u64 <= rules.max_bytes.compressed;
    if !small_enough {
        return Ok(Converted::NotWorth);
    }
    let checked = ImageReader::with_format(Cursor::new(&*encoded), ImageFormat::WebP);
    Ok(match checked.into_dimensions() {
        Ok(found) if found == size => Converted::Smaller(encoded.to_vec()),
        _ => Converted::Unreadable,
    })
}

/// A converted page waiting to be sent.
#[derive(Clone)]
struct Ready {
    file: PathBuf,
    size: u64,
    saved: u64,
}

enum Prepared {
    Ready(Ready),
    NotWorth,
    Failed(&'static str),
    Expired,
    Offline,
}

/// A request whose answer never came.
struct Unconfirmed {
    pages: Vec<(String, u64)>,
}

struct Chapter<'c> {
    summary: &'c LibraryChapter,
    manga: String,
    ready: HashMap<String, Ready>,
    /// Entries not to take up again, whatever the next answer lists.
    handled: HashSet<String>,
    failures: Vec<String>,
    unconfirmed: Option<Unconfirmed>,
}

impl Optimize<'_> {
    pub async fn run(mut self, mangas: &[String]) -> Result<()> {
        let job = self.job;
        let library = job.online(|| job.api.library()).await?;
        if !library.can_optimize {
            return Err(Error::Server {
                status: 403,
                message: "Akun ini tidak boleh mengganti halaman. Minta izinnya ke admin.".into(),
                code: None,
                retry_after: None,
            });
        }
        let rules = job.online(|| job.api.rules()).await?;
        self.store.set_rules_version(&rules.version)?;
        let skipped = self.store.skip_counts(&rules.version)?;
        let todo: Vec<(&LibraryChapter, usize)> = library
            .chapters
            .iter()
            .filter(|c| mangas.contains(&c.manga_id))
            .filter_map(|c| {
                let done = skipped.get(&(c.id.clone(), c.version.clone()));
                let left = c.heavy_pages.saturating_sub(done.copied().unwrap_or(0));
                (left > 0).then_some((c, left))
            })
            .collect();
        job.report(Report::Totals {
            chapters: todo.len(),
            pages: todo.iter().map(|(_, pages)| pages).sum(),
        });

        let work = self.data_dir.join("optimize");
        // Converted pages of an earlier run are of no use.
        let _ = std::fs::remove_dir_all(&work);
        std::fs::create_dir_all(&work)?;
        let budget = Arc::new(Budget::new(self.options.memory_budget));
        let mut result = Ok(());
        for (summary, _) in todo {
            if let Err(error) = self.wait_for_uploads().await {
                result = Err(error);
                break;
            }
            let manga = library.mangas.iter().find(|m| m.id == summary.manga_id);
            let manga = manga.map_or(&summary.manga_id, |m| &m.title).clone();
            let name = label(&manga, summary.number);
            job.report(Report::Current(name.clone()));
            let mut chapter = Chapter {
                summary,
                manga,
                ready: HashMap::new(),
                handled: HashSet::new(),
                failures: Vec::new(),
                unconfirmed: None,
            };
            let done = self.chapter(&mut chapter, &work, &budget).await;
            let done = match done {
                Err(Failed::Chapter(message)) => {
                    chapter.failures.push(message);
                    Ok(())
                }
                Err(Failed::Job(error)) => Err(error),
                Ok(()) => Ok(()),
            };
            // One failure per chapter, whatever went wrong in it.
            if !chapter.failures.is_empty() {
                job.report(Report::Failure {
                    chapter: name,
                    message: chapter.failures.join("\n"),
                });
            }
            if let Err(error) = done {
                result = Err(error);
                break;
            }
            job.connected();
            job.report(Report::ChapterDone);
        }
        let _ = std::fs::remove_dir_all(&work);
        result
    }

    async fn wait_for_uploads(&mut self) -> Result<()> {
        self.job.check()?;
        if !*self.uploading.borrow() {
            return Ok(());
        }
        self.job
            .report(Report::Waiting("Menunggu unggahan selesai".into()));
        // An error means the engine is gone, which cancels the job anyway.
        let idle = self.uploading.wait_for(|busy| !*busy);
        let _ = self.job.guard(idle).await?;
        self.job.report(Report::Running);
        Ok(())
    }

    /// Learns from a freshly loaded chapter what became of an unanswered request.
    fn settle(&self, chapter: &mut Chapter<'_>, detail: &ChapterPages) -> Result<()> {
        let Some(sent) = chapter.unconfirmed.take() else {
            return Ok(());
        };
        let applied = !sent
            .pages
            .iter()
            .any(|(entry, _)| detail.pages.iter().any(|p| &p.entry == entry));
        if applied {
            self.accepted(chapter, &sent.pages);
        } else {
            self.store.not_replaced(&sent.pages)?;
        }
        Ok(())
    }

    fn accepted(&self, chapter: &mut Chapter<'_>, pages: &[(String, u64)]) {
        for (entry, saved) in pages {
            chapter.ready.remove(entry);
            chapter.handled.insert(entry.clone());
            self.job.connected();
            self.job.report(Report::Page);
            self.job.report(Report::Bytes(*saved));
        }
    }

    async fn chapter(
        &self,
        chapter: &mut Chapter<'_>,
        work: &Path,
        budget: &Arc<Budget>,
    ) -> std::result::Result<(), Failed> {
        let job = self.job;
        let id = chapter.summary.id.clone();
        let (mut conflicts, mut refreshes) = (0, 0);
        loop {
            let detail = job.online(|| job.api.library_chapter(&id)).await?;
            self.settle(chapter, &detail)?;
            let rules = job.online(|| job.api.rules()).await?;
            let entries: HashSet<&str> = detail.pages.iter().map(|p| p.entry.as_str()).collect();
            let skipped = self
                .store
                .skipped(&id, &detail.version, &entries, &rules.version)?;
            let batch: Vec<(usize, &str, &Secret)> = detail
                .pages
                .iter()
                .enumerate()
                .filter(|(_, p)| {
                    is_heavy(&p.entry)
                        && !skipped.contains(&p.entry)
                        && !chapter.handled.contains(&p.entry)
                })
                .filter_map(|(i, p)| Some((i, p.entry.as_str(), p.url.as_ref()?)))
                .take(BATCH)
                .collect();
            if batch.is_empty() {
                return Ok(());
            }

            let (expired, offline) = self
                .prepare(chapter, &detail, &batch, &rules, work, budget)
                .await?;
            if offline {
                job.wait_for_connection().await?;
                continue;
            }
            if expired {
                refreshes += 1;
                if refreshes > REFRESHES {
                    return Err(Error::Storage(403).into());
                }
                continue;
            }

            let send: Vec<(usize, String, Ready)> = batch
                .iter()
                .filter_map(|&(index, entry, _)| {
                    let ready = chapter.ready.get(entry)?.clone();
                    Some((index, entry.to_string(), ready))
                })
                .collect();
            if send.is_empty() {
                continue;
            }
            let replacements = match self.upload(&id, &send).await {
                Ok(replacements) => replacements,
                Err(error) if is_offline(&error) => {
                    job.wait_for_connection().await?;
                    continue;
                }
                Err(Error::Storage(403)) if refreshes < REFRESHES => {
                    refreshes += 1;
                    continue;
                }
                Err(error) => return Err(error.into()),
            };

            let pages: Vec<(String, u64)> = send
                .iter()
                .map(|(_, entry, ready)| (entry.clone(), ready.saved))
                .collect();
            job.check()?;
            // Recorded first: the answer may be lost although the pages changed.
            let record = |until| {
                let number = chapter.summary.number.to_string();
                self.store
                    .replaced(&id, &chapter.manga, &number, &pages, until)
            };
            record(now() + KEPT_SECS)?;
            match job.guard(job.api.replace_pages(&id, &replacements)).await? {
                Ok(ReplaceOutcome::Replaced(replaced)) => {
                    if let Some(until) = time::unix_seconds(&replaced.restorable_until) {
                        record(until)?;
                    }
                    self.accepted(chapter, &pages);
                }
                Ok(ReplaceOutcome::Changed) => {
                    self.store.not_replaced(&pages)?;
                    conflicts += 1;
                    if conflicts > CONFLICTS {
                        return Err(Failed::Chapter(
                            "Halaman chapter ini terus berubah di situs. Coba lagi nanti.".into(),
                        ));
                    }
                }
                Ok(ReplaceOutcome::Rejected(errors)) => {
                    self.store.not_replaced(&pages)?;
                    let mut any = false;
                    for error in errors {
                        let Some((_, entry, _)) = send.iter().find(|s| s.0 == error.index) else {
                            continue;
                        };
                        any = true;
                        chapter.failures.push(format!(
                            "Halaman {} ditolak: {}",
                            error.index + 1,
                            error.message
                        ));
                        chapter.handled.insert(entry.clone());
                        chapter.ready.remove(entry);
                        job.report(Report::Page);
                    }
                    if !any {
                        return Err(Failed::Chapter(
                            "Situs menolak halaman barunya. Coba lagi nanti.".into(),
                        ));
                    }
                }
                Err(error) if is_offline(&error) => {
                    chapter.unconfirmed = Some(Unconfirmed {
                        pages: pages.clone(),
                    });
                    job.wait_for_connection().await?;
                }
                Err(error) => {
                    self.store.not_replaced(&pages)?;
                    return Err(error.into());
                }
            }
        }
    }

    /// Downloads and converts the pages of `batch` that are not ready yet.
    /// Returns whether an address expired and whether the connection was lost.
    async fn prepare(
        &self,
        chapter: &mut Chapter<'_>,
        detail: &ChapterPages,
        batch: &[(usize, &str, &Secret)],
        rules: &ImageRules,
        work: &Path,
        budget: &Arc<Budget>,
    ) -> std::result::Result<(bool, bool), Failed> {
        let job = self.job;
        let todo: Vec<_> = batch
            .iter()
            .filter(|(_, entry, _)| !chapter.ready.contains_key(*entry))
            .map(|&(index, entry, url)| {
                let name = crate::hash_hex(&[&detail.id, entry]);
                let file = work.join(format!("{name}.webp"));
                let prepare = self.page(url.clone(), file, rules.clone(), budget.clone());
                async move { (index, entry, prepare.await) }
            })
            .collect();
        let parallel = self.options.threads.max(PARALLEL);
        let mut pages = stream::iter(todo).buffer_unordered(parallel);
        let (mut expired, mut offline) = (false, false);
        while let Some((index, entry, prepared)) = job.guard(pages.next()).await? {
            match prepared? {
                Prepared::Ready(ready) => {
                    job.connected();
                    chapter.ready.insert(entry.to_string(), ready);
                }
                Prepared::NotWorth => {
                    self.store.skip(&Skip {
                        entry,
                        manga_id: &detail.manga_id,
                        chapter_id: &detail.id,
                        rules: &rules.version,
                        version: &detail.version,
                    })?;
                    job.report(Report::Page);
                }
                Prepared::Failed(reason) => {
                    chapter
                        .failures
                        .push(format!("Halaman {}: {reason}", index + 1));
                    chapter.handled.insert(entry.to_string());
                    job.report(Report::Page);
                }
                Prepared::Expired => expired = true,
                Prepared::Offline => offline = true,
            }
        }
        Ok((expired, offline))
    }

    async fn page(
        &self,
        url: Secret,
        file: PathBuf,
        rules: ImageRules,
        budget: Arc<Budget>,
    ) -> Result<Prepared> {
        let source = file.with_extension("src");
        match self.job.api.get_page(&url, &source).await {
            Ok(_) => {}
            Err(Error::Storage(403)) => return Ok(Prepared::Expired),
            Err(Error::Storage(404)) => {
                return Ok(Prepared::Failed("filenya tidak ada di penyimpanan."));
            }
            Err(error) if is_offline(&error) => return Ok(Prepared::Offline),
            Err(error) => return Err(error),
        }
        let cancel = self.job.cancel.clone();
        tokio::task::spawn_blocking(move || {
            let data = std::fs::read(&source)?;
            std::fs::remove_file(&source)?;
            let _priority = process::LowPriority::new();
            Ok(match convert(&data, &rules, &budget, &cancel)? {
                Converted::Smaller(smaller) => {
                    std::fs::write(&file, &smaller)?;
                    Prepared::Ready(Ready {
                        file,
                        size: smaller.len() as u64,
                        saved: (data.len() - smaller.len()) as u64,
                    })
                }
                Converted::NotWorth => Prepared::NotWorth,
                Converted::Unreadable => Prepared::Failed("gambarnya tidak bisa dibaca."),
            })
        })
        .await
        .map_err(|e| Error::Io(std::io::Error::other(e)))?
    }

    async fn upload(&self, id: &str, send: &[(usize, String, Ready)]) -> Result<Vec<Replacement>> {
        let api = &self.job.api;
        let sizes: Vec<u64> = send.iter().map(|(_, _, ready)| ready.size).collect();
        let urls = self
            .job
            .guard(api.presign_replacements(id, &sizes))
            .await??;
        if urls.len() != send.len() {
            return Err(Error::BadResponse(
                "wrong number of upload addresses".into(),
            ));
        }
        let puts: Vec<_> = send
            .iter()
            .zip(urls)
            .map(|((index, entry, ready), target)| async move {
                api.put_page(&target.url, &ready.file, WEBP, ready.size)
                    .await?;
                Ok::<_, Error>(Replacement {
                    index: *index,
                    entry: entry.clone(),
                    key: target.key,
                })
            })
            .collect();
        let mut puts = stream::iter(puts).buffer_unordered(PARALLEL);
        let mut sent = Vec::with_capacity(send.len());
        while let Some(put) = self.job.guard(puts.next()).await? {
            sent.push(put?);
        }
        sent.sort_by_key(|r| r.index);
        Ok(sent)
    }
}

#[cfg(test)]
mod tests;
