use std::sync::Arc;

use komikdex_core::engine::{LibraryEntry, LibraryManga};
use komikdex_core::project::Version;

use super::*;

const NOW: i64 = 1_798_400_000;
const WIB: Zone = Zone(|_| 7 * 3600);

fn clock() -> Clock {
    Clock {
        now: NOW,
        zone: WIB,
    }
}

fn stage(paths: &[&str]) -> Stage {
    let version = |path: &&str| Version {
        path: path.into(),
        name: path.to_string(),
        files: 9,
        ..Default::default()
    };
    Stage {
        versions: paths.iter().map(version).collect(),
        chosen: None,
    }
}

fn chapter(number: u32, translation: &[&str], done: &[&str]) -> Chapter {
    Chapter {
        key: number.to_string(),
        number: number.to_string(),
        name: format!("Chapter {number}"),
        folder: format!("/p/A/{number}").into(),
        raw: stage(&["/raw"]),
        translation: stage(translation),
        clean: stage(&[]),
        done: stage(done),
    }
}

fn snapshot(chapters: Vec<Chapter>) -> Snapshot {
    let mut snapshot = Snapshot::default();
    snapshot.project.titles = Arc::new(vec![Title {
        name: "Yotsuba&!".into(),
        folder: "/p/A".into(),
        chapters,
        notes: Vec::new(),
    }]);
    snapshot
}

fn row(snapshot: &Snapshot) -> (Vec<ProjectChapter>, ProjectTitle) {
    let outside = Outside::new(snapshot);
    let title = &snapshot.project.titles[0];
    let mut titles = titles(&snapshot.project, &outside, " YOTSU", Some(&title.folder));
    (super::chapters(title, &outside), titles.remove(0))
}

#[test]
fn a_chapter_says_what_is_missing_and_what_is_next() {
    let mut snapshot = snapshot(vec![
        chapter(4, &[], &[]),
        chapter(3, &["/a", "/b"], &["/d3"]),
        chapter(2, &["/a"], &["/d2", "/e2"]),
        chapter(1, &["/a"], &["/d1"]),
    ]);
    let (rows, title) = row(&snapshot);
    assert_eq!(rows[0].translation.state, StepState::Missing);
    assert_eq!(rows[1].translation.text, "2 terjemahan");
    assert_eq!(
        rows[1].translation.label,
        "Chapter 3, Terjemahan: 2 versi, pilih satu"
    );
    let ready: Vec<bool> = rows.iter().map(|row| row.ready).collect();
    assert_eq!(ready, [false, true, false, true]);
    assert_eq!(rows[2].note, "Pilih hasil jadi");
    assert_eq!(title.note, "3 siap diunggah, 1 belum lengkap");
    assert!(title.chosen && title.ready);

    // The title is written differently on the site, and only one's own group counts.
    let entry = |number, mine| LibraryEntry {
        manga: "m".into(),
        number,
        mine,
        ..Default::default()
    };
    snapshot.library.chapters = Arc::new(vec![entry(1.0, true), entry(3.0, false)]);
    snapshot.library.mangas = vec![LibraryManga {
        site: KOMIKDEX,
        id: "m".into(),
        title: "YOTSUBA & !".into(),
        chapters: 2,
        pages: 0,
        backed_up: 0,
        heavy_pages: 0,
    }];
    let (rows, _) = row(&snapshot);
    assert_eq!((rows[3].ready, &*rows[3].note), (false, "Sudah tayang"));
    assert!(rows[1].ready);
    let ready = ready_keys(&snapshot);
    assert_eq!(ready, ["3"]);
}

fn ready_keys(snapshot: &Snapshot) -> Vec<String> {
    let ready = ready(&snapshot.project.titles[0], &Outside::new(snapshot));
    ready.into_iter().map(|(_, key)| key).collect()
}

#[test]
fn a_title_in_the_list_says_the_most_useful_thing() {
    let note = |chapters| row(&snapshot(chapters)).1.note;
    assert_eq!(note(vec![]), "Belum ada chapter");
    assert_eq!(note(vec![chapter(1, &[], &[])]), "Belum ada terjemahan");
    assert_eq!(note(vec![chapter(1, &["/a"], &[])]), "1 belum lengkap");
    assert_eq!(note(vec![chapter(1, &[], &["/d"])]), "1 siap diunggah");
}

#[test]
fn long_names_of_versions_keep_the_part_that_differs() {
    let names = [
        "Frieren Beyond Journey 144 v2.docx",
        "Frieren Beyond Journey 144.docx",
    ];
    assert_eq!(told_apart(&names), ["…144 v2.docx", "…144.docx"]);
    assert_eq!(told_apart(&["a é.txt", "a è.txt"]), ["a é.txt", "a è.txt"]);
    assert_eq!(
        told_apart(&["Terjemahan lama sekali.txt", "x"])[0],
        "Terjemahan lama sekali.txt"
    );
}

#[test]
fn time_since_a_change_is_told_roughly() {
    let told = |days: i64| ago(NOW - days * DAY, NOW);
    let all = [told(-1), told(0), told(1), told(29), told(95), told(800)];
    let expected = [
        "hari ini",
        "hari ini",
        "kemarin",
        "29 hari lalu",
        "3 bulan lalu",
        "2 tahun lalu",
    ];
    assert_eq!(all, expected);
}

fn promo(id: u64, name: &str) -> Promo {
    Promo {
        id,
        name: name.into(),
        file: String::new(),
        on: true,
        credit: false,
        titles: None,
        until: None,
    }
}

#[test]
fn the_last_day_is_kept_as_it_was_written() {
    let until = read_until("31/01/2027", clock()).unwrap();
    assert_eq!(until_text(until, WIB), "31/01/2027");
    let limited = Promo {
        until,
        titles: Some(vec!["Frieren".into()]),
        ..promo(1, "A")
    };
    assert_eq!(
        promo_note(&limited, clock()),
        "Hanya Frieren, sampai 31 Jan 2027"
    );
    let later = Clock {
        now: until.unwrap(),
        zone: WIB,
    };
    assert_eq!(
        promo_note(&limited, later),
        "Berakhir 31 Jan, tidak dipakai lagi"
    );
    assert_eq!(read_until(" ", clock()), Ok(None));
    assert!(read_until("besok", clock()).is_err());
    assert!(read_until("1/1/2020", clock()).is_err());
}

#[test]
fn a_sample_leaves_out_the_middle_and_shows_the_extra_pages() {
    let snapshot = snapshot(vec![chapter(1, &[], &["/d"])]);
    let examples = examples(&snapshot, None);
    assert_eq!(examples.len(), 2);
    assert_eq!(
        (examples[0].pages, &*examples[0].name),
        (9, "Yotsuba&! chapter 1")
    );
    let credit = Promo {
        credit: true,
        ..promo(2, "Kredit")
    };
    let other = Promo {
        titles: Some(vec!["Lain".into()]),
        ..promo(3, "Lain")
    };
    let promos = [promo(1, "Discord"), credit, other];
    let placement = Placement {
        late: false,
        after: false,
        ..Placement::default()
    };
    let pages = sample(&examples[0], &promos.each_ref(), &placement, NOW);
    let mut texts: Vec<&str> = pages.iter().map(|page| page.text.as_str()).collect();
    assert!([1, 2].contains(&texts.iter().position(|text| *text == "Discord").unwrap()));
    texts.retain(|text| *text != "Discord");
    assert_eq!(texts, ["1", "2", "3", "…", "8", "9", "Kredit"]);
}
