//! A rough idea of how much smaller the heavy pages would get under several
//! settings: narrow bands of a few pages are converted, never a whole page, so
//! that a long strip takes no more work than a short page.

use std::io::Cursor;
use std::path::Path;
use std::time::{Duration, Instant};

use futures_util::future::try_join_all;
use image::codecs::png::PngEncoder;
use image::{ExtendedColorType, ImageEncoder, ImageReader};
use tokio_util::sync::CancellationToken;

use crate::api::{Api, LibraryChapter};
use crate::engine::OptimizeSettings;
use crate::error::Error;
use crate::library::optimize::{Converted, is_heavy, saves_enough, shrink};
use crate::library::preview::{Failure, Picture, decode, fetch};
use crate::process::{self, Budget};
use crate::rules::{ImageRules, compute_slice_rects};

const PAGES: usize = 4;
/// How long the calculation may take, downloads aside. On a slow computer fewer
/// pages are looked at.
const TIME: Duration = Duration::from_millis(1500);
const MEMORY: u64 = 256 << 20;
/// Bands taken from a page, and the pixels they have together.
const BANDS: u32 = 12;
const PIXELS: u32 = 320_000;

/// What was found out about the sampled pages, in bytes.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Measured {
    pub pages: usize,
    pub before: u64,
    /// For each of the settings; a page that would stay counts as it is.
    pub after: Vec<u64>,
}

/// Which heavy pages to look at, as (chapter, how many heavy pages before it):
/// evenly spread, so that long chapters weigh more.
fn places(heavy: &[usize]) -> Vec<(usize, usize)> {
    let total: usize = heavy.iter().sum();
    let count = total.min(PAGES);
    (0..count)
        .filter_map(|i| {
            let mut left = (2 * i + 1) * total / (2 * count);
            for (chapter, pages) in heavy.iter().enumerate() {
                if left < *pages {
                    return Some((chapter, left));
                }
                left -= pages;
            }
            None
        })
        .collect()
}

/// Evenly spread bands of the page under each other.
fn bands(page: &Picture) -> Picture {
    let rows = (PIXELS / page.width).max(BANDS * 16).min(page.height);
    let row = page.width as usize * 3;
    let mut pixels = Vec::with_capacity(rows as usize * row);
    for band in 0..BANDS {
        let (from, to) = (rows * band / BANDS, rows * (band + 1) / BANDS);
        // What is left out is shared out between the bands.
        let top = (page.height - rows) * band / (BANDS - 1) + from;
        let start = top as usize * row;
        pixels.extend_from_slice(&page.pixels[start..start + (to - from) as usize * row]);
    }
    Picture {
        pixels,
        width: page.width,
        height: rows,
    }
}

/// How much there is to draw: the differences between neighbours, over every
/// second pixel. File sizes roughly follow it, and bands may miss the busy parts.
fn detail(page: &Picture) -> f64 {
    let row = page.width as usize * 3;
    let mut sum = 0u64;
    for (y, line) in page.pixels.chunks_exact(row).enumerate().skip(1).step_by(2) {
        let above = &page.pixels[(y - 1) * row..y * row];
        for x in (4..row).step_by(6) {
            sum += u64::from(line[x].abs_diff(above[x]));
            sum += u64::from(line[x].abs_diff(line[x - 3]));
        }
    }
    // Even empty paper takes a little.
    sum as f64 / 2.0 + page.pixels.len() as f64 / 12.0
}

/// About how many bytes each of `tries` would leave of the page.
fn guess(
    data: &[u8],
    rules: &ImageRules,
    tries: &[OptimizeSettings],
    budget: &Budget,
    cancel: &CancellationToken,
) -> crate::error::Result<Vec<u64>> {
    let before = data.len() as u64;
    let unchanged = || vec![before; tries.len()];
    let size = ImageReader::new(Cursor::new(data)).with_guessed_format();
    let Some((width, height)) = size.ok().and_then(|r| r.into_dimensions().ok()) else {
        return Ok(unchanged());
    };
    let pixels = u64::from(width) * u64::from(height);
    if pixels > process::MAX_INPUT_PIXELS {
        return Ok(unchanged());
    }
    let page = {
        let Some(_permit) = budget.acquire(pixels * 6, cancel) else {
            return Err(Error::Cancelled);
        };
        let Some(page) = decode(data) else {
            return Ok(unchanged());
        };
        let part = bands(&page);
        let share = detail(&page) / detail(&part);
        (part, share, (page.width, page.height))
    };
    let (part, share, (width, height)) = page;
    let files = compute_slice_rects(width, height, rules).len();
    let mut png = Vec::new();
    let written = PngEncoder::new(&mut png).write_image(
        &part.pixels,
        part.width,
        part.height,
        ExtendedColorType::Rgb8,
    );
    if written.is_err() {
        return Ok(unchanged());
    }
    tries
        .iter()
        .map(|settings| {
            Ok(match shrink(&png, rules, settings, budget, cancel)? {
                Converted::Smaller(parts) => {
                    let bytes: usize = parts.iter().map(Vec::len).sum();
                    let after = (bytes as f64 * share) as u64;
                    if saves_enough(before, after, files, settings) {
                        after
                    } else {
                        before
                    }
                }
                Converted::NotWorth | Converted::Unreadable => before,
            })
        })
        .collect()
}

/// The file of a heavy page, unless it is missing.
async fn download(
    api: &Api,
    chapter: &LibraryChapter,
    nth: usize,
    file: &Path,
) -> Result<Option<Vec<u8>>, Failure> {
    let detail = api.library_chapter(&chapter.id).await?;
    let urls: Vec<_> = detail
        .pages
        .iter()
        .filter(|p| is_heavy(&p.entry))
        .filter_map(|p| p.url.as_ref())
        .collect();
    let Some(url) = urls.get(nth % urls.len().max(1)) else {
        return Ok(None);
    };
    match fetch(api, url, file).await {
        Ok(data) => Ok(Some(data)),
        // Missing files say nothing about the others.
        Err(Failure::Says(_)) => Ok(None),
        Err(failure) => Err(failure),
    }
}

/// One page after the other, for as long as the next one should still fit in
/// `time`. The first is always looked at.
fn measure(
    pages: &[Vec<u8>],
    rules: &ImageRules,
    tries: &[OptimizeSettings],
    time: Duration,
    cancel: &CancellationToken,
) -> crate::error::Result<Measured> {
    let budget = Budget::new(MEMORY);
    let mut total = Measured {
        after: vec![0; tries.len()],
        ..Default::default()
    };
    let start = Instant::now();
    let mut longest = Duration::ZERO;
    for data in pages {
        let begun = start.elapsed();
        if total.pages > 0 && begun + longest > time {
            break;
        }
        let after = guess(data, rules, tries, &budget, cancel)?;
        longest = longest.max(start.elapsed() - begun);
        total.pages += 1;
        total.before += data.len() as u64;
        for (sum, bytes) in total.after.iter_mut().zip(after) {
            *sum += bytes;
        }
    }
    Ok(total)
}

pub(crate) async fn run(
    api: &Api,
    chapters: Vec<LibraryChapter>,
    tries: Vec<OptimizeSettings>,
    work: &Path,
    cancel: CancellationToken,
) -> Result<Measured, Failure> {
    std::fs::create_dir_all(work).map_err(Error::Io)?;
    let rules = api.rules().await?;
    let heavy: Vec<usize> = chapters.iter().map(|c| c.heavy_pages).collect();
    let mut places = places(&heavy);
    // Time may run out, and the middle says most about the rest.
    let middle = places.len() / 2;
    places.rotate_left(middle);
    let downloads = places.iter().enumerate().map(|(i, &(chapter, nth))| {
        let (chapter, file) = (&chapters[chapter], work.join(i.to_string()));
        async move { download(api, chapter, nth, &file).await }
    });
    let pages = tokio::select! {
        () = cancel.cancelled() => return Err(Error::Cancelled.into()),
        pages = try_join_all(downloads) => pages?,
    };
    let pages: Vec<Vec<u8>> = pages.into_iter().flatten().collect();
    if pages.is_empty() {
        return Err(Failure::Says("Tidak ada halaman yang bisa dihitung."));
    }
    // One thread at its usual priority: it is short, and someone is waiting.
    tokio::task::spawn_blocking(move || measure(&pages, &rules, &tries, TIME, &cancel))
        .await
        .map_err(|e| Error::Io(std::io::Error::other(e)))?
        .map_err(Failure::Error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::optimize::convert;
    use crate::test_images::jpeg;

    #[test]
    fn pages_are_spread_over_the_chapters() {
        assert_eq!(places(&[]), []);
        assert_eq!(places(&[0, 2]), [(1, 0), (1, 1)]);
        assert_eq!(places(&[30, 0, 30]), [(0, 7), (0, 22), (2, 7), (2, 22)]);
        // A long chapter gets most of them.
        let long = places(&[2, 100, 2]);
        assert_eq!(long.len(), PAGES);
        assert!(long.iter().all(|p| p.0 == 1));
    }

    /// The guess against converting everything, in percent of the old size.
    fn off(data: &[u8], settings: OptimizeSettings) -> f64 {
        let (budget, cancel) = (Budget::new(1 << 30), CancellationToken::new());
        let rules = ImageRules::default();
        let guessed = guess(data, &rules, &[settings], &budget, &cancel).unwrap()[0];
        let real = match convert(data, &rules, &settings, &budget, &cancel).unwrap() {
            Converted::Smaller(files) => files.iter().map(Vec::len).sum(),
            _ => data.len(),
        };
        (guessed as f64 - real as f64).abs() * 100.0 / data.len() as f64
    }

    #[test]
    fn the_guess_is_near_what_comes_out() {
        let grays = OptimizeSettings::default();
        let plain = OptimizeSettings { grays: 0, ..grays };
        let narrow = OptimizeSettings {
            max_width: 400,
            ..grays
        };
        for (width, height) in [(600, 900), (500, 6000), (400, 150)] {
            let page = jpeg(width, height);
            for settings in [grays, plain, narrow] {
                let off = off(&page, settings);
                assert!(off < 12.0, "{width}×{height} {settings:?}: {off}");
            }
        }
        assert_eq!(off(b"rusak", grays), 0.0);
    }

    #[test]
    fn a_slow_computer_looks_at_fewer_pages() {
        let page = jpeg(300, 300);
        let pages = vec![page.clone(), page.clone(), page.clone()];
        let run = |time| {
            let (rules, cancel) = (ImageRules::default(), CancellationToken::new());
            let tries = [OptimizeSettings::default()];
            measure(&pages, &rules, &tries, time, &cancel).unwrap()
        };
        let all = run(Duration::from_secs(60));
        assert_eq!((all.pages, all.before), (3, 3 * page.len() as u64));
        let one = run(Duration::ZERO);
        assert_eq!((one.pages, one.before), (1, page.len() as u64));
    }
}
