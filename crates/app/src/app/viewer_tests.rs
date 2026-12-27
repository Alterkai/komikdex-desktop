//! Looking at a chapter: all pages small, then one of them large.

use std::sync::Arc;

use komikdex_core::engine::{Thumb, ViewPage, ViewSource, ViewTile, ViewWant, Viewing};
use slint::platform::{Key, PointerEventButton, WindowEvent};

use super::*;
use crate::Viewer;

fn viewing(tiles: Vec<ViewTile>) -> Snapshot {
    let page = |n| ViewPage {
        name: format!("{n}.png"),
        size: Some((800, 1200)),
        problem: None,
    };
    Snapshot {
        viewing: Some(Viewing {
            round: 1,
            title: "A chapter 1".into(),
            pages: Arc::new((1..=60).map(page).collect()),
            tiles: Arc::new(tiles),
            ..Viewing::default()
        }),
        ..signed_in(vec![draft(1)])
    }
}

fn tile(page: usize, width: u32) -> ViewTile {
    let height = width * 3 / 2;
    ViewTile {
        page,
        tile: 0,
        width,
        height,
        pixels: Arc::new(vec![9; (width * height * 3) as usize]),
    }
}

fn wanted(harness: &Harness) -> Option<ViewWant> {
    harness.take().into_iter().rev().find_map(|c| match c {
        Command::ViewPages(want) => Some(want),
        _ => None,
    })
}

fn opened() -> (Harness, ViewWant) {
    let harness = Harness::new(signed_in(vec![draft(1)]));
    let window = harness.controller.window();
    window.global::<Actions>().invoke_preview_draft("c1".into());
    harness.draw();
    let opens = harness.take();
    assert!(
        matches!(&opens[..], [Command::OpenViewer(ViewSource::Folder { .. })]),
        "{opens:?}"
    );
    harness.apply(viewing(Vec::new()));
    let want = wanted(&harness).expect("the pages on screen");
    (harness, want)
}

#[test]
fn a_chapter_opens_with_all_pages_small_and_a_click_makes_one_large() {
    let (harness, want) = opened();
    let global = harness.controller.window().global::<Viewer>();
    assert!(global.get_grid());
    assert_eq!(global.get_counter(), "60 halaman");
    assert_eq!((want.width, want.tiles[0]), (136, (0, 0)));

    harness.apply(viewing(vec![tile(0, 136), tile(2, 136)]));
    let ready = || -> Vec<i32> {
        let cells = global.get_cells();
        cells.iter().filter(|c| c.ready).map(|c| c.page).collect()
    };
    assert_eq!(ready(), [0, 2]);
    assert_eq!(wanted(&harness), None, "the same pages are on screen");

    let cell = global.get_cells().row_data(2).unwrap();
    let position = slint::LogicalPosition::new(cell.x + 40.0, 52.0 + cell.y + 40.0);
    let button = PointerEventButton::Left;
    let window = harness.controller.window().window();
    window.dispatch_event(WindowEvent::PointerPressed { position, button });
    // A picture that arrives meanwhile does not take the click away.
    harness.apply(viewing(vec![tile(0, 136), tile(1, 136), tile(2, 136)]));
    let window = harness.controller.window().window();
    window.dispatch_event(WindowEvent::PointerReleased { position, button });
    harness.draw();
    assert!(!global.get_grid());
    assert_eq!(global.get_counter(), "Halaman 3 dari 60");
    let want = wanted(&harness).expect("the large page");
    assert!(want.width > 700, "{}", want.width);
    assert_eq!(want.tiles[0], (2, 0));

    // Back at that page, with the small pictures still there.
    harness.apply(viewing(vec![tile(2, want.width)]));
    harness.key(Key::Escape);
    assert!(global.get_grid());
    assert_eq!(ready(), [0, 1, 2]);
    let cells = global.get_cells();
    let picked: Vec<i32> = cells.iter().filter(|c| c.picked).map(|c| c.page).collect();
    assert_eq!(picked, [2]);
    let want = wanted(&harness).unwrap();
    assert_eq!((want.width, want.tiles[0]), (136, (3, 0)));

    harness.key(Key::Escape);
    assert!(harness.take().contains(&Command::CloseViewer));
}

#[test]
fn the_keyboard_walks_the_small_pages() {
    let (harness, _) = opened();
    let global = harness.controller.window().global::<Viewer>();
    harness.key(Key::RightArrow);
    for _ in 0..4 {
        harness.key(Key::DownArrow);
    }
    let cells = global.get_cells();
    let picked = cells.iter().find(|c| c.picked).expect("it is on screen");
    assert!(picked.y >= 0.0 && picked.page > 20, "{picked:?}");
    assert!(global.get_at() > 0.0);
    let want = wanted(&harness).expect("other pages came on screen");
    assert!(want.tiles.iter().any(|t| t.0 as i32 == picked.page));
    harness.key(Key::Return);
    assert!(!global.get_grid());
    let counter = format!("Halaman {} dari 60", picked.page + 1);
    assert_eq!(global.get_counter(), counter);

    // A number that is typed opens that page from both.
    harness.key(Key::Escape);
    assert!(global.invoke_jump("7".into()));
    assert!(!global.get_grid());
    assert_eq!(global.get_counter(), "Halaman 7 dari 60");
    assert!(!global.invoke_jump("61".into()));
}

#[test]
fn a_chapter_shows_the_small_picture_of_its_first_page() {
    let harness = Harness::new(signed_in(vec![draft(1), draft(2)]));
    let width = |row: usize| {
        let row = harness
            .controller
            .window()
            .global::<State>()
            .get_drafts()
            .row_data(row)
            .unwrap();
        row.thumb.size().width
    };
    assert_eq!((width(1), width(2)), (0, 0));
    let mut first = draft(1);
    first.thumb = Some(Thumb {
        width: 72,
        height: 96,
        pixels: Arc::new(vec![9; 72 * 96 * 3]),
    });
    harness.apply(signed_in(vec![first, draft(2)]));
    assert_eq!((width(1), width(2)), (72, 0));
}
