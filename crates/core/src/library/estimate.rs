//! A rough idea of how much smaller the heavy pages would get under several
//! settings, and how much of the picture would be lost: narrow bands of a few
//! pages are converted, never a whole page, so that a long strip takes no more
//! work than a short page.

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
use crate::library::preview::{Failure, Picture, decode, fetch, join};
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
    /// For each of the settings, in the page that suffers most.
    pub likeness: Vec<u16>,
}

/// What one of the settings does to a page.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Guess {
    bytes: u64,
    likeness: u16,
}

/// The likeness of a page to itself.
const SAME: u16 = 1000;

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

fn brightness(page: &Picture) -> Vec<u8> {
    let gray = |p: &[u8]| {
        let [r, g, b] = [p[0], p[1], p[2]].map(u32::from);
        ((299 * r + 587 * g + 114 * b + 500) / 1000) as u8
    };
    page.pixels.chunks_exact(3).map(gray).collect()
}

/// How alike two pictures of the same size look, by structural similarity
/// (SSIM) of small squares. Empty squares are left out: paper that stays white
/// would hide what happens to the drawing.
fn likeness(before: &Picture, after: &Picture) -> u16 {
    const SQUARE: usize = 8;
    const PIXELS: f64 = (SQUARE * SQUARE) as f64;
    const C1: f64 = 6.5025;
    const C2: f64 = 58.5225;
    /// Spread below which a square counts as empty, about 3 of 255 shades.
    const EMPTY: f64 = 9.0;

    let (a, b) = (brightness(before), brightness(after));
    let (width, height) = (before.width as usize, before.height as usize);
    let (mut total, mut squares) = (0.0, 0u32);
    for top in (0..(height + 1).saturating_sub(SQUARE)).step_by(SQUARE) {
        for left in (0..(width + 1).saturating_sub(SQUARE)).step_by(SQUARE) {
            let (mut sa, mut sb, mut saa, mut sbb, mut sab) = (0u32, 0u32, 0u32, 0u32, 0u32);
            for y in top..top + SQUARE {
                let line = y * width + left..y * width + left + SQUARE;
                for (&p, &q) in a[line.clone()].iter().zip(&b[line]) {
                    let (p, q) = (u32::from(p), u32::from(q));
                    sa += p;
                    sb += q;
                    saa += p * p;
                    sbb += q * q;
                    sab += p * q;
                }
            }
            let (ma, mb) = (f64::from(sa) / PIXELS, f64::from(sb) / PIXELS);
            let va = f64::from(saa) / PIXELS - ma * ma;
            let vb = f64::from(sbb) / PIXELS - mb * mb;
            let both = f64::from(sab) / PIXELS - ma * mb;
            if va < EMPTY && vb < EMPTY {
                continue;
            }
            total += (2.0 * ma * mb + C1) * (2.0 * both + C2)
                / ((ma * ma + mb * mb + C1) * (va + vb + C2));
            squares += 1;
        }
    }
    if squares == 0 {
        return SAME;
    }
    (total / f64::from(squares) * f64::from(SAME)).clamp(0.0, f64::from(SAME)) as u16
}

/// What each of `tries` would do to the page, about.
fn guess(
    data: &[u8],
    rules: &ImageRules,
    tries: &[OptimizeSettings],
    budget: &Budget,
    cancel: &CancellationToken,
) -> crate::error::Result<Vec<Guess>> {
    let before = data.len() as u64;
    let kept = Guess {
        bytes: before,
        likeness: SAME,
    };
    let unchanged = || vec![kept; tries.len()];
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
                    if !saves_enough(before, after, files, settings) {
                        return Ok(kept);
                    }
                    // As large as before: a narrower page loses detail too.
                    let new = join(&parts).and_then(|p| p.resized((part.width, part.height)));
                    Guess {
                        bytes: after,
                        likeness: new.map_or(0, |new| likeness(&part, &new)),
                    }
                }
                Converted::NotWorth | Converted::Unreadable => kept,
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
        likeness: vec![SAME; tries.len()],
        ..Default::default()
    };
    let start = Instant::now();
    let mut longest = Duration::ZERO;
    for data in pages {
        let begun = start.elapsed();
        if total.pages > 0 && begun + longest > time {
            break;
        }
        let guesses = guess(data, rules, tries, &budget, cancel)?;
        longest = longest.max(start.elapsed() - begun);
        total.pages += 1;
        total.before += data.len() as u64;
        for (i, guess) in guesses.into_iter().enumerate() {
            total.after[i] += guess.bytes;
            total.likeness[i] = total.likeness[i].min(guess.likeness);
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
        let guessed = guess(data, &rules, &[settings], &budget, &cancel).unwrap()[0].bytes;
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
    fn lost_detail_makes_pages_less_alike() {
        let page = decode(&jpeg(400, 600)).unwrap();
        assert_eq!(likeness(&page, &page), SAME);
        // Fine lines that a narrower page cannot hold.
        let lines = |x: u32| if x.is_multiple_of(2) { 40 } else { 220 };
        let lined = Picture {
            pixels: (0..300 * 300).flat_map(|i| [lines(i % 300); 3]).collect(),
            width: 300,
            height: 300,
        };
        let blurred = Picture {
            pixels: vec![130; 300 * 300 * 3],
            ..lined
        };
        assert!(likeness(&lined, &blurred) < 100);
        // Smaller than one square, and nothing but paper.
        let paper = |side| Picture {
            pixels: vec![255; (side * side * 3) as usize],
            width: side,
            height: side,
        };
        assert_eq!(likeness(&paper(5), &paper(5)), SAME);
        assert_eq!(likeness(&paper(50), &paper(50)), SAME);

        let guessed = |quality| {
            let settings = OptimizeSettings {
                quality,
                min_saving: 0,
                ..Default::default()
            };
            let (budget, cancel) = (Budget::new(1 << 30), CancellationToken::new());
            let rules = ImageRules::default();
            guess(&jpeg(600, 900), &rules, &[settings], &budget, &cancel).unwrap()[0].likeness
        };
        assert!(guessed(30) < guessed(95), "{} {}", guessed(30), guessed(95));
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
