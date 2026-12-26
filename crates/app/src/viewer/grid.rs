//! All pages of a chapter as small pictures. Offsets are from the very top.

use std::ops::Range;

use komikdex_core::engine::{ViewPage, ViewWant};

use super::Area;

/// The most a small picture takes.
pub const CELL: (f32, f32) = (136.0, 192.0);
/// The page number below it.
pub const LABEL: f32 = 24.0;
const GAP: f32 = 12.0;
/// Above the first row and below the last.
const EDGE: f32 = 16.0;
const ROW: f32 = CELL.1 + LABEL + GAP;

impl Area {
    pub fn columns(&self) -> usize {
        (((self.width + GAP) / (CELL.0 + GAP)) as usize).max(1)
    }
}

pub fn total(pages: usize, area: Area) -> f32 {
    pages.div_ceil(area.columns()) as f32 * ROW - GAP + 2.0 * EDGE
}

pub fn clamp(offset: f32, pages: usize, area: Area) -> f32 {
    offset.clamp(0.0, (total(pages, area) - area.height).max(0.0))
}

/// Where a page goes, from the left of the area and the top of the chapter.
pub fn place(page: usize, area: Area) -> (f32, f32) {
    let columns = area.columns();
    let wide = columns as f32 * (CELL.0 + GAP) - GAP;
    let left = ((area.width - wide) / 2.0).max(0.0).floor();
    let x = left + (page % columns) as f32 * (CELL.0 + GAP);
    (x, EDGE + (page / columns) as f32 * ROW)
}

/// Pages with a part between these two offsets.
fn between(from: f32, to: f32, pages: usize, area: Area) -> Range<usize> {
    let first = ((from - EDGE) / ROW).floor().max(0.0) as usize;
    let end = ((to - EDGE) / ROW).ceil().max(0.0) as usize;
    let page = |row: usize| (row * area.columns()).min(pages);
    page(first)..page(end)
}

pub fn visible(offset: f32, pages: usize, area: Area) -> Range<usize> {
    between(offset, offset + area.height, pages, area)
}

/// Moves no further than needed to have the whole page on screen.
pub fn reveal(page: usize, offset: f32, pages: usize, area: Area) -> f32 {
    let top = place(page, area).1 - EDGE;
    let least = top + ROW + EDGE - area.height;
    // The top wins where both do not fit.
    clamp(offset.max(least).min(top), pages, area)
}

/// The page some columns and rows away; it stays where there is none.
pub fn step(page: usize, columns: i32, rows: i32, pages: usize, area: Area) -> usize {
    let by = columns as isize + rows as isize * area.columns() as isize;
    match page.checked_add_signed(by) {
        Some(to) if to < pages => to,
        _ => page,
    }
}

/// The size of the picture in its cell.
pub fn fitted(page: &ViewPage) -> (f32, f32) {
    match page.size {
        Some((w, h)) if page.problem.is_none() => {
            (CELL.0, (CELL.0 * h as f32 / w as f32).clamp(1.0, CELL.1))
        }
        _ => CELL,
    }
}

/// The pixels a small picture is asked at.
pub fn pixels(area: Area) -> u32 {
    (CELL.0 * area.scale.max(0.1)).round().max(1.0) as u32
}

/// What is on screen first, then a screen below and one above, less what is there.
pub fn wants(
    pages: &[ViewPage],
    offset: f32,
    area: Area,
    there: impl Fn(usize) -> bool,
) -> ViewWant {
    let (count, screen) = (pages.len(), area.height);
    let shown = visible(offset, count, area);
    let below = visible(offset + screen, count, area);
    let above = visible(offset - screen, count, area);
    let mut tiles: Vec<(usize, u32)> = Vec::new();
    for page in shown.chain(below).chain(above) {
        if !there(page) && !tiles.contains(&(page, 0)) {
            tiles.push((page, 0));
        }
    }
    ViewWant {
        width: pixels(area),
        tiles,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Area = Area {
        width: 1000.0,
        height: 600.0,
        scale: 2.0,
    };

    fn pages(count: usize) -> Vec<ViewPage> {
        let page = |n| ViewPage {
            name: format!("{n}.png"),
            size: Some((800, 1200)),
            problem: None,
        };
        (0..count).map(page).collect()
    }

    #[test]
    fn as_many_columns_as_fit_and_at_least_one() {
        assert_eq!(AREA.columns(), 6);
        let narrow = Area {
            width: 90.0,
            ..AREA
        };
        assert_eq!(narrow.columns(), 1);
        assert_eq!(place(0, narrow).0, 0.0);
        // The last column ends inside the area, as far from its side as the first.
        let (left, right) = (place(0, AREA).0, place(5, AREA).0 + CELL.0);
        assert!((left - (AREA.width - right)).abs() <= 1.0);
        assert_eq!(place(6, AREA).0, left);
    }

    #[test]
    fn only_rows_on_screen_are_shown() {
        assert_eq!(visible(0.0, 40, AREA), 0..18);
        let end = clamp(f32::MAX, 40, AREA);
        assert_eq!(visible(end, 40, AREA).end, 40);
        assert!(visible(end, 40, AREA).start > 0);
        assert_eq!(clamp(500.0, 4, AREA), 0.0, "all of it fits");
        assert_eq!(visible(0.0, 0, AREA), 0..0);
    }

    #[test]
    fn a_page_is_brought_on_screen_whole() {
        for page in [0, 17, 18, 39] {
            let at = reveal(page, 0.0, 40, AREA);
            let (_, y) = place(page, AREA);
            assert!(y >= at && y + CELL.1 + LABEL <= at + AREA.height, "{page}");
            assert_eq!(reveal(page, at, 40, AREA), at, "it is there already");
        }
        assert_eq!(reveal(0, 0.0, 40, AREA), 0.0);
    }

    #[test]
    fn stepping_stops_at_the_ends() {
        assert_eq!(step(0, -1, 0, 40, AREA), 0);
        assert_eq!(step(0, 1, 0, 40, AREA), 1);
        assert_eq!(step(7, 0, -1, 40, AREA), 1);
        assert_eq!(step(39, 0, 1, 40, AREA), 39);
    }

    #[test]
    fn what_is_on_screen_is_asked_first_and_nothing_twice() {
        let want = wants(&pages(100), 0.0, AREA, |page| page == 1);
        assert_eq!(want.width, 272);
        assert_eq!(want.tiles[..2], [(0, 0), (2, 0)]);
        assert!(want.tiles.len() < 40, "not the whole chapter");
        let mut once = want.tiles.clone();
        once.sort_unstable();
        once.dedup();
        assert_eq!(once.len(), want.tiles.len());
    }

    #[test]
    fn a_long_strip_fills_its_cell_and_a_spread_stays_low() {
        let sized = |size| ViewPage {
            size: Some(size),
            ..pages(1).remove(0)
        };
        assert_eq!(fitted(&sized((800, 12000))), CELL);
        assert_eq!(fitted(&sized((1600, 800))), (CELL.0, CELL.0 / 2.0));
    }
}
