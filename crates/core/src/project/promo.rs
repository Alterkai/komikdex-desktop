//! Extra pages of a chapter: promotions at a place that differs per chapter, and
//! credits at the end.
//!
//! Where a promotion goes is random but decided by the chapter alone, so an upload
//! that is continued, repeated or sent to a second site comes out the same.

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};

use crate::engine::names::normalise;
use crate::error::{Error, PageFailure, Result};
use crate::library::preview::{self, Picture};
use crate::library::viewer::measure;
use crate::pages::PageFile;

pub const MAX_INSIDE: u8 = 2;
/// Folder of the pictures, in the data folder.
pub(crate) const DIR: &str = "promo";
/// A picture taller than this many times its width is a piece of a long strip.
const STRIP: u32 = 5;
const STRIP_PER: u32 = 2;
/// How much colours may differ in a row that counts as empty.
const FLAT: u8 = 10;
/// Mean difference below which one picture goes on in the next.
const SAME: u64 = 10;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Promo {
    pub id: u64,
    pub name: String,
    /// In [`DIR`]; a copy, so that the original may go.
    pub file: String,
    pub on: bool,
    /// Always at the end instead of at a random place.
    pub credit: bool,
    /// `None` for every title.
    pub titles: Option<Vec<String>>,
    /// The moment (Unix seconds) from which it is left out.
    pub until: Option<i64>,
}

impl Promo {
    /// Whether a chapter with these names for its title gets it.
    pub fn is_for(&self, titles: &[&str], at: i64) -> bool {
        self.on
            && self.until.is_none_or(|until| at < until)
            && self.titles.as_ref().is_none_or(|own| {
                own.iter().map(|t| normalise(t)).any(|own| {
                    !own.is_empty() && titles.iter().any(|title| normalise(title) == own)
                })
            })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Placement {
    /// How many promotions a chapter gets, at most [`MAX_INSIDE`].
    pub inside: u8,
    /// Before the first page.
    pub before: bool,
    /// After page 1 or 2.
    pub early: bool,
    /// One or two pages before the end.
    pub late: bool,
    /// After the last page.
    pub after: bool,
    /// Changed to get other places everywhere.
    pub salt: u32,
}

impl Default for Placement {
    fn default() -> Self {
        Self {
            inside: 1,
            before: false,
            early: true,
            late: true,
            after: true,
            salt: 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Spot {
    Before,
    Early,
    Late,
    After,
}

/// A promotion among the pages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Slot {
    /// How many pages come before it.
    pub at: usize,
    /// Which promotion.
    pub promo: usize,
}

/// SplitMix64. Not a crate, as its answers must never change.
struct Dice(u64);

impl Dice {
    fn new(seed: &str, salt: u32) -> Self {
        let hash = crate::hash_hex(&[seed, &salt.to_string()]);
        Self(u64::from_str_radix(&hash[..16], 16).unwrap_or_default())
    }

    fn below(&mut self, limit: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((z ^ (z >> 31)) % limit.max(1) as u64) as usize
    }

    fn shuffled<T>(&mut self, mut list: Vec<T>) -> Vec<T> {
        for last in (1..list.len()).rev() {
            list.swap(last, self.below(last + 1));
        }
        list
    }
}

fn spots(placement: &Placement, dice: &mut Dice) -> Vec<Spot> {
    let all = [
        (placement.before, Spot::Before),
        (placement.early, Spot::Early),
        (placement.late, Spot::Late),
        (placement.after, Spot::After),
    ];
    dice.shuffled(
        all.into_iter()
            .filter_map(|(on, spot)| on.then_some(spot))
            .collect(),
    )
}

/// The places a spot stands for, in random order.
fn places(spot: Spot, pages: usize, dice: &mut Dice) -> Vec<usize> {
    let inside = |at: &usize| *at > 0 && *at < pages;
    match spot {
        Spot::Before => vec![0],
        Spot::After => vec![pages],
        Spot::Early => dice.shuffled([1, 2].into_iter().filter(inside).collect()),
        Spot::Late => dice.shuffled(
            [1, 2]
                .iter()
                .filter_map(|back| pages.checked_sub(*back))
                .filter(inside)
                .collect(),
        ),
    }
}

/// Where the promotions of a chapter of so many ordinary pages go, in order.
pub fn arrange(pages: usize, promos: usize, placement: &Placement, seed: &str) -> Vec<Slot> {
    settle(pages, promos, placement, seed, |spot, dice, taken| {
        let free = |at: &usize| !taken.iter().any(|t: &(usize, u32)| t.0 == *at);
        places(spot, pages, dice)
            .into_iter()
            .find(free)
            .map(|at| (at, 0))
    })
    .into_iter()
    .map(|((at, _), promo)| Slot { at, promo })
    .collect()
}

/// `find` gives the place for a spot: how many pages come before it, and at which
/// row of the page after those.
fn settle(
    pages: usize,
    promos: usize,
    placement: &Placement,
    seed: &str,
    mut find: impl FnMut(Spot, &mut Dice, &[(usize, u32)]) -> Option<(usize, u32)>,
) -> Vec<((usize, u32), usize)> {
    let wanted = usize::from(placement.inside.min(MAX_INSIDE));
    let mut dice = Dice::new(seed, placement.salt);
    let spots = spots(placement, &mut dice);
    if promos == 0 || wanted == 0 || spots.is_empty() {
        return Vec::new();
    }
    let first = dice.below(promos);
    let mut taken = Vec::new();
    for spot in spots {
        if taken.len() == wanted {
            break;
        }
        taken.extend(find(spot, &mut dice, &taken));
    }
    // A chapter too short for the places that were chosen, or without a gap.
    if taken.is_empty() {
        taken.push((pages, 0));
    }
    taken.sort_unstable();
    taken
        .into_iter()
        .enumerate()
        .map(|(nth, place)| (place, (first + nth) % promos))
        .collect()
}

/// A picture to put in, and what it is called.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Extra {
    pub name: String,
    pub path: PathBuf,
}

/// The extra pages of one chapter as they were decided when it was started.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Inserts {
    pub promos: Vec<Extra>,
    pub credits: Vec<Extra>,
    pub placement: Placement,
    /// Says which chapter it is.
    pub seed: String,
}

impl Inserts {
    /// `None` when the chapter gets no extra pages. `titles` are all names of its
    /// title, the one it is known by here first.
    pub(crate) fn choose(
        promos: &[Promo],
        placement: Placement,
        dir: &Path,
        titles: &[&str],
        number: &str,
        at: i64,
    ) -> Option<Self> {
        let of = |credit: bool| -> Vec<Extra> {
            promos
                .iter()
                .filter(|p| p.credit == credit && p.is_for(titles, at))
                .map(|p| Extra {
                    name: p.name.clone(),
                    path: dir.join(&p.file),
                })
                .collect()
        };
        let inserts = Self {
            promos: of(false),
            credits: of(true),
            placement,
            seed: seed(titles.first().unwrap_or(&""), number),
        };
        (inserts.count() > 0).then_some(inserts)
    }

    /// How many pages it adds to a chapter.
    pub fn count(&self) -> usize {
        // More pages than any place needs.
        let promos = arrange(9, self.promos.len(), &self.placement, &self.seed);
        promos.len() + self.credits.len()
    }

    /// The pages with the extra ones among them. Reads the pictures around the
    /// places it considers, so not for the thread of the window.
    pub(crate) fn apply(&self, pages: Vec<PageFile>) -> Result<Vec<PageFile>> {
        let mut edges = Edges::new(&pages);
        let places = settle(
            pages.len(),
            self.promos.len(),
            &self.placement,
            &self.seed,
            |spot, dice, taken| edges.find(spot, dice, taken),
        );
        let mut out = Vec::with_capacity(pages.len() + places.len() + self.credits.len() + 1);
        let mut places = places.into_iter().peekable();
        let total = pages.len();
        for (index, page) in pages.into_iter().enumerate() {
            let mut from = 0;
            while let Some(((_, row), promo)) = places.next_if(|((at, _), _)| *at == index) {
                if row > from {
                    out.push(page.rows(from, Some(row)));
                    from = row;
                }
                out.push(self.promos[promo].page()?);
            }
            out.push(match from {
                0 => page,
                from => page.rows(from, None),
            });
        }
        for ((at, _), promo) in places {
            debug_assert_eq!(at, total);
            out.push(self.promos[promo].page()?);
        }
        for credit in &self.credits {
            out.push(credit.page()?);
        }
        Ok(out)
    }
}

pub fn seed(title: &str, number: &str) -> String {
    format!("{} {number}", normalise(title))
}

impl Extra {
    fn page(&self) -> Result<PageFile> {
        let meta = std::fs::metadata(&self.path).map_err(|_| {
            Error::Pages(vec![PageFailure {
                file: self.name.clone(),
                reason: "Gambar promosi ini tidak ada lagi. Hapus chapter ini dari daftar, lalu tambahkan lagi."
                    .into(),
            }])
        })?;
        Ok(PageFile {
            path: self.path.clone(),
            name: self.name.clone(),
            size: meta.len(),
            modified: meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos()),
            part: None,
        })
    }
}

/// Looks at the pictures of a chapter, so that nothing lands inside a panel of a
/// long strip.
struct Edges<'a> {
    pages: &'a [PageFile],
    strip: bool,
    /// The picture read last, as neighbours are asked for in turn.
    read: Option<(usize, Option<Picture>)>,
}

impl<'a> Edges<'a> {
    fn new(pages: &'a [PageFile]) -> Self {
        let sizes = pages.iter().filter_map(|p| measure(&p.path));
        let (mut tall, mut all) = (0, 0);
        for (width, height) in sizes {
            all += 1;
            tall += usize::from(
                u64::from(height) * u64::from(STRIP_PER) > u64::from(width) * u64::from(STRIP),
            );
        }
        Self {
            pages,
            strip: tall * 2 > all,
            read: None,
        }
    }

    fn picture(&mut self, index: usize) -> Option<&Picture> {
        if self.read.as_ref().is_none_or(|(at, _)| *at != index) {
            let data = std::fs::read(&self.pages[index].path).ok();
            self.read = Some((index, data.and_then(|data| preview::decode(&data))));
        }
        self.read.as_ref()?.1.as_ref()
    }

    fn find(
        &mut self,
        spot: Spot,
        dice: &mut Dice,
        taken: &[(usize, u32)],
    ) -> Option<(usize, u32)> {
        let total = self.pages.len();
        let places = places(spot, total, dice);
        let free = |place: &(usize, u32)| !taken.contains(place);
        if matches!(spot, Spot::Before | Spot::After) {
            return places.into_iter().map(|at| (at, 0)).find(free);
        }
        for at in places {
            if self.is_break(at) && free(&(at, 0)) {
                return Some((at, 0));
            }
        }
        if !self.strip {
            return None;
        }
        let near = match spot {
            Spot::Early => [Some(1), Some(0)],
            _ => [total.checked_sub(2), total.checked_sub(1)],
        };
        // In a single long picture both spots would mean all of it.
        let part = match (total, spot) {
            (1, Spot::Early) => (5, 45),
            (1, _) => (55, 95),
            _ => (5, 95),
        };
        near.into_iter()
            .flatten()
            .filter(|index| *index < total)
            .find_map(|index| {
                let rows = gaps(self.picture(index)?, part);
                let row = *rows.get(dice.below(rows.len()))?;
                Some((index, row)).filter(free)
            })
    }

    /// Whether a page can stand between this one and the one before.
    fn is_break(&mut self, at: usize) -> bool {
        // What cannot be read stops the upload later, with a better message.
        let Some(above) = self.picture(at - 1) else {
            return true;
        };
        let (width, end) = (above.width, above.bottom_flat());
        let last = above.rows(above.height - 1, 1);
        let Some(below) = self.picture(at) else {
            return true;
        };
        let start = below.top_flat();
        if end || start {
            return true;
        }
        if self.strip {
            return false;
        }
        let below = self.picture(at).filter(|below| below.width == width);
        let goes_on = below.is_some_and(|below| alike(&last, &below.rows(0, 1)));
        if goes_on {
            // Cut into short pieces, but a strip all the same.
            self.strip = true;
        }
        !goes_on
    }
}

fn alike(a: &[u8], b: &[u8]) -> bool {
    let off: u64 = a
        .iter()
        .zip(b)
        .map(|(a, b)| u64::from(a.abs_diff(*b)))
        .sum();
    off < SAME * a.len().max(1) as u64
}

/// All pixels of a row of RGB have about the same colour.
fn is_flat(row: &[u8]) -> bool {
    (0..3).all(|channel| {
        let values = row.iter().skip(channel).step_by(3);
        let (low, high) = values.fold((u8::MAX, 0), |(low, high), v| (low.min(*v), high.max(*v)));
        high.saturating_sub(low) <= FLAT
    })
}

impl Picture {
    fn row(&self, at: u32) -> &[u8] {
        let row = self.width as usize * 3;
        &self.pixels[at as usize * row..][..row]
    }

    /// Rows that have to be empty at an edge.
    fn margin(&self) -> u32 {
        (self.width / 60).clamp(4, 24).min(self.height)
    }

    fn bottom_flat(&self) -> bool {
        (self.height - self.margin()..self.height).all(|row| is_flat(self.row(row)))
    }

    fn top_flat(&self) -> bool {
        (0..self.margin()).all(|row| is_flat(self.row(row)))
    }
}

/// The middles of the empty stretches between two percentages of the height.
fn gaps(picture: &Picture, (from, to): (u64, u64)) -> Vec<u32> {
    let least = (picture.width / 25).max(12);
    let share = |of: u64| (u64::from(picture.height) * of / 100) as u32;
    let mut found = Vec::new();
    let mut start = None;
    for row in 0..=picture.height {
        if row < picture.height && is_flat(picture.row(row)) {
            start.get_or_insert(row);
        } else if let Some(first) = start.take() {
            let middle = first + (row - first) / 2;
            if row - first >= least && middle > share(from) && middle < share(to) {
                found.push(middle);
            }
        }
    }
    found
}

#[cfg(test)]
mod tests;
