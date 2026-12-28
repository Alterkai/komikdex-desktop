use std::path::Path;

const DRAWN: [usize; 12] = [20, 19, 2, 0, 0, 2, 18, 20, 0, 18, 20, 0];

use image::{Rgb, RgbImage};

use super::*;
use crate::pages::list_pages;

fn all(inside: u8) -> Placement {
    Placement {
        inside,
        before: true,
        ..Placement::default()
    }
}

#[test]
fn the_same_chapter_always_gets_the_same_places() {
    let placement = Placement::default();
    let first = arrange(20, 3, &placement, "frieren 143");
    assert_eq!(first, arrange(20, 3, &placement, "frieren 143"));
    let other = |salt| arrange(20, 3, &Placement { salt, ..placement }, "frieren 143");
    assert!(
        (1..20).any(|salt| other(salt) != first),
        "another draw differs"
    );
}

/// Written down, as another answer would change chapters that are half uploaded.
#[test]
fn the_draw_never_changes_between_versions() {
    let drawn: Vec<usize> = (1..=12)
        .map(|n| arrange(20, 1, &all(1), &format!("a {n}"))[0].at)
        .collect();
    assert_eq!(drawn, DRAWN);
}

#[test]
fn promotions_only_go_to_the_places_that_are_ticked() {
    let at = |placement: Placement| -> Vec<usize> {
        let mut found: Vec<usize> = (0..200)
            .flat_map(|n| arrange(20, 2, &placement, &n.to_string()))
            .map(|slot| slot.at)
            .collect();
        found.sort_unstable();
        found.dedup();
        found
    };
    let none = Placement {
        inside: 1,
        before: false,
        early: false,
        late: false,
        after: false,
        salt: 0,
    };
    assert!(at(none).is_empty());
    assert_eq!(
        at(Placement {
            early: true,
            ..none
        }),
        [1, 2]
    );
    assert_eq!(at(Placement { late: true, ..none }), [18, 19]);
    assert_eq!(
        at(Placement {
            before: true,
            ..none
        }),
        [0]
    );
    assert_eq!(at(all(1)), [0, 1, 2, 18, 19, 20]);
    assert!(at(all(0)).is_empty());
}

#[test]
fn two_promotions_differ_and_never_share_a_place() {
    for n in 0..200 {
        let slots = arrange(3, 2, &all(2), &n.to_string());
        assert_eq!(slots.len(), 2);
        assert!(slots[0].at < slots[1].at, "{slots:?}");
        assert_ne!(slots[0].promo, slots[1].promo);
    }
    // One picture twice is what was asked for.
    assert_eq!(arrange(20, 1, &all(2), "a").len(), 2);
}

#[test]
fn a_chapter_too_short_for_the_places_gets_it_at_the_end() {
    let early = Placement {
        late: false,
        after: false,
        ..Placement::default()
    };
    assert_eq!(arrange(1, 1, &early, "a"), [Slot { at: 1, promo: 0 }]);
}

fn promo(id: u64, credit: bool) -> Promo {
    Promo {
        id,
        name: format!("P{id}"),
        file: format!("{id}.png"),
        on: true,
        credit,
        titles: None,
        until: None,
    }
}

#[test]
fn a_promotion_can_be_for_some_titles_and_for_a_time() {
    let some = Promo {
        titles: Some(vec!["Yotsuba&!".into()]),
        until: Some(100),
        ..promo(1, false)
    };
    assert!(some.is_for(&["Folder", "yotsuba"], 99));
    assert!(!some.is_for(&["yotsuba"], 100), "over");
    assert!(!some.is_for(&["Frieren"], 1));
    assert!(!some.is_for(&[""], 1));
    let nobody = Promo {
        titles: Some(vec![]),
        ..promo(1, false)
    };
    assert!(!nobody.is_for(&["a"], 1));
    assert!(
        !Promo {
            on: false,
            ..promo(1, false)
        }
        .is_for(&["a"], 1)
    );
}

struct Folder {
    pages: tempfile::TempDir,
    extra: tempfile::TempDir,
}

impl Folder {
    fn new(pages: Vec<RgbImage>) -> Self {
        let folder = Self {
            pages: tempfile::tempdir().unwrap(),
            extra: tempfile::tempdir().unwrap(),
        };
        for (n, page) in pages.iter().enumerate() {
            page.save(folder.pages.path().join(format!("{}.png", n + 1)))
                .unwrap();
        }
        for id in 1..=2 {
            let image = RgbImage::from_pixel(10, 10, Rgb([id, 0, 0]));
            image
                .save(folder.extra.path().join(format!("{id}.png")))
                .unwrap();
        }
        folder
    }

    fn apply(&self, placement: Placement, number: &str) -> Vec<PageFile> {
        let promos = [promo(1, false), promo(2, true)];
        let dir: &Path = self.extra.path();
        let inserts = Inserts::choose(&promos, placement, dir, &["A"], number, 0).unwrap();
        assert_eq!(inserts.count(), usize::from(placement.inside) + 1);
        inserts
            .apply(list_pages(self.pages.path()).unwrap().pages)
            .unwrap()
    }
}

fn names(pages: &[PageFile]) -> Vec<&str> {
    pages.iter().map(|p| p.name.as_str()).collect()
}

/// Ordinary pages with a white edge.
fn page(shade: u8) -> RgbImage {
    RgbImage::from_fn(300, 420, |x, y| match (20..400).contains(&y) {
        true => Rgb([shade, (x % 256) as u8, (y % 256) as u8]),
        false => Rgb([255; 3]),
    })
}

#[test]
fn credits_always_come_last() {
    let folder = Folder::new((0..6).map(page).collect());
    for n in 0..20 {
        let pages = folder.apply(Placement::default(), &n.to_string());
        assert_eq!(pages.len(), 8);
        assert_eq!(names(&pages).last(), Some(&"P2"));
        assert!(names(&pages).contains(&"P1"));
        assert!(pages.iter().all(|p| p.part.is_none()));
    }
}

/// Panels with noise at both sides and a gap, across the whole strip.
fn strip(height: u32, gaps: &[std::ops::Range<u32>], from: u32) -> RgbImage {
    RgbImage::from_fn(200, height, |x, y| {
        let y = y + from;
        match gaps.iter().any(|gap| gap.contains(&y)) {
            true => Rgb([255; 3]),
            false => Rgb([(x * 7 % 256) as u8, (y / 9 % 256) as u8, 40]),
        }
    })
}

const EARLY: Placement = Placement {
    inside: 1,
    before: false,
    early: true,
    late: false,
    after: false,
    salt: 0,
};

#[test]
fn a_strip_is_only_broken_in_a_gap() {
    let gap = 1500..1560;
    let gaps = std::slice::from_ref(&gap);
    let folder = Folder::new((0..3).map(|n| strip(1000, gaps, n * 1000)).collect());
    for n in 0..10 {
        let pages = folder.apply(EARLY, &n.to_string());
        assert_eq!(
            names(&pages),
            ["1.png", "2.png", "P1", "2.png", "3.png", "P2"]
        );
        assert_eq!(pages[1].part, Some((0, Some(530))));
        assert_eq!(pages[3].part, Some((530, None)));
        assert_eq!(pages[3].used((200, 1000)), (200, 470));
    }
}

#[test]
fn a_strip_without_a_gap_gets_it_at_the_end() {
    let folder = Folder::new((0..3).map(|n| strip(1000, &[], n * 1000)).collect());
    let pages = folder.apply(EARLY, "1");
    assert_eq!(names(&pages), ["1.png", "2.png", "3.png", "P1", "P2"]);
}

/// Pieces shaped like ordinary pages, but one picture goes on in the next.
#[test]
fn a_strip_cut_into_short_pieces_is_noticed() {
    let gap = 330..380;
    let gaps = std::slice::from_ref(&gap);
    let folder = Folder::new((0..5).map(|n| strip(280, gaps, n * 280)).collect());
    let pages = folder.apply(EARLY, "1");
    assert_eq!(names(&pages)[..4], ["1.png", "2.png", "P1", "2.png"]);
}

#[test]
fn one_long_strip_can_take_two() {
    let folder = Folder::new(vec![strip(4000, &[900..960, 3000..3060], 0)]);
    let both = Placement {
        inside: 2,
        late: true,
        ..EARLY
    };
    let pages = folder.apply(both, "1");
    assert_eq!(names(&pages), ["1.png", "P1", "1.png", "P1", "1.png", "P2"]);
    let parts: Vec<_> = pages.iter().filter_map(|p| p.part).collect();
    assert_eq!(parts, [(0, Some(930)), (930, Some(3030)), (3030, None)]);
}

#[test]
fn a_picture_that_is_gone_is_named() {
    let folder = Folder::new((0..3).map(page).collect());
    std::fs::remove_file(folder.extra.path().join("2.png")).unwrap();
    let promos = [promo(2, true)];
    let placement = Placement::default();
    let inserts = Inserts::choose(&promos, placement, folder.extra.path(), &["A"], "1", 0);
    let pages = list_pages(folder.pages.path()).unwrap().pages;
    let Err(Error::Pages(failed)) = inserts.unwrap().apply(pages) else {
        panic!("it cannot be uploaded without");
    };
    assert_eq!(failed[0].file, "P2");
}
