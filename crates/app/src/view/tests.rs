use std::path::PathBuf;

use komikdex_core::PageFailure;
use komikdex_core::engine::GroupRef;
use komikdex_core::schedule::{Gap, Schedule, WallTime, Zone};

use super::*;

fn manga(id: &str) -> MangaRef {
    MangaRef {
        id: id.into(),
        title: format!("Judul {id}"),
    }
}

fn target(site: SiteId, manga: MangaMatch) -> DraftTarget {
    DraftTarget {
        site,
        manga,
        group: Some(1),
        problems: Vec::new(),
    }
}

fn komikdex() -> Site {
    Site {
        groups: vec![GroupRef {
            id: 1,
            name: "Tim A".into(),
        }],
        account: Account::SignedIn { name: "a".into() },
        ..Site::komikdex()
    }
}

fn draft(id: ChapterId, series: &str, number: &str) -> Draft {
    Draft {
        id,
        folder: PathBuf::from(format!("/manga/{series}/Chapter {number}")),
        guessed_series: series.into(),
        targets: vec![target(KOMIKDEX, MangaMatch::Found(manga(series)))],
        number: number.into(),
        title: String::new(),
        extras: 0,
        pages: 20,
        bytes: 3 * 1024 * 1024 + 200 * 1024,
        plan: Plan::Now,
        publish: Some(Publish::Now),
        own_time: false,
        thumb: None,
        problems: Vec::new(),
        warnings: Vec::new(),
    }
}

fn snapshot(drafts: Vec<Draft>) -> Snapshot {
    Snapshot {
        drafts,
        sites: vec![komikdex()],
        ..Default::default()
    }
}

fn keys(list: &DraftList) -> Vec<String> {
    list.rows
        .iter()
        .map(|row| {
            if row.header {
                row.series.to_string()
            } else {
                row.key.to_string()
            }
        })
        .collect()
}

#[test]
fn drafts_are_grouped_by_series_and_sorted_by_number() {
    let snap = snapshot(vec![
        draft(1, "B", "10"),
        draft(2, "A", "1"),
        draft(3, "B", "9"),
    ]);
    let list = drafts(&snap, &mut Memory::default());
    assert_eq!(keys(&list), ["B", "c3", "c1", "A", "c2"]);
    assert_eq!(list.start, [3, 1, 2]);
    assert_eq!(list.rows[0].count, "2 chapter");
    assert_eq!(list.rows[0].manga, "Judul B");
    assert_eq!(list.rows[0].group, "Tim A");
    assert_eq!(list.rows[1].meta, "20 hlm, 3,2 MB");
    assert_eq!(list.rows[1].folder, "Chapter 9");
    assert_eq!(list.first_problem, None);
}

#[test]
fn problems_come_first_and_are_not_uploaded() {
    let mut broken = draft(2, "A", "");
    broken.problems = vec![Problem::NoNumber];
    let snap = snapshot(vec![draft(1, "A", "1"), broken]);
    let list = drafts(&snap, &mut Memory::default());
    assert_eq!(keys(&list), ["A", "c2", "c1"]);
    assert_eq!(list.start, [1]);
    assert_eq!(list.check, 1);
    assert_eq!(list.first_problem, Some((1, "c2".to_string())));
    assert_eq!(list.rows[1].problem, "Nomor chapter belum diisi");
    assert!(list.rows[1].bad_number && !list.rows[1].can_tick);
}

#[test]
fn unticked_chapters_stay_but_are_not_uploaded() {
    let snap = snapshot(vec![draft(1, "A", "1"), draft(2, "A", "2")]);
    let mut memory = Memory::default();
    memory.unticked.insert(1);
    let list = drafts(&snap, &mut memory);
    assert_eq!(list.start, [2]);
    assert!(!list.rows[1].ticked && list.rows[1].can_tick);
}

#[test]
fn rows_do_not_move_while_a_field_is_edited() {
    let mut memory = Memory::default();
    let before = snapshot(vec![draft(1, "A", "1"), draft(2, "A", "2")]);
    drafts(&before, &mut memory);

    memory.editing = true;
    // The second is retyped to sort first, and a new folder arrives.
    let mut bad = draft(2, "A", "x");
    bad.problems = vec![Problem::BadNumber];
    let after = snapshot(vec![draft(1, "A", "1"), bad, draft(3, "A", "0")]);
    assert_eq!(keys(&drafts(&after, &mut memory)), ["A", "c1", "c2", "c3"]);

    memory.editing = false;
    assert_eq!(keys(&drafts(&after, &mut memory)), ["A", "c2", "c3", "c1"]);
}

#[test]
fn an_unmatched_series_asks_for_a_manga_on_its_header() {
    let mut unsure = draft(1, "A", "1");
    unsure.targets[0].manga = MangaMatch::Unsure(vec![manga("x")]);
    unsure.targets[0].problems = vec![Problem::NoManga];
    unsure.problems = vec![Problem::NoManga];
    let list = drafts(&snapshot(vec![unsure]), &mut Memory::default());
    assert_eq!(list.rows[0].manga_state, MangaState::Choose);
    assert_eq!(list.first_problem.map(|(row, _)| row), Some(0));
    assert_eq!(list.groups.values().next(), Some(&vec![1]));
}

#[test]
fn a_search_still_running_is_nothing_to_check_yet() {
    let mut searching = draft(1, "A", "1");
    searching.targets[0].manga = MangaMatch::Searching;
    searching.targets[0].problems = vec![Problem::NoManga];
    searching.problems = vec![Problem::NoManga];
    let list = drafts(&snapshot(vec![searching]), &mut Memory::default());
    assert_eq!(list.rows[0].manga_state, MangaState::Searching);
    assert_eq!(list.check, 0);
    assert!(list.start.is_empty());
}

fn queued(id: ChapterId, state: QueuedState) -> Queued {
    Queued {
        id,
        chapter: id,
        site: KOMIKDEX,
        folder: PathBuf::from("/x"),
        manga: manga("A"),
        number: id.to_string(),
        title: String::new(),
        group: "Tim A".into(),
        pages: 38,
        state,
        publish: Publish::Now,
        late: false,
        exists: false,
    }
}

fn failed(pages: usize) -> QueuedState {
    QueuedState::Failed {
        message: "Gagal mengirim.".into(),
        pages: (0..pages)
            .map(|i| PageFailure {
                file: format!("{i}.png"),
                reason: "rusak".into(),
            })
            .collect(),
        can_retry: true,
    }
}

#[test]
fn queue_states_are_said_in_words() {
    let state = |s| queue_item(&queued(1, s), false, false, Clock::default());
    let processing = state(QueuedState::Processing {
        done: 19,
        total: 38,
    });
    assert_eq!(processing.state, "Menyiapkan gambar 19/38");
    assert_eq!(processing.progress, 0.25);
    let uploading = state(QueuedState::Uploading {
        done: 19,
        total: 38,
    });
    assert_eq!(uploading.state, "Mengunggah 19/38");
    assert_eq!(uploading.progress, 0.75);
    assert_eq!(state(QueuedState::Finishing).state, "Menunggu situs");
    assert_eq!(state(QueuedState::Done).state, "Sudah tayang");
    assert_eq!(processing.heading, "Judul A chapter 1");
    assert_eq!(processing.sub, "Tim A, 38 halaman");
}

#[test]
fn failed_pages_are_listed_only_when_opened() {
    let closed = queue_item(&queued(1, failed(2)), false, false, Clock::default());
    assert!(closed.has_pages && !closed.expanded && closed.pages.is_empty());
    let open = queue_item(&queued(1, failed(2)), false, true, Clock::default());
    assert_eq!(open.pages, "0.png: rusak\n1.png: rusak");
}

#[test]
fn finished_chapters_stay_below_the_rest() {
    let snap = Snapshot {
        queue: vec![
            queued(1, QueuedState::Done),
            queued(2, failed(0)),
            queued(3, QueuedState::Waiting),
        ],
        ..Default::default()
    };
    let keys: Vec<_> = queue(&snap, &Memory::default())
        .into_iter()
        .map(|item| item.key)
        .collect();
    assert_eq!(keys, ["c2", "c3", "c1"]);
}

#[test]
fn overall_line() {
    let list = vec![
        queued(1, QueuedState::Done),
        queued(2, QueuedState::Done),
        queued(3, QueuedState::Uploading { done: 1, total: 38 }),
        queued(4, QueuedState::Waiting),
        queued(5, failed(0)),
    ];
    let line = |queue: &[Queued], paused, left| {
        let snap = Snapshot {
            queue: queue.to_vec(),
            paused,
            ..snapshot(Vec::new())
        };
        overall(&snap, left, 0)
    };
    assert_eq!(
        line(&list, false, None),
        "Mengunggah 3 dari 4, 1 chapter gagal"
    );
    assert_eq!(
        line(&list[..4], false, Some(Duration::from_secs(240))),
        "Mengunggah 3 dari 4, sisa sekitar 4 menit"
    );
    assert_eq!(
        line(&list[..4], true, None),
        "Dijeda, 2 chapter belum diunggah"
    );
    assert_eq!(line(&list[..2], false, None), "Semua sudah tayang");
    assert_eq!(line(&[], false, None), "");
}

#[test]
fn work_counts_preparing_and_sending() {
    let list = [
        queued(1, QueuedState::Processing { done: 8, total: 38 }),
        queued(2, QueuedState::Uploading { done: 8, total: 38 }),
        queued(3, failed(0)),
    ];
    assert_eq!(work(&list), (8 + 46, 68 + 30));
}

#[test]
fn closing_matters_only_while_something_runs() {
    let mut snap = Snapshot {
        queue: vec![queued(1, QueuedState::Waiting)],
        ..Default::default()
    };
    assert!(running(&snap));
    snap.paused = true;
    assert!(!running(&snap));
    snap.queue = vec![queued(1, failed(0))];
    assert!(!running(&snap));
    assert_eq!(uploads_left(&snap, KOMIKDEX), 1);
}

#[test]
fn search_states() {
    let mut state = Search::default();
    let none: &[MangaRef] = &[];
    assert_eq!(
        search(&state, KOMIKDEX, "", none).status,
        "Ketik judul manga."
    );
    assert_eq!(search(&state, KOMIKDEX, "", &[manga("a")]).results.len(), 1);
    assert_eq!(search(&state, KOMIKDEX, "one", none).status, "Mencari…");
    state.query = "one".into();
    assert_eq!(
        search(&state, KOMIKDEX, "one ", none).status,
        "Tidak ketemu. Coba kata lain."
    );
    state.results = vec![manga("a")];
    assert_eq!(search(&state, KOMIKDEX, "one", none).results.len(), 1);
    assert!(
        search(&state, KOMIKDEX, "onf", none).results.is_empty(),
        "stale"
    );
    state.error = Some("Tidak bisa terhubung.".into());
    assert!(search(&state, KOMIKDEX, "one", none).failed);
}

#[test]
fn a_title_equal_to_the_series_name_is_not_repeated() {
    let mut same = draft(1, "Blue Lock", "1");
    same.targets[0].manga = MangaMatch::Found(MangaRef {
        id: "b".into(),
        title: "blue lock".into(),
    });
    let list = drafts(&snapshot(vec![same]), &mut Memory::default());
    assert_eq!(list.rows[0].manga, "");
    assert_eq!(list.rows[0].manga_state, MangaState::Found);
}

#[test]
fn the_header_names_the_group_of_the_whole_series() {
    let header = |groups: [Option<i64>; 2]| {
        let mut list = vec![draft(1, "A", "1"), draft(2, "A", "2")];
        list[0].targets[0].group = groups[0];
        list[1].targets[0].group = groups[1];
        let mut snap = snapshot(list);
        snap.sites[0].groups.push(GroupRef {
            id: 2,
            name: "Tim B".into(),
        });
        let rows = drafts(&snap, &mut Memory::default()).rows;
        (rows[0].group.to_string(), rows[0].group_unset)
    };
    assert_eq!(header([Some(2), Some(2)]), ("Tim B".into(), false));
    assert_eq!(header([Some(1), Some(2)]), ("Beragam".into(), false));
    assert_eq!(header([None, None]), ("Pilih grup".into(), true));
    assert_eq!(header([Some(1), None]), ("Beragam".into(), true));
}

#[test]
fn an_account_without_any_group_is_told_so() {
    let mut lone = draft(1, "A", "1");
    lone.targets[0].group = None;
    lone.problems = vec![Problem::NoGroup];
    let mut snap = snapshot(vec![lone]);
    snap.sites[0].account = Account::SignedIn { name: "a".into() };
    snap.sites[0].groups = Vec::new();

    // Offline or still loading: the groups are not known yet.
    let list = drafts(&snap, &mut Memory::default());
    assert_eq!(list.rows[1].problem, "Grup belum dipilih");
    assert!(!list.no_group);

    snap.sites[0].groups_known = true;
    let list = drafts(&snap, &mut Memory::default());
    assert_eq!(
        list.rows[1].problem,
        "Akunmu belum tergabung di grup mana pun"
    );
    assert!(list.no_group);
}

const WIB: Zone = Zone(|_| 7 * 3600);

/// Thursday 24 December 2026, 10.00 there.
fn clock() -> Clock {
    let now = WIB.to_unix(WallTime::new(2026, 12, 24, 10, 0).unwrap());
    Clock { now, zone: WIB }
}

#[test]
fn the_queue_says_what_became_of_a_chapter() {
    let now = clock().now;
    let show = |state: QueuedState, publish, late| {
        let mut chapter = queued(1, state);
        (chapter.publish, chapter.late) = (publish, late);
        queue_item(&chapter, false, false, clock())
    };
    let tomorrow = Publish::At(now + 33 * 3600);
    let cases = [
        (Publish::Now, "Sudah tayang", false),
        (Publish::Draft, "Tersimpan sebagai draf", true),
        (tomorrow, "Terjadwal, Jumat 25 Des 19.00", true),
        // Its time came while the window was open.
        (Publish::At(now - 1), "Sudah tayang", false),
    ];
    for (publish, state, unpublished) in cases {
        let item = show(QueuedState::Done, publish, false);
        assert_eq!((item.state.as_str(), item.on_site), (state, unpublished));
        assert_eq!(item.message, "");
    }
    let late = show(QueuedState::Done, Publish::Now, true);
    assert_eq!(late.state, "Sudah tayang");
    assert!(late.message.contains("langsung ditayangkan"));

    let waiting = show(QueuedState::Waiting, tomorrow, false);
    assert!(
        waiting.sub.starts_with("Terbit Jumat 25 Des 19.00, "),
        "{}",
        waiting.sub
    );
    assert!(
        show(QueuedState::Waiting, Publish::Draft, false)
            .sub
            .starts_with("Jadi draf, ")
    );

    let mut list = vec![queued(1, QueuedState::Done), queued(2, QueuedState::Done)];
    let line = |queue: &[Queued]| {
        let snap = two_sites(Vec::new(), queue.to_vec());
        overall(&snap, None, now)
    };
    assert_eq!(line(&list), "Semua sudah tayang");
    list[1].publish = Publish::Draft;
    assert_eq!(line(&list), "Semua sudah diunggah");
}

#[test]
fn a_schedule_shows_on_the_header_and_on_every_chapter() {
    let first = WallTime::new(2026, 12, 26, 19, 0).unwrap();
    let plan = Plan::Schedule(Schedule {
        first,
        gap: Gap::Days(1),
    });
    let mut list = vec![draft(1, "A", "1"), draft(2, "A", "2"), draft(3, "B", "1")];
    for d in &mut list[..2] {
        d.plan = plan;
        d.publish = Some(Publish::At(WIB.to_unix(first)));
    }
    list[1].own_time = true;
    list[1].problems = vec![Problem::TimePassed];
    let mut memory = Memory {
        clock: clock(),
        ..Default::default()
    };
    let rows = drafts(&snapshot(list), &mut memory).rows;
    let texts: Vec<_> = rows
        .iter()
        .map(|r| (r.time.as_str(), r.scheduled))
        .collect();
    assert_eq!(
        texts,
        [
            ("Terjadwal", true),
            // Problems come first.
            ("Sabtu 26 Des 19.00", true),
            ("Sabtu 26 Des 19.00", true),
            ("Sekarang", false),
            ("Atur waktu", false),
        ]
    );
    assert!(rows[1].own_time && rows[1].bad_time && !rows[1].can_tick);
    assert_eq!(rows[1].problem, "Waktu terbitnya sudah lewat");
    assert!(!rows[2].own_time && !rows[2].bad_time && rows[2].ticked);
}

#[test]
fn a_chapter_the_website_has_already_links_to_it() {
    let failed = QueuedState::Failed {
        message: "Sudah ada.".into(),
        pages: Vec::new(),
        can_retry: false,
    };
    let mut chapter = queued(1, failed);
    assert!(!queue_item(&chapter, false, false, clock()).on_site);
    chapter.exists = true;
    let item = queue_item(&chapter, false, false, clock());
    assert!(item.on_site && !item.finished);
}

fn blog() -> Site {
    Site {
        id: 1,
        name: "Blogku".into(),
        address: "blog.com".into(),
        wordpress: true,
        ..komikdex()
    }
}

/// To both sites.
fn twice(id: ChapterId, number: &str) -> Draft {
    let mut twice = draft(id, "A", number);
    twice
        .targets
        .push(target(1, MangaMatch::Found(manga("wp"))));
    twice
}

fn two_sites(drafts: Vec<Draft>, queue: Vec<Queued>) -> Snapshot {
    Snapshot {
        sites: vec![komikdex(), blog()],
        queue,
        ..snapshot(drafts)
    }
}

#[test]
fn several_sites_have_rows_below_the_header() {
    let snap = two_sites(vec![twice(1, "1"), twice(2, "2")], Vec::new());
    let list = drafts(&snap, &mut Memory::default());
    let [header, here, there, ..] = &list.rows[..] else {
        panic!()
    };
    assert!(header.many && header.manga.is_empty() && !header.grouped);
    assert!(here.site && here.ticked && here.can_tick);
    assert_eq!(
        (here.series.as_str(), here.manga.as_str()),
        ("KomikDex", "Judul A")
    );
    assert_eq!(
        (there.series.as_str(), there.manga.as_str()),
        ("Blogku", "Judul wp")
    );
    assert_eq!([&here.key, &there.key].map(|key| site_of_key(key)), [0, 1]);
    assert_eq!(list.rows.len(), 5);

    // The last site stays, and the rows keep their keys.
    let mut single = snap.clone();
    for d in &mut single.drafts {
        d.targets.remove(0);
    }
    let after = drafts(&single, &mut Memory::default());
    assert!(!after.rows[1].ticked && after.rows[1].can_tick);
    assert!(after.rows[2].ticked && !after.rows[2].can_tick);
    let keys = |list: &DraftList| list.rows.iter().map(|r| r.key.clone()).collect::<Vec<_>>();
    assert_eq!(keys(&after), keys(&list));
}

#[test]
fn problems_name_the_site_they_are_on() {
    let mut unsure = twice(1, "1");
    unsure.targets[1].manga = MangaMatch::Unsure(Vec::new());
    unsure.targets[1].problems = vec![Problem::NoManga];
    unsure.problems = vec![Problem::NoManga];
    let mut there = twice(2, "2");
    there.targets[0].problems = vec![Problem::AlreadyExists];
    let mut out = twice(3, "3");
    out.targets[1].problems = vec![Problem::SignedOut];
    out.problems = vec![Problem::SignedOut];
    let snap = two_sites(vec![unsure, there, out], Vec::new());
    let list = drafts(&snap, &mut Memory::default());
    let row = |id| {
        let key = chapter_key(id);
        list.rows.iter().find(|row| row.key == key).unwrap()
    };
    assert_eq!(row(1).problem, "Manga di Blogku belum dipilih");
    assert_eq!(
        row(2).warning,
        "Sudah ada di KomikDex, jadi hanya diunggah ke Blogku"
    );
    assert!(row(2).problem.is_empty() && row(2).can_tick);
    assert_eq!(row(3).problem, "Kamu belum masuk ke Blogku");
    // Its button is on the row of the site.
    let (at, key) = list.first_problem.clone().unwrap();
    assert_eq!(list.rows[at].key, key.as_str());
    assert_eq!(list.rows[at].series, "Blogku");
}

fn for_site(id: ChapterId, chapter: ChapterId, state: QueuedState) -> Queued {
    Queued {
        chapter,
        site: 1,
        group: String::new(),
        ..queued(id, state)
    }
}

#[test]
fn a_chapter_for_two_sites_is_one_group_in_the_queue() {
    let mut snap = two_sites(
        Vec::new(),
        vec![
            queued(1, QueuedState::Done),
            for_site(2, 1, failed(0)),
            queued(3, QueuedState::Waiting),
            for_site(4, 3, QueuedState::Waiting),
            queued(5, QueuedState::Waiting),
        ],
    );
    let rows = queue(&snap, &Memory::default());
    let keys: Vec<&str> = rows.iter().map(|row| row.key.as_str()).collect();
    assert_eq!(keys, ["g1", "c1", "c2", "g3", "c3", "c4", "c5"]);
    assert!(rows[0].head && rows[1].part && !rows[1].last && rows[2].last);
    assert_eq!(rows[2].site, "Blogku");
    assert_eq!(rows[6].sub, "KomikDex, Tim A, 38 halaman");
    assert_eq!(queued_behind(&snap, "g1"), [1, 2]);
    assert_eq!(queued_behind(&snap, "c4"), [4]);
    assert_eq!(
        overall(&snap, None, 0),
        "Mengunggah 1 dari 2, 1 chapter gagal"
    );

    // One site waits for its account, the other goes on.
    snap.sites[1].account = Account::SignedOut { reason: None };
    let rows = queue(&snap, &Memory::default());
    assert_eq!(rows[4].state, "Menunggu giliran");
    assert_eq!(rows[5].state, "Belum masuk");
    assert!(rows[5].signed_out && running(&snap));
    // Nothing is left for the other one.
    snap.queue = vec![
        queued(1, QueuedState::Done),
        for_site(2, 1, QueuedState::Waiting),
    ];
    assert_eq!(
        overall(&snap, None, 0),
        "Masuk dulu ke Blogku, 1 chapter belum diunggah"
    );
    assert!(!running(&snap) && !can_pause(&snap));
    snap.sites[1] = Site {
        offline: true,
        ..blog()
    };
    assert_eq!(
        queue(&snap, &Memory::default())[2].state,
        "Menunggu koneksi"
    );
}

#[test]
fn a_session_that_ended_elsewhere_is_told() {
    let mut snap = two_sites(Vec::new(), Vec::new());
    assert_eq!(notice(&snap), None);
    let reason = Some("Masuk lagi.".into());
    snap.sites[1].account = Account::SignedOut { reason };
    assert_eq!(notice(&snap), Some(("Blogku: Masuk lagi.".into(), true)));
}
