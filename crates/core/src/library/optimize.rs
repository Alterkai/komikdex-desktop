//! Replaces heavy JPEG and PNG pages on the website with smaller WebP ones of
//! the same picture. Long strips are cut into pages the way uploads are.

use std::collections::{HashMap, HashSet};
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures_util::{StreamExt, stream};
use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader};
use tokio::sync::{Semaphore, watch};
use tokio_util::sync::CancellationToken;

use crate::api::{ChapterPages, LibraryChapter, ReplaceOutcome, Replacement};
use crate::engine::{OptimizeFormat, OptimizeSettings, is_offline};
use crate::error::{Error, Result};
use crate::library::store::{LibraryStore, Skip, now, tried_under};
use crate::library::{At, Failed, Job, Report, Step, label, time};
use crate::process::{self, Budget, Layout};
use crate::rules::{ImageRules, SliceRect, WEBP, compute_slice_rects};
use crate::secret::Secret;

const BATCH: usize = 50;
/// Files the website takes in one replacement.
const MAX_FILES: usize = 200;
const PARALLEL: usize = 4;
/// Downloads at once, enough to keep the processor busy on a usual connection.
const DOWNLOADS: usize = 8;
/// Chapters at once: while one is sent, others are downloaded and converted.
const CHAPTERS: usize = 3;
/// Times a chapter is redone because someone else changed its pages.
const CONFLICTS: usize = 2;
const REFRESHES: usize = 3;
/// How long the server keeps replaced files, assumed until it says so.
const KEPT_SECS: u64 = 30 * 24 * 60 * 60;

pub(crate) struct Optimize<'a> {
    pub job: &'a Job,
    pub store: LibraryStore,
    pub data_dir: PathBuf,
    pub memory_budget: u64,
    pub pace: Arc<Pace>,
    pub settings: OptimizeSettings,
    /// True while chapters are being uploaded; they come first.
    pub uploading: watch::Receiver<bool>,
}

/// How many pages are converted at once, which can change while it goes on.
pub(crate) struct Pace {
    few: usize,
    all: usize,
    converting: Arc<Semaphore>,
    uses_all: AtomicBool,
}

impl Pace {
    pub fn new(few: usize, uses_all: bool) -> Self {
        Self::with(few, num_cpus::get(), uses_all)
    }

    fn with(few: usize, all: usize, uses_all: bool) -> Self {
        let few = few.max(1);
        let all = all.max(few);
        Self {
            few,
            all,
            converting: Arc::new(Semaphore::new(if uses_all { all } else { few })),
            uses_all: AtomicBool::new(uses_all),
        }
    }

    /// Needs the runtime. Pages that are being converted are finished first.
    pub fn set_all(&self, uses_all: bool) {
        let more = self.all - self.few;
        if self.uses_all.swap(uses_all, Ordering::Relaxed) == uses_all || more == 0 {
            return;
        }
        if uses_all {
            self.converting.add_permits(more);
            return;
        }
        let converting = self.converting.clone();
        tokio::spawn(async move {
            // Never closed.
            if let Ok(permits) = converting.acquire_many_owned(more as u32).await {
                permits.forget();
            }
        });
    }
}

pub(super) fn is_heavy(entry: &str) -> bool {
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
    /// One file, or the slices of a long strip from top to bottom.
    Smaller(Vec<Vec<u8>>),
    /// Too little to gain, or impossible without changing the page.
    NotWorth,
    Unreadable,
}

pub(super) fn saves_enough(
    before: u64,
    after: u64,
    files: usize,
    settings: &OptimizeSettings,
) -> bool {
    let kept = match files {
        1 => 100 - u64::from(settings.min_saving.min(99)),
        _ => 100,
    };
    after < before && after * 100 <= before * kept
}

/// Whether the website may and should get `files` for one of `before` bytes.
/// Cutting a strip is a gain of its own, so then any saving will do.
pub(super) fn is_worth(
    before: usize,
    files: &[Vec<u8>],
    rules: &ImageRules,
    settings: &OptimizeSettings,
) -> bool {
    let after: usize = files.iter().map(Vec::len).sum();
    saves_enough(before as u64, after as u64, files.len(), settings)
        && files
            .iter()
            .all(|f| f.len() as u64 <= rules.max_bytes.compressed)
}

/// Takes the colour out of a page that has next to none, such as a scan with a
/// faint tint. A small coloured mark is enough to leave a page alone. Returns
/// whether the page is gray now.
fn remove_tint(pixels: &mut [u8], channels: usize) -> bool {
    const TINT: u8 = 32;
    let colored = pixels
        .chunks_exact(channels)
        .filter(|p| {
            let (low, high) = (p[0].min(p[1]).min(p[2]), p[0].max(p[1]).max(p[2]));
            high - low > TINT
        })
        .count();
    if colored * channels * 10_000 > pixels.len() {
        return false;
    }
    for p in pixels.chunks_exact_mut(channels) {
        let [r, g, b] = [p[0], p[1], p[2]].map(u32::from);
        let gray = ((299 * r + 587 * g + 114 * b + 500) / 1000) as u8;
        p[..3].fill(gray);
    }
    true
}

/// Leaves `grays` even steps from black to white, so that specks around lines
/// and in the paper go and a lossless file gets small.
fn reduce_grays(pixels: &mut [u8], channels: usize, grays: u16) {
    let steps = u32::from(grays.clamp(2, 256)) - 1;
    let table: [u8; 256] = std::array::from_fn(|v| {
        let step = (v as u32 * steps + 127) / 255;
        ((step * 255 + steps / 2) / steps) as u8
    });
    for p in pixels.chunks_exact_mut(channels) {
        let gray = table[usize::from(p[0])];
        p[..3].fill(gray);
    }
}

fn encoder_config(settings: &OptimizeSettings) -> Option<webp::WebPConfig> {
    let mut config = webp::WebPConfig::new().ok()?;
    let quality = settings.quality.clamp(OptimizeSettings::MIN_QUALITY, 100);
    match settings.format {
        OptimizeFormat::Webp => {
            config.lossless = 0;
            config.alpha_compression = 1;
            config.quality = f32::from(quality);
        }
        OptimizeFormat::WebpLossless => {
            config.lossless = 1;
            config.alpha_compression = 0;
            // Here the effort; how much detail goes is `near_lossless`.
            config.quality = 75.0;
            config.near_lossless = i32::from(quality);
        }
    }
    Some(config)
}

pub(crate) fn convert(
    data: &[u8],
    rules: &ImageRules,
    settings: &OptimizeSettings,
    budget: &Budget,
    cancel: &CancellationToken,
) -> Result<Converted> {
    Ok(match shrink(data, rules, settings, budget, cancel)? {
        Converted::Smaller(small) if !is_worth(data.len(), &small, rules, settings) => {
            Converted::NotWorth
        }
        other => other,
    })
}

/// The same picture as WebP, whatever its size in bytes; cut when it is a long
/// strip, and only scaled when wider than allowed or wanted.
pub(super) fn shrink(
    data: &[u8],
    rules: &ImageRules,
    settings: &OptimizeSettings,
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
    if pixels > process::MAX_INPUT_PIXELS || decoder.total_bytes() > process::MAX_DECODED_BYTES {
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
    let max_width = match (rules.max_width as u32, settings.max_width) {
        (limit, 0) => limit,
        (0, wanted) => wanted,
        (limit, wanted) => limit.min(wanted),
    };
    let size = if max_width > 0 && width > max_width {
        let scaled = f64::from(height) * f64::from(max_width) / f64::from(width);
        (max_width, (scaled.round() as u32).max(1))
    } else {
        (width, height)
    };
    let rects = compute_slice_rects(size.0, size.1, rules);
    let too_tall = rects.iter().any(|r| r.height > process::WEBP_MAX_SIDE);
    if size.0 > process::WEBP_MAX_SIDE || too_tall || rects.len() > MAX_FILES {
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
    let channels = layout.bytes_per_pixel();
    let is_gray = settings.grays > 0 && remove_tint(&mut pixels, channels);
    let usual = encode(&pixels, layout, size.0, &rects, settings, cancel)?;
    if !is_gray || settings.grays >= 256 {
        return Ok(usual);
    }
    // Rough scans may still be smaller the usual way.
    reduce_grays(&mut pixels, channels, settings.grays);
    let exact = OptimizeSettings {
        format: OptimizeFormat::WebpLossless,
        quality: 100,
        ..*settings
    };
    let reduced = encode(&pixels, layout, size.0, &rects, &exact, cancel)?;
    Ok(match (usual, reduced) {
        (Converted::Smaller(usual), Converted::Smaller(reduced)) => {
            let bytes = |files: &[Vec<u8>]| files.iter().map(Vec::len).sum::<usize>();
            Converted::Smaller(if bytes(&reduced) < bytes(&usual) {
                reduced
            } else {
                usual
            })
        }
        (usual, _) => usual,
    })
}

/// Each of `rects` as a file of its own.
fn encode(
    pixels: &[u8],
    layout: Layout,
    width: u32,
    rects: &[SliceRect],
    settings: &OptimizeSettings,
    cancel: &CancellationToken,
) -> Result<Converted> {
    let Some(config) = encoder_config(settings) else {
        return Ok(Converted::Unreadable);
    };
    let row = width as usize * layout.bytes_per_pixel();
    let mut files = Vec::with_capacity(rects.len());
    for rect in rects {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let top = rect.top as usize * row;
        let slice = &pixels[top..top + rect.height as usize * row];
        let encoder = webp::Encoder::new(slice, layout.webp(), width, rect.height);
        let Ok(encoded) = encoder.encode_advanced(&config) else {
            return Ok(Converted::Unreadable);
        };
        let checked = ImageReader::with_format(Cursor::new(&*encoded), ImageFormat::WebP);
        match checked.into_dimensions() {
            Ok(found) if found == (width, rect.height) => files.push(encoded.to_vec()),
            _ => return Ok(Converted::Unreadable),
        }
    }
    Ok(Converted::Smaller(files))
}

/// A converted page waiting to be sent.
#[derive(Clone)]
struct Ready {
    /// With their sizes, from top to bottom.
    files: Vec<(PathBuf, u64)>,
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

/// What all chapters share.
struct Shared {
    /// Where converted pages wait.
    work: PathBuf,
    budget: Arc<Budget>,
    download: Semaphore,
    /// The website checks every new page, so it gets one chapter at a time.
    replace: Semaphore,
}

struct Chapter<'c> {
    summary: &'c LibraryChapter,
    manga: String,
    ready: HashMap<String, (Ready, At)>,
    /// Entries not to take up again, whatever the next answer lists.
    handled: HashSet<String>,
    failures: Vec<String>,
    unconfirmed: Option<Unconfirmed>,
}

impl Optimize<'_> {
    pub async fn run(self, mangas: &[String]) -> Result<()> {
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
        let tried = tried_under(&rules.version, &self.settings);
        let skipped = self.store.skip_counts(&tried)?;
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
        let shared = Shared {
            work: work.clone(),
            budget: Arc::new(Budget::new(self.memory_budget)),
            download: Semaphore::new(DOWNLOADS),
            replace: Semaphore::new(1),
        };
        let chapters: Vec<_> = todo
            .into_iter()
            .map(|(summary, _)| {
                let manga = library.mangas.iter().find(|m| m.id == summary.manga_id);
                let manga = manga.map_or(&summary.manga_id, |m| &m.title).clone();
                self.whole_chapter(summary, manga, &shared)
            })
            .collect();
        let mut chapters = stream::iter(chapters).buffer_unordered(CHAPTERS);
        let mut result = Ok(());
        while let Some(done) = chapters.next().await {
            if done.is_err() {
                result = done;
                break;
            }
        }
        // What the others were at ends here.
        drop(chapters);
        let _ = std::fs::remove_dir_all(&work);
        result
    }

    async fn whole_chapter(
        &self,
        summary: &LibraryChapter,
        manga: String,
        shared: &Shared,
    ) -> Result<()> {
        let job = self.job;
        job.wait_for_uploads(&mut self.uploading.clone()).await?;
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
        let done = self.chapter(&mut chapter, shared).await;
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
                known: false,
            });
        }
        done?;
        job.connected();
        job.report(Report::ChapterDone);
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
            // Counted as done before it leaves its step, so that nothing goes back.
            self.job.report(Report::Page);
            chapter.ready.remove(entry);
            chapter.handled.insert(entry.clone());
            self.job.connected();
            self.job.report(Report::Bytes(*saved));
        }
    }

    async fn chapter(
        &self,
        chapter: &mut Chapter<'_>,
        shared: &Shared,
    ) -> std::result::Result<(), Failed> {
        let job = self.job;
        let id = chapter.summary.id.clone();
        let (mut conflicts, mut refreshes) = (0, 0);
        loop {
            let detail = job.online(|| job.api.library_chapter(&id)).await?;
            self.settle(chapter, &detail)?;
            let rules = job.online(|| job.api.rules()).await?;
            let entries: HashSet<&str> = detail.pages.iter().map(|p| p.entry.as_str()).collect();
            let tried = tried_under(&rules.version, &self.settings);
            let skipped = self.store.skipped(&id, &detail.version, &entries, &tried)?;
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
                .prepare(chapter, &detail, &batch, &rules, shared)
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

            // What does not fit in this request goes with the next one.
            let mut files = 0;
            let send: Vec<(usize, String, Ready)> = batch
                .iter()
                .filter_map(|&(index, entry, _)| Some((index, entry, &chapter.ready.get(entry)?.0)))
                .take_while(|(_, _, ready)| {
                    files += ready.files.len();
                    files <= MAX_FILES
                })
                .map(|(index, entry, ready)| (index, entry.to_string(), ready.clone()))
                .collect();
            if send.is_empty() {
                continue;
            }
            let sending = job.at(Step::Sending, send.len());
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
            // Never closed.
            let _turn = job.guard(shared.replace.acquire()).await?;
            // Recorded first: the answer may be lost although the pages changed.
            let record = |until| {
                let number = chapter.summary.number.to_string();
                self.store
                    .replaced(&id, &chapter.manga, &number, &pages, until)
            };
            record(now() + KEPT_SECS)?;
            let answer = job.guard(job.api.replace_pages(&id, &replacements)).await?;
            drop(sending);
            match answer {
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
                        job.report(Report::Page);
                        chapter.ready.remove(entry);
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
        shared: &Shared,
    ) -> std::result::Result<(bool, bool), Failed> {
        let job = self.job;
        let todo: Vec<_> = batch
            .iter()
            .filter(|(_, entry, _)| !chapter.ready.contains_key(*entry))
            .map(|&(index, entry, url)| {
                let name = crate::hash_hex(&[&detail.id, entry]);
                let file = shared.work.join(format!("{name}.webp"));
                let prepare = self.page(url.clone(), file, rules.clone(), shared);
                async move { (index, entry, prepare.await) }
            })
            .collect();
        // Each step has its own limit.
        let mut pages = stream::iter(todo).buffer_unordered(BATCH);
        let (mut expired, mut offline) = (false, false);
        while let Some((index, entry, prepared)) = job.guard(pages.next()).await? {
            match prepared? {
                Prepared::Ready(ready) => {
                    job.connected();
                    let ready = (ready, job.at(Step::Ready, 1));
                    chapter.ready.insert(entry.to_string(), ready);
                }
                Prepared::NotWorth => {
                    self.store.skip(&Skip {
                        entry,
                        manga_id: &detail.manga_id,
                        chapter_id: &detail.id,
                        rules: &tried_under(&rules.version, &self.settings),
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
        shared: &Shared,
    ) -> Result<Prepared> {
        let source = file.with_extension("src");
        // The semaphores are never closed.
        let turn = shared.download.acquire().await;
        let fetching = self.job.at(Step::Fetching, 1);
        match self.job.api.get_page(&url, &source).await {
            Ok(_) => {}
            Err(Error::Storage(403)) => return Ok(Prepared::Expired),
            Err(Error::Storage(404)) => {
                return Ok(Prepared::Failed("filenya tidak ada di penyimpanan."));
            }
            Err(error) if is_offline(&error) => return Ok(Prepared::Offline),
            Err(error) => return Err(error),
        }
        drop((fetching, turn));
        let turn = self.pace.converting.clone().acquire_owned().await;
        let converting = self.job.at(Step::Converting, 1);
        let budget = shared.budget.clone();
        let cancel = self.job.cancel.clone();
        let settings = self.settings;
        tokio::task::spawn_blocking(move || {
            // Kept until the thread is through, even if nobody waits for it.
            let _busy = (turn, converting);
            let data = std::fs::read(&source)?;
            std::fs::remove_file(&source)?;
            let _priority = process::LowPriority::new();
            Ok(match convert(&data, &rules, &settings, &budget, &cancel)? {
                Converted::Smaller(smaller) => {
                    let mut files = Vec::with_capacity(smaller.len());
                    for (i, slice) in smaller.iter().enumerate() {
                        let file = file.with_extension(format!("{i}.webp"));
                        std::fs::write(&file, slice)?;
                        files.push((file, slice.len() as u64));
                    }
                    let size: u64 = files.iter().map(|(_, size)| size).sum();
                    Prepared::Ready(Ready {
                        files,
                        saved: data.len() as u64 - size,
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
        let files: Vec<&(PathBuf, u64)> = send.iter().flat_map(|(_, _, r)| &r.files).collect();
        let sizes: Vec<u64> = files.iter().map(|(_, size)| *size).collect();
        let urls = self
            .job
            .guard(api.presign_replacements(id, &sizes))
            .await??;
        if urls.len() != files.len() {
            return Err(Error::BadResponse(
                "wrong number of upload addresses".into(),
            ));
        }
        let mut keys = urls.iter().map(|target| target.key.clone());
        let replacements = send
            .iter()
            .map(|(index, entry, ready)| Replacement {
                index: *index,
                entry: entry.clone(),
                keys: keys.by_ref().take(ready.files.len()).collect(),
            })
            .collect();
        let puts: Vec<_> = files
            .into_iter()
            .zip(&urls)
            .map(|((file, size), target)| api.put_page(&target.url, file, WEBP, *size))
            .collect();
        let mut puts = stream::iter(puts).buffer_unordered(PARALLEL);
        while let Some(put) = self.job.guard(puts.next()).await? {
            put?;
        }
        Ok(replacements)
    }
}

#[cfg(test)]
mod tests;
