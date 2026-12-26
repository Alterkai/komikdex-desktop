//! Tries the optimise settings on one page, to be looked at before a chapter is
//! touched.

use std::io::Cursor;
use std::path::Path;
use std::sync::{Arc, Mutex};

use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageReader};
use tokio_util::sync::CancellationToken;

use crate::api::{Api, LibraryChapter};
use crate::engine::{OptimizeSettings, Sample, SampleSide};
use crate::error::Error;
use crate::library::label;
use crate::library::optimize::{Converted, is_heavy, is_worth, shrink};
use crate::process::{self, Budget, Layout};
use crate::rules::ImageRules;
use crate::secret::Secret;

/// The part that is looked at first.
const CROP: (u32, u32) = (320, 400);
/// Most pixels handed over of a side. A longer page is cut around that part.
const SHOWN_PIXELS: u32 = 4_000_000;
/// Places looked at for the busiest part of a page, across and down.
const PLACES: (u32, u32) = (3, 7);

#[derive(Debug)]
pub(crate) enum Failure {
    /// Words for the person.
    Says(&'static str),
    Error(Error),
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Self::Error(error)
    }
}

pub(super) struct Picture {
    pub pixels: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// The upright picture as RGB.
pub(super) fn decode(data: &[u8]) -> Option<Picture> {
    let mut reader = ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .ok()?;
    reader.no_limits();
    let mut decoder = reader.into_decoder().ok()?;
    if decoder.total_bytes() > process::MAX_DECODED_BYTES {
        return None;
    }
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut image = DynamicImage::from_decoder(decoder).ok()?;
    image.apply_orientation(orientation);
    let rgb = image.into_rgb8();
    Some(Picture {
        width: rgb.width(),
        height: rgb.height(),
        pixels: rgb.into_raw(),
    })
}

/// The slices of a page under each other again.
pub(super) fn join(files: &[Vec<u8>]) -> Option<Picture> {
    let (first, rest) = files.split_first()?;
    let mut whole = decode(first)?;
    for file in rest {
        let slice = decode(file)?;
        whole.height += slice.height;
        whole.pixels.extend(slice.pixels);
    }
    Some(whole)
}

impl Picture {
    pub(super) fn resized(self, (width, height): (u32, u32)) -> Option<Self> {
        let from = (self.width, self.height);
        if from == (width, height) {
            return Some(self);
        }
        let pixels = process::resize(self.pixels, Layout::Rgb, from, (width, height)).ok()?;
        Some(Self {
            pixels,
            width,
            height,
        })
    }

    /// Scaled so that it just covers this size.
    pub(super) fn covering(self, (width, height): (u32, u32)) -> Option<Self> {
        let (w, h) = (f64::from(self.width), f64::from(self.height));
        let scale = (f64::from(width) / w).max(f64::from(height) / h);
        let side = |of: f64, least: u32| ((of * scale).round() as u32).max(least);
        self.resized((side(w, width), side(h, height)))
    }

    /// The pixels of a part of it.
    pub(super) fn part(&self, (left, top): (u32, u32), size: (u32, u32)) -> Vec<u8> {
        let row = self.width as usize * 3;
        let lines = self.pixels.chunks_exact(row);
        let lines = lines.skip(top as usize).take(size.1 as usize);
        lines
            .flat_map(|line| &line[left as usize * 3..(left + size.0) as usize * 3])
            .copied()
            .collect()
    }

    pub(super) fn rows(&self, top: u32, height: u32) -> Vec<u8> {
        let row = self.width as usize * 3;
        self.pixels[top as usize * row..(top + height) as usize * row].to_vec()
    }

    /// Where a part shows most detail; margins and flat skies say nothing.
    pub(super) fn busiest(&self, size: (u32, u32)) -> (u32, u32) {
        let place = |free: u32, at: u32, of: u32| {
            (u64::from(free) * u64::from(at) / u64::from(of - 1)) as u32
        };
        let mut best = (0, (0, 0));
        for down in 0..PLACES.1 {
            for across in 0..PLACES.0 {
                let at = (
                    place(self.width - size.0, across, PLACES.0),
                    place(self.height - size.1, down, PLACES.1),
                );
                let detail = self.detail(at, size);
                if detail > best.0 {
                    best = (detail, at);
                }
            }
        }
        best.1
    }

    fn detail(&self, (left, top): (u32, u32), (width, height): (u32, u32)) -> u64 {
        let row = self.width as usize * 3;
        (top..top + height)
            .step_by(4)
            .map(|y| {
                let start = y as usize * row + left as usize * 3;
                let line = &self.pixels[start..start + width as usize * 3];
                line.iter()
                    .zip(line.iter().skip(3))
                    .map(|(a, b)| u64::from(a.abs_diff(*b)))
                    .sum::<u64>()
            })
            .sum()
    }
}

/// Both sides of `data` under `settings`, at the same size.
fn compare(
    page: String,
    data: &[u8],
    rules: &ImageRules,
    settings: OptimizeSettings,
    budget: &Budget,
    cancel: &CancellationToken,
) -> std::result::Result<Sample, Failure> {
    let small = match shrink(data, rules, &settings, budget, cancel)? {
        Converted::Smaller(small) => small,
        Converted::NotWorth => {
            return Err(Failure::Says(
                "Halaman ini dibiarkan apa adanya. Coba halaman lain.",
            ));
        }
        Converted::Unreadable => {
            return Err(Failure::Says(
                "Gambar halaman ini tidak bisa dibaca. Coba halaman lain.",
            ));
        }
    };
    let unreadable = Failure::Says("Gambar halaman ini tidak bisa dibaca. Coba halaman lain.");
    let (Some(old), Some(mut new)) = (decode(data), join(&small)) else {
        return Err(unreadable);
    };
    let (width, height) = (new.width, new.height);
    // Shown as large as before, so that lost detail can be seen.
    new = match new.resized((old.width, old.height)) {
        Some(new) => new,
        None => return Err(unreadable),
    };
    let bytes = small.iter().map(Vec::len).sum();
    let size = (CROP.0.min(old.width), CROP.1.min(old.height));
    let at = old.busiest(size);
    let shown = (SHOWN_PIXELS / old.width).clamp(size.1, old.height);
    let top = (at.1 + size.1 / 2).saturating_sub(shown / 2);
    let top = top.min(old.height - shown);
    let side = |picture: &Picture, bytes: usize, width, height| SampleSide {
        bytes: bytes as u64,
        width,
        height,
        crop_width: old.width,
        crop_height: shown,
        crop: picture.rows(top, shown),
    };
    Ok(Sample {
        page,
        settings,
        before: side(&old, data.len(), old.width, old.height),
        after: side(&new, bytes, width, height),
        middle: (at.0 + size.0 / 2, at.1 - top + size.1 / 2),
        replaces: is_worth(data.len(), &small, rules, &settings),
        slices: small.len(),
    })
}

/// Downloads a page by way of `file`.
pub(super) async fn fetch(
    api: &Api,
    url: &Secret,
    file: &Path,
) -> std::result::Result<Vec<u8>, Failure> {
    match api.get_page(url, file).await {
        Ok(_) => {}
        Err(Error::Storage(404)) => {
            return Err(Failure::Says(
                "File halaman ini tidak ada di penyimpanan. Coba halaman lain.",
            ));
        }
        Err(error) => return Err(error.into()),
    }
    let data = std::fs::read(file).map_err(Error::Io)?;
    let _ = std::fs::remove_file(file);
    Ok(data)
}

/// The page looked at last, so that another try of it needs no download.
#[derive(Clone, Default)]
pub(crate) struct Kept(Arc<Mutex<Option<Page>>>);

#[derive(Clone)]
struct Page {
    chapter: String,
    version: String,
    round: usize,
    name: String,
    data: Arc<Vec<u8>>,
    rules: ImageRules,
}

impl Kept {
    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Page>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn forget(&self) {
        *self.lock() = None;
    }
}

/// The `nth` page to look at, going through the chapters before going deeper
/// into one. Starts in the middle: first pages are often covers.
async fn page(
    api: &Api,
    chapters: &[(String, LibraryChapter)],
    nth: usize,
    work: &Path,
    kept: &Kept,
) -> std::result::Result<Page, Failure> {
    const NOTHING: Failure = Failure::Says("Tidak ada halaman yang bisa dicoba.");
    let Some((manga, chapter)) = chapters.get(nth % chapters.len().max(1)) else {
        return Err(NOTHING);
    };
    let round = nth / chapters.len();
    let known = kept.lock().clone();
    if let Some(page) = known
        .filter(|p| p.chapter == chapter.id && p.version == chapter.version && p.round == round)
    {
        return Ok(page);
    }
    let detail = api.library_chapter(&chapter.id).await?;
    let heavy: Vec<_> = detail
        .pages
        .iter()
        .enumerate()
        .filter(|(_, p)| is_heavy(&p.entry))
        .filter_map(|(i, p)| Some((i, p.url.as_ref()?)))
        .collect();
    let Some(&(index, url)) = heavy.get((heavy.len() / 2 + round) % heavy.len().max(1)) else {
        return Err(NOTHING);
    };
    let rules = api.rules().await?;
    std::fs::create_dir_all(work).map_err(Error::Io)?;
    let data = fetch(api, url, &work.join("page")).await?;
    let page = Page {
        chapter: chapter.id.clone(),
        version: chapter.version.clone(),
        round,
        name: format!("{}, halaman {}", label(manga, chapter.number), index + 1),
        data: Arc::new(data),
        rules,
    };
    *kept.lock() = Some(page.clone());
    Ok(page)
}

pub(crate) async fn run(
    api: &Api,
    // With the titles of their mangas.
    chapters: Vec<(String, LibraryChapter)>,
    settings: OptimizeSettings,
    nth: usize,
    work: &Path,
    kept: Kept,
    cancel: CancellationToken,
) -> std::result::Result<Sample, Failure> {
    let page = tokio::select! {
        () = cancel.cancelled() => return Err(Error::Cancelled.into()),
        page = page(api, &chapters, nth, work, &kept) => page?,
    };
    let sample = tokio::task::spawn_blocking(move || {
        let _priority = process::LowPriority::new();
        // One page at a time, so it may take what it needs.
        let budget = Budget::new(u64::MAX);
        compare(
            page.name,
            &page.data,
            &page.rules,
            settings,
            &budget,
            &cancel,
        )
    });
    sample
        .await
        .map_err(|e| Error::Io(std::io::Error::other(e)))?
}

pub(crate) type Outcome = std::result::Result<Arc<Sample>, Failure>;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_images::{jpeg, png, webp, with_orientation};

    fn sample(data: &[u8], settings: OptimizeSettings) -> std::result::Result<Sample, Failure> {
        let (budget, cancel) = (Budget::new(1 << 30), CancellationToken::new());
        compare(
            String::new(),
            data,
            &ImageRules::default(),
            settings,
            &budget,
            &cancel,
        )
    }

    #[test]
    fn both_sides_show_the_same_part_at_the_same_size() {
        let settings = OptimizeSettings {
            max_width: 400,
            ..Default::default()
        };
        let s = sample(&png(800, 1200), settings).unwrap();
        assert_eq!((s.before.width, s.before.height), (800, 1200));
        assert_eq!((s.after.width, s.after.height), (400, 600));
        assert_eq!((s.before.crop_width, s.before.crop_height), (800, 1200));
        assert!((160..=640).contains(&s.middle.0) && (200..=1000).contains(&s.middle.1));
        assert_eq!(s.before.crop.len(), s.after.crop.len());
        let off: u64 = (s.before.crop.iter().zip(&s.after.crop))
            .map(|(a, b)| u64::from(a.abs_diff(*b)))
            .sum();
        assert!(off / (s.before.crop.len() as u64) < 4, "{off}");
    }

    #[test]
    fn a_strip_is_compared_whole() {
        let s = sample(&png(400, 2000), OptimizeSettings::default()).unwrap();
        assert_eq!((s.after.width, s.after.height, s.slices), (400, 2000, 4));
        assert!(s.replaces);
    }

    #[test]
    fn a_very_long_page_is_cut_around_the_part_worth_seeing() {
        let s = sample(&png(1000, 9000), OptimizeSettings::default()).unwrap();
        assert_eq!((s.before.crop_width, s.before.crop_height), (1000, 4000));
        assert_eq!(s.before.crop.len(), 1000 * 4000 * 3);
        assert_eq!(s.after.crop.len(), s.before.crop.len());
        assert!((200..=3800).contains(&s.middle.1), "{:?}", s.middle);
    }

    #[test]
    fn a_small_and_a_turned_page_fit() {
        let s = sample(&jpeg(100, 60), OptimizeSettings::default()).unwrap();
        assert_eq!((s.after.crop_width, s.after.crop_height), (100, 60));
        let turned = with_orientation(jpeg(600, 400), 6);
        let s = sample(&turned, OptimizeSettings::default()).unwrap();
        assert_eq!((s.before.width, s.before.height), (400, 600));
        assert_eq!((s.after.width, s.after.height), (400, 600));
    }

    #[test]
    fn says_when_there_is_nothing_to_compare() {
        for data in [webp(400, 400), b"rusak".to_vec()] {
            let failed = sample(&data, OptimizeSettings::default());
            assert!(matches!(failed, Err(Failure::Says(_))));
        }
    }
}
