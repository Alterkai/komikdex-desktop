//! Looking at the pages of a chapter.

use komikdex_core::engine::{TILE, ViewSource, ViewWant, Viewing};

use super::*;

fn viewing(s: &Snapshot) -> Option<&Viewing> {
    s.viewing.as_ref()
}

fn listed(s: &Snapshot) -> bool {
    viewing(s).is_some_and(|v| !v.busy)
}

fn chapter(id: &str) -> Command {
    Command::OpenViewer(ViewSource::Chapter {
        site: KOMIKDEX,
        id: id.into(),
        title: "Judul Manga chapter 1".into(),
    })
}

fn first_tiles(pages: usize) -> Command {
    Command::ViewPages(ViewWant {
        width: 200,
        tiles: (0..pages).map(|page| (page, 0)).collect(),
    })
}

fn tiles(s: &Snapshot) -> Vec<(usize, u32)> {
    let tiles = viewing(s).map(|v| v.tiles.clone()).unwrap_or_default();
    tiles.iter().map(|t| (t.page, t.tile)).collect()
}

#[test]
fn a_folder_shows_what_would_be_uploaded_with_the_unreadable_in_place() {
    let bench = Bench::new(two_chapters);
    let folder = tempfile::tempdir().unwrap();
    std::fs::write(folder.path().join("10.png"), png(200, 3000, 1)).unwrap();
    std::fs::write(folder.path().join("2.jpg"), jpeg(300, 200, 90, 2)).unwrap();
    std::fs::write(folder.path().join("3.webp"), b"rusak").unwrap();
    let source = ViewSource::Folder {
        folder: folder.path().into(),
        title: "Folder".into(),
    };
    let s = bench.after(Command::OpenViewer(source), listed);
    let pages = &viewing(&s).unwrap().pages;
    let names: Vec<_> = pages.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["2.jpg", "3.webp", "10.png"]);
    assert_eq!(pages[0].size, Some((300, 200)));
    assert!(
        pages[1]
            .problem
            .as_deref()
            .unwrap()
            .contains("tidak bisa dibaca")
    );
    assert!(tiles(&s).is_empty(), "nothing was asked for yet");

    let s = bench.after(first_tiles(3), |s| tiles(s).len() == 2);
    assert_eq!(tiles(&s), [(0, 0), (2, 0)]);
    let shown = &viewing(&s).unwrap().tiles;
    assert_eq!((shown[0].width, shown[0].height), (200, 133));
    assert_eq!((shown[1].width, shown[1].height), (200, TILE));
    assert_eq!(shown[1].pixels.len(), 200 * TILE as usize * 3);

    // Scrolled further down the long page: only that stays.
    let want = ViewWant {
        width: 200,
        tiles: vec![(2, 2)],
    };
    let s = bench.after(Command::ViewPages(want), |s| tiles(s) == [(2, 2)]);
    assert_eq!(viewing(&s).unwrap().tiles[0].height, 3000 - 2 * TILE);

    bench.after(Command::CloseViewer, |s| s.viewing.is_none());
}

#[test]
fn a_chapter_downloads_only_what_is_shown_and_uses_the_backup() {
    let bench = Bench::new(two_chapters);
    bench.downloads();
    bench.after(chapter("m1-1"), listed);
    assert_eq!(bench.downloads(), 0);
    let s = bench.after(first_tiles(1), |s| tiles(s) == [(0, 0)]);
    let pages = viewing(&s).unwrap().pages.clone();
    assert_eq!(pages[0].size, Some((300, 320)));
    assert_eq!(pages[1].size, None, "not downloaded yet");
    assert_eq!(bench.downloads(), 1);
    bench.after(Command::CloseViewer, |s| s.viewing.is_none());
    // What was downloaded is not kept.
    let left = || {
        let kept = entries(bench.data.path());
        kept.iter().any(|name| name.starts_with("view-"))
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    while left() {
        assert!(Instant::now() < deadline, "the downloads stayed");
        std::thread::sleep(Duration::from_millis(10));
    }

    bench.backup();
    bench.downloads();
    bench.after(chapter("m1-1"), listed);
    let s = bench.after(first_tiles(2), |s| tiles(s).len() == 2);
    assert_eq!(viewing(&s).unwrap().pages[0].name, "a.jpg");
    assert_eq!(bench.downloads(), 0, "both are in the backup folder");

    // Without internet the copy here is shown.
    bench.after(Command::CloseViewer, |s| s.viewing.is_none());
    bench.set(|w| w.offline = true);
    let s = bench.after(chapter("m1-1"), listed);
    assert_eq!(viewing(&s).unwrap().error, None);
    assert_eq!(viewing(&s).unwrap().pages.len(), 2);
    bench.after(first_tiles(2), |s| tiles(s).len() == 2);

    let s = bench.after(chapter("m1-2"), listed);
    assert!(viewing(&s).unwrap().error.is_none(), "it has a copy too");
}

#[test]
fn pages_that_cannot_be_had_say_why_and_the_rest_show() {
    let bench = Bench::new(two_chapters);
    bench.set(|w| {
        w.library.no_url.insert("uploads/m1-1/b.webp".into());
        w.library.expired.insert("uploads/m1-1/a.jpg".into());
    });
    bench.after(chapter("m1-1"), listed);
    let s = bench.after(first_tiles(2), |s| tiles(s) == [(0, 0)]);
    let pages = &viewing(&s).unwrap().pages;
    assert!(
        pages[1]
            .problem
            .as_deref()
            .unwrap()
            .contains("tidak bisa diambil")
    );
    // The address had expired and was asked for again.
    assert_eq!(pages[0].problem, None);

    bench.set(|w| {
        w.objects.remove("uploads/m1-2/a.png");
    });
    bench.after(chapter("m1-2"), listed);
    let s = bench.after(first_tiles(1), |s| {
        viewing(s).is_some_and(|v| v.pages.first().is_some_and(|p| p.problem.is_some()))
    });
    let problem = viewing(&s).unwrap().pages[0].problem.clone().unwrap();
    assert!(problem.contains("tidak ada di penyimpanan"), "{problem}");
}

#[test]
fn a_chapter_that_cannot_be_listed_says_so() {
    let bench = Bench::new(two_chapters);
    let s = bench.after(chapter("gone"), listed);
    assert_eq!(
        viewing(&s).unwrap().error.as_deref(),
        Some("Chapter ini sudah tidak ada di situs.")
    );
    bench.set(|w| w.offline = true);
    let s = bench.after(chapter("m1-1"), |s| {
        viewing(s).is_some_and(|v| !v.busy && v.error.is_some())
    });
    assert!(
        viewing(&s)
            .unwrap()
            .error
            .as_deref()
            .unwrap()
            .contains("internet")
    );
}

#[test]
fn a_draft_gets_a_small_picture_of_its_first_readable_page() {
    let bench = Bench::new(two_chapters);
    let root = tempfile::tempdir().unwrap();
    let folder = |name: &str| {
        let path = root.path().join("Judul").join(name);
        std::fs::create_dir_all(&path).unwrap();
        path
    };
    let first = folder("Chapter 1");
    std::fs::write(first.join("1.png"), b"rusak").unwrap();
    std::fs::write(first.join("2.png"), png(300, 400, 1)).unwrap();
    std::fs::write(folder("Chapter 2").join("1.jpg"), jpeg(200, 5000, 90, 2)).unwrap();
    std::fs::write(folder("Chapter 3").join("1.jpg"), jpeg(900, 200, 90, 2)).unwrap();
    std::fs::write(folder("Chapter 4").join("1.png"), b"rusak").unwrap();
    let s = bench.after(Command::AddPaths(vec![root.path().into()]), |s| {
        s.drafts.iter().filter(|d| d.thumb.is_some()).count() == 3
    });
    for draft in &s.drafts {
        let size = draft.thumb.as_ref().map(|t| {
            assert_eq!(t.pixels.len(), (t.width * t.height * 3) as usize);
            (t.width, t.height)
        });
        let wanted = (draft.number != "4").then_some((72, 96));
        assert_eq!(size, wanted, "chapter {}", draft.number);
    }
}
