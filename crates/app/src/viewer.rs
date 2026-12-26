//! Where the pages of the chapter viewer go, and what of them is needed. Pure,
//! like [`crate::view`].
//!
//! Positions are counted from a page, so they hold when sizes above it become
//! known or the window changes.

use komikdex_core::engine::{TILE, ViewPage, ViewWant, shown_height, shown_width};
use slint::{Rgb8Pixel, SharedPixelBuffer};

pub mod grid;

/// The line above every page with its number and name.
pub const HEADING: f32 = 30.0;
/// Between two pages.
const GAP: f32 = 12.0;
/// Of a page that cannot be shown.
const PROBLEM: f32 = 96.0;
/// Pages are not shown wider than this.
const WIDEST: f32 = 1000.0;
/// Height for a page of unknown size, for its width.
const GUESS: f32 = 1.4;

/// RGB pixels as the window takes them.
pub fn image(pixels: &[u8], width: u32, height: u32) -> slint::Image {
    slint::Image::from_rgb8(SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(
        pixels, width, height,
    ))
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Position {
    pub page: usize,
    /// How far down that page, as a part of its height.
    pub part: f32,
}

/// The size of the area in logical pixels, and physical pixels for each.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Area {
    pub width: f32,
    pub height: f32,
    pub scale: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Block {
    pub width: f32,
    /// Of the picture.
    pub image: f32,
    pub height: f32,
}

impl Area {
    fn column(&self) -> f32 {
        self.width.clamp(1.0, WIDEST)
    }

    /// The width in physical pixels that pages are asked at.
    fn pixels(&self) -> u32 {
        (self.column() * self.scale.max(0.1)).round().max(1.0) as u32
    }
}

pub fn blocks(pages: &[ViewPage], area: Area) -> Vec<Block> {
    let column = area.column();
    let block = |page: &ViewPage| {
        let width = page
            .size
            .map_or(column, |(natural, _)| column.min(natural as f32));
        let image = match (&page.problem, page.size) {
            (Some(_), _) => PROBLEM,
            (None, Some((w, h))) => width * h as f32 / w as f32,
            (None, None) => width * GUESS,
        };
        Block {
            width,
            image,
            height: HEADING + image + GAP,
        }
    };
    pages.iter().map(block).collect()
}

fn top_of(blocks: &[Block], page: usize) -> f32 {
    blocks.iter().take(page).map(|b| b.height).sum()
}

/// How far the position is from the very top.
pub fn offset(blocks: &[Block], at: Position) -> f32 {
    let height = blocks.get(at.page).map_or(0.0, |b| b.height);
    top_of(blocks, at.page) + at.part * height
}

pub fn total(blocks: &[Block]) -> f32 {
    blocks.iter().map(|b| b.height).sum()
}

pub fn position(blocks: &[Block], offset: f32) -> Position {
    let mut top = 0.0;
    for (page, block) in blocks.iter().enumerate() {
        if offset < top + block.height || page + 1 == blocks.len() {
            let part = ((offset - top) / block.height).clamp(0.0, 1.0);
            return Position { page, part };
        }
        top += block.height;
    }
    Position::default()
}

/// Down is positive. It stops where the last page ends, unless a jump went further.
pub fn scroll(blocks: &[Block], at: Position, by: f32, area: Area) -> Position {
    let now = offset(blocks, at);
    let end = (total(blocks) - area.height).max(0.0);
    let most = if by > 0.0 {
        end.max(now)
    } else {
        end.max(now + by)
    };
    position(blocks, (now + by).clamp(0.0, most))
}

pub fn jump(blocks: &[Block], page: usize) -> Position {
    Position {
        page: page.min(blocks.len().saturating_sub(1)),
        part: 0.0,
    }
}

/// The page that is being read: the one near the top.
pub fn current(blocks: &[Block], at: Position, area: Area) -> usize {
    let line = offset(blocks, at) + (area.height / 4.0).min(60.0);
    position(blocks, line.min((total(blocks) - 1.0).max(0.0))).page
}

/// Pages on screen, with where their top is in the area.
pub fn visible(blocks: &[Block], at: Position, area: Area) -> Vec<(usize, f32)> {
    let from = offset(blocks, at);
    let mut top = 0.0;
    let mut shown = Vec::new();
    for (page, block) in blocks.iter().enumerate() {
        if top + block.height > from && top < from + area.height {
            shown.push((page, top - from));
        }
        top += block.height;
    }
    shown
}

/// The tiles for what is on screen, then a screen below and one above.
pub fn wants(pages: &[ViewPage], blocks: &[Block], at: Position, area: Area) -> ViewWant {
    let from = offset(blocks, at);
    let screen = area.height;
    let ranges = [
        (from, from + screen),
        (from + screen, from + 2.0 * screen),
        (from - screen, from),
    ];
    let width = area.pixels();
    let mut tiles = Vec::new();
    for (start, end) in ranges {
        let mut top = 0.0;
        for (index, (page, block)) in pages.iter().zip(blocks).enumerate() {
            let image = top + HEADING;
            top += block.height;
            if top <= start || image >= end || page.problem.is_some() {
                continue;
            }
            let Some(natural) = page.size else {
                // Only downloading it tells its size.
                tiles.push((index, 0));
                continue;
            };
            let shown = shown_width(natural.0, width);
            let pixels = shown_height(natural, shown);
            let per = block.image / pixels as f32;
            let row = |at: f32| ((at - image) / per).clamp(0.0, pixels.saturating_sub(1) as f32);
            let (first, last) = (row(start) as u32 / TILE, row(end) as u32 / TILE);
            tiles.extend((first..=last).map(|tile| (index, tile)));
        }
    }
    let mut seen = std::collections::HashSet::new();
    tiles.retain(|tile| seen.insert(*tile));
    ViewWant { width, tiles }
}

/// Such as "Halaman 3 dari 38".
pub fn counter(page: usize, pages: usize) -> String {
    match pages {
        0 => String::new(),
        pages => format!("Halaman {} dari {pages}", page + 1),
    }
}

/// Such as "38 halaman".
pub fn page_count(pages: usize) -> String {
    match pages {
        0 => String::new(),
        pages => format!("{pages} halaman"),
    }
}

/// A page number as typed, counted from 0.
pub fn typed_page(text: &str, pages: usize) -> Option<usize> {
    let number: usize = text.trim().parse().ok()?;
    (1..=pages).contains(&number).then(|| number - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(size: Option<(u32, u32)>) -> ViewPage {
        ViewPage {
            name: "a.jpg".into(),
            size,
            problem: None,
        }
    }

    const AREA: Area = Area {
        width: 500.0,
        height: 400.0,
        scale: 2.0,
    };

    fn chapter() -> Vec<ViewPage> {
        let mut pages = vec![
            page(Some((1000, 1400))),
            page(Some((800, 40_000))),
            page(None),
            page(Some((200, 100))),
        ];
        pages.push(ViewPage {
            problem: Some("rusak".into()),
            ..page(None)
        });
        pages
    }

    #[test]
    fn pages_fit_the_width_and_are_never_wider_than_they_are() {
        let b = blocks(&chapter(), AREA);
        assert_eq!((b[0].width, b[0].image), (500.0, 700.0));
        assert_eq!(b[1].image, 25_000.0);
        assert_eq!(b[2].image, 700.0);
        assert_eq!((b[3].width, b[3].image), (200.0, 100.0));
        assert_eq!(b[4].image, PROBLEM);
    }

    #[test]
    fn scrolling_and_jumping_stay_within_the_chapter() {
        let pages = chapter();
        let b = blocks(&pages, AREA);
        let top = Position::default();
        assert_eq!(scroll(&b, top, -100.0, AREA), top);
        let down = scroll(&b, top, HEADING + 700.0 + GAP + 5.0, AREA);
        assert_eq!(down.page, 1);
        let end = scroll(&b, top, 1.0e9, AREA);
        assert_eq!(offset(&b, end).round(), total(&b) - AREA.height);
        // A jump shows a short last page at the top, and scrolling up leaves it.
        let last = jump(&b, 99);
        assert_eq!((last.page, current(&b, last, AREA)), (4, 4));
        assert_eq!(scroll(&b, last, 50.0, AREA), last);
        assert!(offset(&b, scroll(&b, last, -50.0, AREA)) < offset(&b, last));
    }

    #[test]
    fn a_position_holds_when_sizes_above_become_known() {
        let mut pages = chapter();
        let b = blocks(&pages, AREA);
        let at = jump(&b, 3);
        pages[2] = page(Some((100, 900)));
        let b = blocks(&pages, AREA);
        assert_eq!(current(&b, at, AREA), 3);
        assert_eq!(visible(&b, at, AREA)[0], (3, 0.0));
    }

    #[test]
    fn only_what_is_around_the_screen_is_asked_for() {
        let pages = chapter();
        let b = blocks(&pages, AREA);
        let want = wants(&pages, &b, jump(&b, 1), AREA);
        assert_eq!(want.width, 1000);
        // The strip is 800 wide, so 50 tiles of which the first screens need two.
        assert_eq!(want.tiles[0], (1, 0));
        assert!(want.tiles.len() <= 6, "{:?}", want.tiles);
        let middle = scroll(&b, jump(&b, 1), 12_000.0, AREA);
        let want = wants(&pages, &b, middle, AREA);
        assert!(
            want.tiles
                .iter()
                .all(|(page, tile)| *page == 1 && (16..=20).contains(tile))
        );
        // An unknown size asks for a download, a broken page for nothing.
        let want = wants(&pages, &b, jump(&b, 2), AREA);
        assert!(want.tiles.contains(&(2, 0)));
        assert!(!want.tiles.iter().any(|(page, _)| *page == 4));
    }

    #[test]
    fn typed_numbers_count_from_one() {
        assert_eq!(typed_page(" 3 ", 5), Some(2));
        assert_eq!(typed_page("0", 5), None);
        assert_eq!(typed_page("6", 5), None);
        assert_eq!(typed_page("tiga", 5), None);
        assert_eq!(counter(2, 38), "Halaman 3 dari 38");
    }
}
