//! An imitated engine with realistic data, for development and screenshots.

use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use komikdex_core::PageFailure;
use komikdex_core::engine::{
    AccessState, Account, Adding, AddingTitle, AutoBackup, BackupPlan, BackupTrouble, ChapterId,
    Command, Draft, DraftTarget, Engine, Estimate, Every, GroupRef, JobSteps, KOMIKDEX, Library,
    LibraryEntry, LibraryFailure, LibraryJob, LibraryJobKind, LibraryJobState, LibraryManga,
    Lookup, MangaKey, MangaMatch, MangaRef, Network, OnChange, OptimizeSettings, OptimizedChapter,
    Outdated, Problem, Queued, QueuedState, Removed, RepairState, Request, Sample, SampleSide,
    SaveProblem, Sends, Site, SiteBackup, SiteId, Snapshot, TILE, Thumb, TitleInfo, Update,
    UpdateState, ViewAs, ViewPage, ViewSource, ViewTile, Viewing, shown_height, shown_width,
};
use komikdex_core::schedule::{self, Gap, Plan, Publish, Schedule, WallTime, Zone};
use komikdex_core::update::UpdateError;

#[path = "demo/project.rs"]
mod project;
pub const FRIEREN_FOLDER: &str = "D:\\Manga\\Proyek\\Frieren: Beyond Journey's End";

const TICK: Duration = Duration::from_millis(120);

const TITLES: &[&str] = &[
    "Frieren: Beyond Journey's End",
    "Dungeon Meshi",
    "Spy x Family",
    "Sakamoto Days",
    "Chainsaw Man",
    "Kaiju No. 8",
    "The Apothecary Diaries",
    "Blue Lock",
    "One Punch Man",
    "Mob Psycho 100",
    "Vinland Saga",
    "Witch Hat Atelier",
];

struct Demo {
    snapshot: Snapshot,
    next_id: ChapterId,
    /// Ticks left until the pretend browser approval.
    approval: u32,
    /// The site it is for.
    approving: SiteId,
    /// Ticks left until a site that is being added answers.
    looking: u32,
    /// Ticks left until a search answers.
    searching: u32,
    /// Ticks left until dropped folders are read.
    scanning: u32,
    added: Vec<PathBuf>,
    /// Of the scene.
    name: String,
}

pub struct DemoEngine {
    demo: Mutex<Demo>,
    wake: Condvar,
    on_change: OnChange,
}

pub fn manga(title: &str) -> MangaRef {
    MangaRef {
        id: title.to_lowercase().replace(' ', "-"),
        title: title.into(),
    }
}

fn draft(id: ChapterId, series: &str, number: &str, pages: usize) -> Draft {
    Draft {
        id,
        folder: PathBuf::from(format!(
            "Komik/{series}/{}",
            if number.is_empty() {
                "Chapter baru".into()
            } else {
                format!("Chapter {number}")
            }
        )),
        guessed_series: series.into(),
        targets: vec![target(KOMIKDEX, MangaMatch::Found(manga(series)))],
        number: number.into(),
        title: String::new(),
        pages,
        extras: 0,
        bytes: pages as u64 * 410_000,
        plan: Plan::Now,
        publish: Some(Publish::Now),
        own_time: false,
        thumb: Some(thumb(id)),
        problems: Vec::new(),
        warnings: Vec::new(),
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

/// The WordPress site of the scenes with several.
const BLOG: SiteId = 1;

fn blog(account: Account) -> Site {
    Site {
        id: BLOG,
        name: "Baca Malam".into(),
        address: "bacamalam.com".into(),
        wordpress: true,
        account,
        groups: vec![GroupRef {
            id: 1,
            name: "Baca Malam".into(),
        }],
        groups_known: true,
        offline: false,
        outdated: None,
        view_as: None,
    }
}

/// What AniList would say: one new title, one KomikDex has and one more.
fn anilist() -> Vec<TitleInfo> {
    let synopsis = "Frieren, seorang penyihir elf, ikut pahlawan Himmel mengalahkan Raja Iblis. \
                    Puluhan tahun kemudian ia memulai perjalanan baru untuk mengenal manusia.";
    let entry = |title: &str, year, author: &str| TitleInfo {
        anilist_id: Some(118586),
        title: title.into(),
        status: Some("ONGOING".into()),
        kind: "Manga".into(),
        year: Some(year),
        authors: vec![author.into()],
        url: "https://anilist.co/manga/118586".into(),
        ..Default::default()
    };
    vec![
        TitleInfo {
            alternative_titles: vec!["Sousou no Frieren".into(), "葬送のフリーレン".into()],
            synopsis: synopsis.into(),
            genres: vec!["Adventure".into(), "Drama".into(), "Fantasy".into()],
            ..entry("Frieren: Beyond Journey's End", 2020, "Kanehito Yamada")
        },
        TitleInfo {
            existing: Some(manga("Frieren: Prelude")),
            ..entry("Frieren: Prelude", 2024, "Mei Hachimoku")
        },
        TitleInfo {
            kind: "One Shot".into(),
            ..entry(
                "Frieren Official Anthology with a Title Too Long to Fit",
                2023,
                "Various Artists",
            )
        },
    ]
}

fn rani() -> Account {
    Account::SignedIn {
        name: "rani".into(),
    }
}

/// Drafts that go to both sites, but for one series.
fn drafts_for_two(snapshot: &mut Snapshot) {
    snapshot.drafts = sample_drafts();
    for d in &mut snapshot.drafts {
        let own = &mut d.targets[0];
        own.problems.clear();
        let found = matches!(own.manga, MangaMatch::Found(_));
        if d.guessed_series == "Sakamoto Days" {
            continue;
        }
        if !found {
            own.manga = MangaMatch::Found(manga("Frieren: Beyond Journey's End"));
        }
        let there = if found {
            MangaMatch::Found(manga("Dungeon Meshi (Delicious in Dungeon)"))
        } else {
            MangaMatch::Unsure(vec![manga("Sousou no Frieren")])
        };
        d.targets.push(target(BLOG, there));
    }
    check(snapshot);
    let d = &mut snapshot.drafts[0];
    d.targets[0].problems = vec![Problem::AlreadyExists];
}

/// The queue with every chapter once for each site.
fn queue_for_two() -> Vec<Queued> {
    let busy = QueuedState::Uploading {
        done: 20,
        total: 38,
    };
    let failed = QueuedState::Failed {
        message: "Penyimpanan di situs ini penuh. Hubungi pengelolanya, lalu coba lagi.".into(),
        pages: Vec::new(),
        can_retry: true,
    };
    let states = [
        ("Chainsaw Man", "188", [QueuedState::Done, failed]),
        ("Spy x Family", "97", [QueuedState::Done, busy]),
        (
            "Blue Lock",
            "290",
            [QueuedState::Waiting, QueuedState::Waiting],
        ),
        (
            "Vinland Saga",
            "210",
            [QueuedState::Done, QueuedState::Done],
        ),
    ];
    let mut queue = Vec::new();
    for (id, (series, number, [here, there])) in (201..).step_by(2).zip(states) {
        queue.push(queued(id, series, number, here));
        queue.push(Queued {
            id: id + 1,
            chapter: id,
            site: BLOG,
            group: String::new(),
            ..queued(id, series, number, there)
        });
    }
    let mut alone = queued(301, "Sakamoto Days", "150", QueuedState::Waiting);
    alone.pages = 19;
    queue.push(alone);
    queue
}

fn sample_drafts() -> Vec<Draft> {
    let mut list = vec![
        draft(1, "Dungeon Meshi", "41", 24),
        draft(2, "Dungeon Meshi", "42", 26),
        draft(3, "Dungeon Meshi", "43", 22),
        draft(4, "Sakamoto Days", "150", 19),
        draft(5, "Sakamoto Days", "151", 21),
        draft(6, "Frieren", "118", 18),
        draft(7, "Frieren", "", 17),
    ];
    list[0].title = "Naga Merah".into();
    list[2].warnings = vec!["1 file bukan gambar dilewati".into()];
    list[3].problems = vec![Problem::AlreadyExists];
    list[3].targets[0].problems = vec![Problem::AlreadyExists];
    let unsure = MangaMatch::Unsure(vec![
        manga("Frieren: Beyond Journey's End"),
        manga("Frieren Anthology"),
    ]);
    for d in &mut list[5..] {
        d.targets[0].manga = unsure.clone();
        d.targets[0].problems = vec![Problem::NoManga];
        d.problems = vec![Problem::NoManga];
    }
    list[6].problems.push(Problem::NoNumber);
    list
}

fn queued(id: ChapterId, series: &str, number: &str, state: QueuedState) -> Queued {
    Queued {
        id,
        chapter: id,
        site: KOMIKDEX,
        folder: PathBuf::from(format!("Komik/{series}/Chapter {number}")),
        manga: manga(series),
        number: number.into(),
        title: String::new(),
        group: "Tim Senja".into(),
        pages: 38,
        state,
        publish: Publish::Now,
        late: false,
        exists: false,
    }
}

fn sample_queue() -> Vec<Queued> {
    let failed = QueuedState::Failed {
        message: "Ada halaman yang tidak bisa dibaca. Ganti filenya, lalu coba lagi.".into(),
        pages: vec![
            PageFailure {
                file: "007.png".into(),
                reason: "gambar rusak".into(),
            },
            PageFailure {
                file: "019.jpg".into(),
                reason: "gambar terlalu tinggi".into(),
            },
        ],
        can_retry: true,
    };
    let mut list = vec![
        queued(101, "Spy x Family", "96", QueuedState::Done),
        queued(102, "Spy x Family", "97", QueuedState::Done),
        queued(
            103,
            "Chainsaw Man",
            "188",
            QueuedState::Uploading {
                done: 20,
                total: 38,
            },
        ),
        queued(104, "Kaiju No. 8", "120", failed),
        queued(105, "Blue Lock", "290", QueuedState::Waiting),
        queued(106, "Blue Lock", "291", QueuedState::Waiting),
    ];
    list[2].title = "Pertemuan".into();
    list
}

fn blank(account: Account) -> Snapshot {
    let komikdex = Site {
        account,
        groups_known: true,
        groups: vec![
            GroupRef {
                id: 1,
                name: "Tim Senja".into(),
            },
            GroupRef {
                id: 2,
                name: "Baca Malam".into(),
            },
        ],
        ..Site::komikdex()
    };
    Snapshot {
        sites: vec![komikdex],
        ..Default::default()
    }
}

fn sample_library() -> Library {
    // (chapters, not saved yet, heavy pages)
    let counts = [
        (24, 3, 812),
        (18, 0, 0),
        (12, 12, 430),
        (16, 0, 96),
        (20, 0, 0),
        (9, 2, 0),
        (11, 0, 240),
        (8, 0, 0),
        (6, 0, 0),
        (4, 0, 31),
        (3, 0, 0),
        (3, 0, 0),
    ];
    let mut mangas: Vec<LibraryManga> = TITLES
        .iter()
        .zip(counts)
        .map(|(title, (chapters, missing, heavy_pages))| LibraryManga {
            site: KOMIKDEX,
            id: manga(title).id,
            title: (*title).into(),
            chapters,
            pages: chapters * 36,
            backed_up: chapters - missing,
            heavy_pages,
        })
        .collect();
    mangas.sort_by(|a, b| a.title.cmp(&b.title));
    // Every other manga is of the account's group, and so is half of one.
    let chapters = mangas
        .iter()
        .enumerate()
        .flat_map(|(at, manga)| {
            (1..=manga.chapters).map(move |number| LibraryEntry {
                site: KOMIKDEX,
                manga: manga.id.clone(),
                id: format!("{}-{number}", manga.id),
                number: number as f64,
                group: "Tim Senja".into(),
                pages: 36,
                backed_up: number <= manga.backed_up,
                mine: at % 2 == 1 || (at == 0 && number > manga.chapters / 2),
            })
        })
        .collect();
    Library {
        chapters: Arc::new(chapters),
        loaded: true,
        can_optimize: true,
        backup_folder: Some(PathBuf::from("C:/Users/rani/Documents/KomikDex Cadangan")),
        mangas,
        ..Default::default()
    }
}

/// A chapter with a strip among its pages and one that is broken.
fn viewing(scene: &str, round: u64, title: String) -> Viewing {
    let page = |name: String, size| ViewPage {
        name,
        size,
        problem: None,
    };
    let mut pages: Vec<ViewPage> = (1..=38)
        .map(|n| page(format!("{n:03}.png"), Some((760, 1080))))
        .collect();
    pages[1] = page("002.png".into(), Some((760, 5200)));
    pages[3].size = None;
    pages[3].problem = Some("Gambar ini tidak bisa dibaca. Filenya mungkin rusak.".into());
    let failed = scene == "viewer-error";
    Viewing {
        round,
        title,
        busy: false,
        error: failed.then(|| "Tidak ada internet. Coba lagi nanti.".into()),
        pages: Arc::new(if failed { Vec::new() } else { pages }),
        tiles: Arc::default(),
    }
}

/// Panels with something in them, as far as this part of the page goes.
fn view_tile(page: &ViewPage, index: usize, tile: u32, wanted: u32) -> Option<ViewTile> {
    let natural = page.size?;
    let width = shown_width(natural.0, wanted);
    let full = shown_height(natural, width);
    let from = tile.checked_mul(TILE)?;
    let height = full.checked_sub(from).filter(|h| *h > 0)?.min(TILE);
    let unit = width as f32 / 760.0;
    let mut pixels = Vec::with_capacity((width * height * 3) as usize);
    for y in 0..height {
        let down = (from + y) as f32 / unit;
        let (panel, within) = ((down / 360.0) as usize, down % 360.0);
        for x in 0..width {
            let across = x as f32 / unit;
            let inside = (36.0..724.0).contains(&across) && (24.0..336.0).contains(&within);
            let edge =
                inside && !((40.0..720.0).contains(&across) && (28.0..332.0).contains(&within));
            let cx = 180.0 + ((panel + index) % 3) as f32 * 190.0;
            let far = ((across - cx).powi(2) + (within - 180.0).powi(2)).sqrt();
            let shade = match () {
                _ if edge => 30,
                _ if !inside => 250,
                _ if (78.0..82.0).contains(&far) => 40,
                _ if far < 80.0 => 236,
                _ => 150 + (((across + within * 2.0) / 40.0) as u32 % 5) as u8 * 18,
            };
            pixels.extend([shade; 3]);
        }
    }
    Some(ViewTile {
        page: index,
        tile,
        width,
        height,
        pixels: Arc::new(pixels),
    })
}

/// A first page: a few panels, not the same for every chapter.
fn thumb(id: ChapterId) -> Thumb {
    let (width, height) = (72u32, 96u32);
    let (across, down) = (24 + (id as u32 * 11) % 26, 30 + (id as u32 * 17) % 38);
    let mut pixels = Vec::with_capacity((width * height * 3) as usize);
    for y in 0..height {
        for x in 0..width {
            let edge = x < 4 || y < 4 || x >= width - 4 || y >= height - 4;
            let gutter = y.abs_diff(down) < 2 || (y > down && x.abs_diff(across) < 2);
            let shade = match (y > down, x > across) {
                _ if edge || gutter => 250,
                (false, _) => 90 + (x + y) as u8 / 2,
                (true, false) => 60 + (y * 2 % 5) as u8 * 20,
                (true, true) => 190 - y as u8,
            };
            pixels.extend([shade, shade, shade]);
        }
    }
    Thumb {
        width,
        height,
        pixels: Arc::new(pixels),
    }
}

/// Screentone, line art and noise, with some of it gone afterwards.
fn sample(settings: OptimizeSettings) -> Sample {
    let (crop_width, crop_height) = (1600, 2400);
    let side = |bytes, step: u32| SampleSide {
        bytes,
        width: 1600,
        height: 2400,
        crop_width,
        crop_height,
        crop: (0..crop_width * crop_height)
            .flat_map(|i| {
                let (x, y) = (i % crop_width, i / crop_width);
                let dot = (x % 6).abs_diff(3) + (y % 6).abs_diff(3) < 3 && (x + y) % 300 < 150;
                let line = x.abs_diff(y * 3 / 4) < 3 || (x + y / 2) % 300 < 3;
                let shade = 235 - (y % 400 / 8 + (x * 7 + y * 13) % 11) / step * step;
                [if line {
                    20
                } else if dot {
                    90
                } else {
                    shade as u8
                }; 3]
            })
            .collect(),
    };
    Sample {
        page: "Frieren: Beyond Journey's End chapter 117, halaman 9".into(),
        settings,
        before: side(1_310_000, 1),
        after: side(338_000, 6),
        replaces: true,
        slices: 1,
        middle: (800, 1100),
    }
}

fn library_job(kind: LibraryJobKind, state: LibraryJobState) -> LibraryJob {
    LibraryJob {
        kind,
        sites: vec![KOMIKDEX],
        state,
        chapters_done: 4,
        chapters_total: 17,
        current: "Dungeon Meshi chapter 41".into(),
        pages_done: 171,
        pages_total: 646,
        bytes: 1_288_490_189,
        steps: JobSteps::default(),
        failures: Vec::new(),
    }
}

fn optimized() -> Vec<OptimizedChapter> {
    let month = 30 * 86_400;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    [
        ("Vinland Saga", "208", 42, 31, false),
        ("Sakamoto Days", "149", 19, 12, true),
        ("Frieren: Beyond Journey's End", "117", 18, 9, false),
        ("The Apothecary Diaries", "66", 34, 22, false),
    ]
    .into_iter()
    .enumerate()
    .map(
        |(at, (manga, number, pages, mb, restoring))| OptimizedChapter {
            id: format!("o{at}"),
            manga: manga.into(),
            number: number.into(),
            pages,
            saved: mb * 1024 * 1024,
            restorable_until: now + month - at as u64 * 86_400,
            restoring,
        },
    )
    .collect()
}

fn auto_backup(name: &str) -> AutoBackup {
    let zone = Zone::default();
    let ago = |days: i64| zone.to_unix(evening(-days)) + 65 * 60;
    let mut plan = BackupPlan {
        every: Every::Day,
        ..BackupPlan::default()
    };
    if name.ends_with("-settings") {
        plan.every = Every::Week(6);
        let some = [
            "Blue Lock",
            "Dungeon Meshi",
            "Frieren: Beyond Journey's End",
        ];
        plan.mangas = Some(
            some.map(|title| MangaKey {
                site: KOMIKDEX,
                id: manga(title).id,
            })
            .into(),
        );
    }
    let failed = name == "backup-auto-failed";
    let mut sites = vec![SiteBackup {
        site: KOMIKDEX,
        name: "KomikDex".into(),
        last_ok: Some(ago(if failed { 3 } else { 1 })),
        trouble: failed.then(|| BackupTrouble {
            at: ago(1),
            message:
                "Folder cadangan tidak ditemukan. Sambungkan drivenya atau pilih foldernya lagi."
                    .into(),
        }),
        ..SiteBackup::default()
    }];
    if name.starts_with("backup-sites") {
        sites[0].lacking = 2;
        sites.push(SiteBackup {
            site: BLOG,
            name: "Baca Malam".into(),
            last_ok: Some(ago(2)),
            trouble: Some(BackupTrouble {
                at: ago(1),
                message: "Tidak bisa terhubung ke server. Periksa internet kamu.".into(),
            }),
            ..SiteBackup::default()
        });
    }
    AutoBackup {
        next: plan.next(schedule::now(), zone),
        sites,
        plan,
    }
}

fn library_scene(name: &str) -> Library {
    let mut library = sample_library();
    match name {
        "backup-empty" => library.backup_folder = None,
        "backup-auto" | "backup-auto-failed" | "backup-settings" => {
            library.auto = auto_backup(name);
        }
        "backup-sites" | "backup-sites-settings" | "backup-sites-mine" => {
            library.auto = auto_backup(name);
            let titles = ["Frieren: Beyond Journey's End", "Vinland Saga"];
            library.mangas.extend(titles.map(|title| LibraryManga {
                site: BLOG,
                id: manga(title).id,
                title: title.into(),
                chapters: 14,
                pages: 420,
                backed_up: 9,
                heavy_pages: 0,
            }));
        }
        "backup-running" => {
            library.auto = auto_backup(name);
            library.job = Some(library_job(
                LibraryJobKind::Backup,
                LibraryJobState::Running,
            ));
        }
        "backup-done" | "backup-done-closed" => {
            let mut job = library_job(LibraryJobKind::Backup, LibraryJobState::Finished);
            job.chapters_done = 15;
            job.failures = vec![
                LibraryFailure {
                    site: false,
                    chapter: "Blue Lock chapter 12".into(),
                    message: "Ada halaman yang tidak bisa diunduh.".into(),
                },
                LibraryFailure {
                    site: false,
                    chapter: "Dungeon Meshi chapter 7".into(),
                    message: "Ruang di komputer tidak cukup.".into(),
                },
            ];
            library.job = Some(job);
            library.auto = auto_backup(name);
            library.auto.sites[0].trouble = Some(BackupTrouble {
                at: schedule::now(),
                message: "Blue Lock chapter 12 dan 1 chapter lain belum tersimpan. \
                          Ada halaman yang tidak bisa diunduh."
                    .into(),
            });
            // All saved but the two that failed.
            for manga in &mut library.mangas {
                let failed = ["Blue Lock", "Dungeon Meshi"].contains(&manga.title.as_str());
                manga.backed_up = manga.chapters - usize::from(failed);
            }
        }
        "slim-running" => {
            library.job = Some(library_job(
                LibraryJobKind::Optimize,
                LibraryJobState::Waiting("Menunggu unggahan selesai".into()),
            ));
            library.optimized = optimized();
        }
        "slim-busy" => {
            library.job = Some(LibraryJob {
                steps: JobSteps {
                    fetching: 6,
                    converting: 12,
                    ready: 41,
                    sending: 23,
                },
                ..library_job(LibraryJobKind::Optimize, LibraryJobState::Running)
            });
            library.optimized = optimized();
        }
        "slim-recent" => library.optimized = optimized(),
        "backup-repair" | "backup-repair-found" | "backup-repair-checking" | "backup-repairing" => {
            let found = name == "backup-repair-found";
            library.repair = Some(RepairState {
                checked: found,
                chapters: if found { 3 } else { 0 },
                images: if found { 12 } else { 0 },
                usable: if found { 10 } else { 0 },
            });
            let kind = match name {
                "backup-repair-checking" => Some(LibraryJobKind::Check),
                "backup-repairing" => Some(LibraryJobKind::Repair),
                _ => None,
            };
            library.job = kind.map(|kind| {
                let checking = kind == LibraryJobKind::Check;
                LibraryJob {
                    pages_done: if checking { 0 } else { 6 },
                    pages_total: if checking { 0 } else { 10 },
                    bytes: if checking { 0 } else { 2_300_000 },
                    ..library_job(kind, LibraryJobState::Running)
                }
            });
        }
        "backup-network"
        | "backup-network-ask"
        | "backup-network-off"
        | "backup-network-sends"
        | "backup-network-request" => {
            let asking = name == "backup-network-ask";
            let joined = (!asking).then_some(name != "backup-network-off");
            library.network = Some(Network {
                joined,
                asked: !asking,
                reported: if joined == Some(true) { 117 } else { 0 },
                reported_at: (joined == Some(true)).then(|| schedule::now() - 3600),
                without_copy: [TITLES[0], TITLES[2]].map(|t| manga(t).id).to_vec(),
                sends: match name {
                    "backup-network-sends" => None,
                    "backup-network-request" => Some(Sends::Ask),
                    _ => Some(Sends::Auto),
                },
                requests: match name {
                    "backup-network-request" => vec![Request {
                        chapter: "diminta".into(),
                        name: format!("{} chapter 12", TITLES[0]),
                        images: 20,
                    }],
                    _ => Vec::new(),
                },
            });
        }
        _ => {}
    }
    library
}

/// The starting state of a scene; unknown names give the signed-in empty window.
pub fn scene(name: &str) -> Snapshot {
    let mut snapshot = blank(rani());
    match name {
        "signin" => snapshot.sites[0].account = Account::SignedOut { reason: None },
        "signin-code" => {
            snapshot.sites[0].account = Account::SigningIn {
                code: "KDX-7F3Q".into(),
                url: "https://komikdex.net/masuk/perangkat?kode=KDX-7F3Q".into(),
            }
        }
        "drafts" | "search" => snapshot.drafts = sample_drafts(),
        name if name.starts_with("viewer") => snapshot.drafts = sample_drafts(),
        name if name.starts_with("add-title") => snapshot.drafts = sample_drafts(),
        "view-as" => {
            snapshot.drafts = sample_drafts();
            snapshot.queue = sample_queue();
            snapshot.sites[0].view_as = Some(ViewAs {
                label: "Uploader".into(),
                until: Some(schedule::now() + 3600),
            });
        }
        "queue" => snapshot.queue = sample_queue(),
        "both" => {
            snapshot.drafts = sample_drafts();
            snapshot.queue = sample_queue();
        }
        "sites" => {
            snapshot.sites.push(blog(rani()));
            drafts_for_two(&mut snapshot);
        }
        "sites-queue" => {
            snapshot.sites.push(blog(rani()));
            drafts_for_two(&mut snapshot);
            snapshot.queue = queue_for_two();
        }
        "sites-signedout" => {
            let reason = Some(komikdex_core::Error::SignedOut.message());
            snapshot.sites.push(blog(Account::SignedOut { reason }));
            drafts_for_two(&mut snapshot);
            snapshot.queue = queue_for_two();
            snapshot.queue[1].state = QueuedState::Waiting;
            snapshot.queue[2].state = QueuedState::Processing {
                done: 12,
                total: 38,
            };
            snapshot.queue[3].state = QueuedState::Waiting;
        }
        "sites-list" => {
            snapshot.sites.push(blog(Account::SigningIn {
                code: "KDX-9M2T".into(),
                url: "https://bacamalam.com/wp-admin/admin.php?page=komikdex&kode=KDX-9M2T".into(),
            }));
        }
        "sites-add" => {
            snapshot.adding = Adding {
                address: "bacamalam.com".into(),
                error: Some(no_plugin("bacamalam.com")),
                ..Default::default()
            };
        }
        "schedule" => {
            snapshot.drafts = sample_drafts();
            snapshot.drafts.truncate(5);
            snapshot.drafts[3].problems.clear();
            snapshot.drafts[3].number = "149".into();
            for d in &mut snapshot.drafts {
                let gap = Gap::Days(1);
                let first = evening(2);
                d.plan = Plan::Schedule(Schedule { first, gap });
            }
            for d in &mut snapshot.drafts[3..] {
                d.plan = Plan::Draft;
            }
            snapshot.drafts[2].own_time = true;
            let own = Zone::default().to_unix(evening(95));
            snapshot.drafts[2].publish = Some(Publish::At(own));
            check(&mut snapshot);
            snapshot.queue = sample_queue();
            snapshot.queue.remove(3);
            let at = |days| Publish::At(Zone::default().to_unix(evening(days)));
            let publish = [Publish::Draft, at(1), at(2), at(3), Publish::Draft];
            for (chapter, publish) in snapshot.queue.iter_mut().zip(publish) {
                chapter.publish = publish;
            }
            let mut late = queued(107, "Vinland Saga", "210", QueuedState::Done);
            late.late = true;
            snapshot.queue.push(late);
            let taken = QueuedState::Failed {
                message: komikdex_core::Error::DuplicateChapter("30".into()).message(),
                pages: Vec::new(),
                can_retry: false,
            };
            let mut taken = queued(108, "Mob Psycho 100", "30", taken);
            taken.exists = true;
            snapshot.queue.push(taken);
        }
        "drafts-many" => {
            snapshot.drafts = (1..=24)
                .map(|n| draft(n, "Dungeon Meshi", &n.to_string(), 20 + (n as usize % 7)))
                .collect();
        }
        "many" => {
            snapshot.drafts = (1..=500)
                .map(|n| draft(n, "Dungeon Meshi", &n.to_string(), 20))
                .collect();
        }
        "outdated" => {
            snapshot.drafts = sample_drafts();
            snapshot.queue = sample_queue();
            snapshot.queue.retain(|c| c.state == QueuedState::Done);
            snapshot.queue.extend([
                queued(31, "Blue Lock", "150", QueuedState::Waiting),
                queued(32, "Blue Lock", "151", QueuedState::Waiting),
            ]);
        }
        "signin-outdated" => snapshot.sites[0].account = Account::SignedOut { reason: None },
        "update" | "update-downloading" | "update-failed" => {
            snapshot.drafts = sample_drafts();
        }
        "update-busy" => {
            snapshot.drafts = sample_drafts();
            snapshot.queue = sample_queue();
        }
        _ => {}
    }
    if name.contains("outdated") {
        snapshot.sites[0].outdated = Some(Outdated {
            min_version: Some("1.2.0".into()),
        });
    }
    if name.starts_with("update") || name == "outdated" {
        let state = match name {
            "update-downloading" => UpdateState::Downloading { percent: 42 },
            "update-failed" => UpdateState::Failed(UpdateError::Network.message().into()),
            "update-busy" => UpdateState::Ready,
            _ => UpdateState::Available,
        };
        snapshot.update = Some(Update {
            version: "1.2.0".into(),
            page: "https://github.com/Alterkai/komikdex-desktop/releases".into(),
            installable: true,
            state,
        });
    }
    if name.starts_with("backup") || name.starts_with("slim") || name == "drafts-many" {
        snapshot.library = library_scene(name);
        if name.starts_with("backup-sites") {
            snapshot.sites.push(blog(rani()));
        }
    }
    project::fill(&mut snapshot, name);
    snapshot
}

fn no_plugin(host: &str) -> String {
    let problem = komikdex_core::SiteProblem::NoPlugin;
    let host = host.into();
    komikdex_core::Error::Site { host, problem }.message()
}

/// The same day and time in the evening, so many days from now.
fn evening(days: i64) -> WallTime {
    WallTime {
        hour: 19,
        minute: 0,
        ..Zone::default().to_wall(schedule::now()).plus_days(days)
    }
}

/// Gives every draft the time its plan means, unless it has its own.
fn follow_plans(snapshot: &mut Snapshot) {
    let mut places = std::collections::HashMap::new();
    let mut drafts: Vec<&mut Draft> = snapshot.drafts.iter_mut().collect();
    drafts.sort_by(|a, b| {
        let number = |d: &Draft| {
            d.number
                .trim()
                .replace(',', ".")
                .parse()
                .unwrap_or(f64::MAX)
        };
        number(a).total_cmp(&number(b))
    });
    for d in drafts {
        let place = places.entry(d.guessed_series.clone()).or_insert(0);
        d.publish = match d.plan {
            Plan::Now => Some(Publish::Now),
            Plan::Draft => Some(Publish::Draft),
            Plan::Schedule(_) if d.own_time => d.publish,
            Plan::Schedule(schedule) => Some(Publish::At(schedule.at(*place, Zone::default()))),
        };
        *place += 1;
    }
}

/// Recomputes what blocks each draft, like the real engine does.
fn check(snapshot: &mut Snapshot) {
    follow_plans(snapshot);
    let now = schedule::now();
    let key = |d: &Draft, to: &DraftTarget| match &to.manga {
        MangaMatch::Found(m) => Some((to.site, m.id.clone(), d.number.clone(), to.group)),
        _ => None,
    };
    let all = snapshot.drafts.iter();
    let keys: Vec<_> = all
        .flat_map(|d| d.targets.iter().filter_map(move |to| key(d, to)))
        .collect();
    let signed_out: Vec<SiteId> = snapshot
        .sites
        .iter()
        .filter(|site| !site.signed_in())
        .map(|site| site.id)
        .collect();
    for d in &mut snapshot.drafts {
        d.problems.clear();
        if d.number.trim().is_empty() {
            d.problems.push(Problem::NoNumber);
        } else if d.number.trim().replace(',', ".").parse::<f64>().is_err() {
            d.problems.push(Problem::BadNumber);
        }
        let own: Vec<_> = d.targets.iter().map(|to| key(d, to)).collect();
        for (to, own) in d.targets.iter_mut().zip(own) {
            let exists = to.problems.contains(&Problem::AlreadyExists) && d.number == "150";
            let out = signed_out.contains(&to.site);
            let repeated = keys.iter().filter(|k| Some(*k) == own.as_ref()).count() > 1;
            to.problems = [
                (Problem::SignedOut, out),
                (Problem::NoManga, !out && own.is_none()),
                (Problem::NoGroup, !out && to.group.is_none()),
                (Problem::AlreadyExists, exists),
                (Problem::Repeated, repeated),
            ]
            .into_iter()
            .filter_map(|(problem, wrong)| wrong.then_some(problem))
            .collect();
        }
        for problem in d.targets.iter().flat_map(|to| &to.problems) {
            if !d.problems.contains(problem) {
                d.problems.push(*problem);
            }
        }
        if let Some(Publish::At(at)) = d.publish {
            if at <= now {
                d.problems.push(Problem::TimePassed);
            } else if at > now + schedule::MAX_AHEAD {
                d.problems.push(Problem::TimeTooFar);
            }
        }
    }
}

impl Demo {
    fn busy(&self) -> bool {
        let uploading = !self.snapshot.paused
            && self
                .snapshot
                .queue
                .iter()
                .any(|c| !matches!(c.state, QueuedState::Done | QueuedState::Failed { .. }));
        let working = matches!(
            self.snapshot.library.job,
            Some(LibraryJob {
                state: LibraryJobState::Running,
                ..
            })
        );
        let downloading = matches!(
            self.snapshot.update,
            Some(Update {
                state: UpdateState::Downloading { .. },
                ..
            })
        );
        uploading
            || working
            || downloading
            || self.approval > 0
            || self.looking > 0
            || self.searching > 0
            || self.scanning > 0
    }

    fn step(&mut self) {
        if self.approval > 0 {
            self.approval -= 1;
            if self.approval == 0 {
                self.set_account(self.approving, rani());
            }
        }
        if self.looking > 0 {
            self.looking -= 1;
            if self.looking == 0 {
                self.added_site();
            }
        }
        if self.searching > 0 {
            self.searching -= 1;
            if self.searching == 0 {
                let search = &mut self.snapshot.search;
                let query = search.query.to_lowercase();
                search.busy = false;
                search.results = TITLES
                    .iter()
                    .filter(|t| {
                        query
                            .split_whitespace()
                            .any(|word| t.to_lowercase().contains(word))
                    })
                    .map(|t| manga(t))
                    .collect();
            }
        }
        if self.scanning > 0 {
            self.scanning -= 1;
            if self.scanning == 0 {
                self.snapshot.scanning = false;
                for folder in std::mem::take(&mut self.added) {
                    self.next_id += 1;
                    let series = folder
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned();
                    let mut new = draft(self.next_id, &series, &self.next_id.to_string(), 20);
                    new.folder = folder;
                    new.targets[0].manga = MangaMatch::Unsure(Vec::new());
                    self.snapshot.drafts.push(new);
                }
                check(&mut self.snapshot);
            }
        }
        self.step_library();
        if let Some(update) = &mut self.snapshot.update
            && let UpdateState::Downloading { percent } = update.state
        {
            update.state = if percent < 100 {
                UpdateState::Downloading {
                    percent: (percent + 4).min(100),
                }
            } else {
                UpdateState::Ready
            };
        }
        if self.snapshot.paused {
            return;
        }
        let active = self
            .snapshot
            .queue
            .iter_mut()
            .find(|c| !matches!(c.state, QueuedState::Done | QueuedState::Failed { .. }));
        if let Some(chapter) = active {
            let total = chapter.pages;
            chapter.state = match chapter.state {
                QueuedState::Waiting => QueuedState::Processing { done: 0, total },
                QueuedState::Processing { done, .. } if done < total => QueuedState::Processing {
                    done: done + 1,
                    total,
                },
                QueuedState::Processing { .. } => QueuedState::Uploading { done: 0, total },
                QueuedState::Uploading { done, .. } if done < total => QueuedState::Uploading {
                    done: done + 1,
                    total,
                },
                QueuedState::Uploading { .. } => QueuedState::Finishing,
                _ => QueuedState::Done,
            };
        }
    }

    fn set_account(&mut self, id: SiteId, account: Account) {
        let mut sites = self.snapshot.sites.iter_mut();
        if let Some(site) = sites.find(|site| site.id == id) {
            site.account = account;
        }
        check(&mut self.snapshot);
    }

    /// Anything with "gagal" in it has no plugin.
    fn added_site(&mut self) {
        let address = self.snapshot.adding.address.clone();
        let adding = &mut self.snapshot.adding;
        adding.busy = false;
        if address.contains("gagal") {
            adding.error = Some(no_plugin(&address));
            return;
        }
        let id = self.snapshot.sites.iter().map(|site| site.id).max();
        let id = id.unwrap_or_default() + 1;
        adding.added = Some(id);
        self.snapshot.sites.push(Site {
            id,
            name: address.clone(),
            address,
            ..blog(Account::SignedOut { reason: None })
        });
        self.apply(Command::SignIn(id));
    }

    fn step_library(&mut self) {
        let Some(job) = &mut self.snapshot.library.job else {
            return;
        };
        if job.state != LibraryJobState::Running {
            return;
        }
        job.bytes += 410_000;
        job.pages_done += 1;
        if job.pages_done.is_multiple_of(38) {
            job.chapters_done += 1;
        }
        if job.chapters_done >= job.chapters_total {
            job.state = LibraryJobState::Finished;
        }
    }

    fn apply(&mut self, command: Command) {
        let snapshot = &mut self.snapshot;
        match command {
            Command::SignIn(id) => {
                let code = scene("signin-code").komikdex().account.clone();
                self.set_account(id, code);
                self.approving = id;
                self.approval = 40;
            }
            Command::CancelSignIn(id) | Command::SignOut(id) => {
                self.approval = 0;
                self.set_account(id, Account::SignedOut { reason: None });
            }
            Command::AddSite(address) => {
                snapshot.adding = Adding {
                    address,
                    busy: true,
                    ..Default::default()
                };
                self.looking = 8;
            }
            Command::CloseAddSite => {
                self.looking = 0;
                snapshot.adding = Adding::default();
            }
            Command::RemoveSite(id) => {
                snapshot.sites.retain(|site| site.id != id);
                snapshot.queue.retain(|c| c.site != id);
                for d in &mut snapshot.drafts {
                    d.targets.retain(|to| to.site != id);
                    if d.targets.is_empty() {
                        d.targets
                            .push(target(KOMIKDEX, MangaMatch::Unsure(Vec::new())));
                    }
                }
                check(snapshot);
            }
            Command::SetSite(ids, id, on) => {
                for d in snapshot.drafts.iter_mut().filter(|d| ids.contains(&d.id)) {
                    d.targets.retain(|to| to.site != id);
                    if on {
                        d.targets.push(target(id, MangaMatch::Unsure(Vec::new())));
                        d.targets.sort_by_key(|to| to.site);
                    }
                }
                check(snapshot);
            }
            Command::AddPaths(paths) => {
                snapshot.scanning = true;
                self.added.extend(paths);
                self.scanning = 8;
            }
            Command::SearchManga(site, query) => {
                snapshot.search.site = site;
                snapshot.search.query = query;
                snapshot.search.busy = true;
                self.searching = 4;
            }
            Command::SetManga(ids, site, chosen) => {
                for d in snapshot.drafts.iter_mut().filter(|d| ids.contains(&d.id)) {
                    for to in d.targets.iter_mut().filter(|to| to.site == site) {
                        to.manga = MangaMatch::Found(chosen.clone());
                    }
                }
                check(snapshot);
            }
            // Imitated without the wait.
            Command::CheckMissing(_) => {
                snapshot.library.job =
                    Some(library_job(LibraryJobKind::Check, LibraryJobState::Running));
            }
            Command::RepairMissing => {
                snapshot.library.job = Some(library_job(
                    LibraryJobKind::Repair,
                    LibraryJobState::Running,
                ));
            }
            Command::NetworkAsked => {
                if let Some(network) = &mut snapshot.library.network {
                    network.asked = true;
                }
            }
            Command::SetSends(sends) => {
                if let Some(network) = &mut snapshot.library.network {
                    network.sends = Some(sends);
                }
            }
            Command::AnswerRequests(_, send) => {
                if let Some(network) = &mut snapshot.library.network {
                    network.requests.clear();
                }
                if send {
                    snapshot.library.job = Some(library_job(
                        LibraryJobKind::Repair,
                        LibraryJobState::Running,
                    ));
                }
            }
            Command::AnswerNetwork(join) => {
                if let Some(network) = &mut snapshot.library.network {
                    network.joined = Some(join);
                    network.asked = true;
                    network.reported = if join { 117 } else { 0 };
                    network.reported_at = join.then(schedule::now);
                }
            }
            Command::OpenViewer(source) => {
                let title = match source {
                    ViewSource::Folder { title, .. } | ViewSource::Chapter { title, .. } => title,
                };
                let round = snapshot.viewing.as_ref().map_or(0, |v| v.round);
                snapshot.viewing = Some(viewing(&self.name, round + 1, title));
            }
            Command::ViewPages(want) => {
                if let Some(viewing) = &mut snapshot.viewing {
                    let tiles = want.tiles.iter().filter_map(|&(page, tile)| {
                        view_tile(viewing.pages.get(page)?, page, tile, want.width)
                    });
                    viewing.tiles = Arc::new(tiles.collect());
                }
            }
            Command::CloseViewer => snapshot.viewing = None,
            Command::OpenNewTitle(round, query) => {
                let groups = snapshot.komikdex().groups.clone();
                let refused = self.name == "add-title-denied";
                snapshot.adding_title = AddingTitle {
                    round,
                    access: match refused {
                        true => AccessState::No,
                        false => AccessState::Groups(groups),
                    },
                    lookup: Lookup {
                        results: anilist(),
                        query,
                        ..Default::default()
                    },
                    ..Default::default()
                };
            }
            Command::LookUpTitle(query) => {
                snapshot.adding_title.lookup = Lookup {
                    results: anilist(),
                    query,
                    ..Default::default()
                };
            }
            // Loses the answer in the scene that shows that.
            Command::AddTitle(ids, title) if self.name != "add-title-lost" => {
                let manga = manga(&title.title);
                snapshot.unreviewed.insert(manga.id.clone());
                snapshot.adding_title.added = true;
                self.apply(Command::SetManga(ids, KOMIKDEX, manga));
            }
            Command::AddTitle(..) => {
                snapshot.adding_title.problem = Some(SaveProblem {
                    message: "Jawaban situs tidak sampai, jadi belum pasti judulnya sudah dibuat. \
                              Cari dulu judulnya sebelum menambahkan lagi."
                        .into(),
                    unsure: true,
                });
            }
            Command::SetNumber(id, number) => {
                if let Some(d) = snapshot.drafts.iter_mut().find(|d| d.id == id) {
                    d.number = number;
                }
                check(snapshot);
            }
            Command::SetTitle(id, title) => {
                if let Some(d) = snapshot.drafts.iter_mut().find(|d| d.id == id) {
                    d.title = title;
                }
            }
            Command::SetGroup(ids, group) => {
                for d in snapshot.drafts.iter_mut().filter(|d| ids.contains(&d.id)) {
                    for to in d.targets.iter_mut().filter(|to| to.site == KOMIKDEX) {
                        to.group = Some(group);
                    }
                }
                check(snapshot);
            }
            Command::SetPlan(ids, plan) => {
                for d in snapshot.drafts.iter_mut().filter(|d| ids.contains(&d.id)) {
                    d.plan = plan;
                    d.own_time = false;
                }
                check(snapshot);
            }
            Command::SetTime(id, time) => {
                if let Some(d) = snapshot.drafts.iter_mut().find(|d| d.id == id) {
                    d.own_time = time.is_some();
                    d.publish = time.map(Publish::At);
                }
                check(snapshot);
            }
            Command::Start(ids) => {
                let (start, keep): (Vec<_>, Vec<_>) = std::mem::take(&mut snapshot.drafts)
                    .into_iter()
                    .partition(|d| ids.contains(&d.id) && d.problems.is_empty());
                snapshot.drafts = keep;
                for d in start {
                    for (nth, to) in d.targets.into_iter().enumerate() {
                        let MangaMatch::Found(chosen) = to.manga else {
                            continue;
                        };
                        let site = snapshot.sites.iter().find(|site| site.id == to.site);
                        let groups = site.filter(|site| !site.wordpress);
                        let mut groups = groups.iter().flat_map(|site| &site.groups);
                        let group = groups.find(|g| Some(g.id) == to.group);
                        snapshot.queue.push(Queued {
                            // Far from what `next_id` gives.
                            id: d.id + nth as ChapterId * 1_000_000,
                            chapter: d.id,
                            site: to.site,
                            folder: d.folder.clone(),
                            manga: chosen,
                            number: d.number.clone(),
                            title: d.title.clone(),
                            group: group.map(|g| g.name.clone()).unwrap_or_default(),
                            pages: d.pages,
                            state: QueuedState::Waiting,
                            publish: d.publish.unwrap_or_default(),
                            late: false,
                            exists: false,
                        });
                    }
                }
            }
            Command::Remove(ids) => {
                snapshot.drafts.retain(|d| !ids.contains(&d.id));
                snapshot.queue.retain(|c| !ids.contains(&c.id));
                snapshot.removed = Some(Removed {
                    chapters: ids.len(),
                    name: "1 chapter".into(),
                    site: None,
                });
                check(snapshot);
            }
            // Imitated only as far as it can be seen.
            Command::UndoRemove => snapshot.removed = None,
            Command::Retry(ids) => {
                for c in snapshot.queue.iter_mut().filter(|c| ids.contains(&c.id)) {
                    c.state = QueuedState::Waiting;
                }
            }
            Command::Pause => snapshot.paused = true,
            Command::Resume => snapshot.paused = false,
            Command::ClearFinished => snapshot.queue.retain(|c| c.state != QueuedState::Done),
            Command::LoadLibrary => {
                if !snapshot.library.loaded {
                    snapshot.library = sample_library();
                }
            }
            Command::SetBackupFolder(folder) => snapshot.library.backup_folder = Some(folder),
            Command::SetBackupPlan(plan) => {
                let auto = &mut snapshot.library.auto;
                auto.next = plan.next(schedule::now(), Zone::default());
                auto.plan = plan;
            }
            Command::StartBackup(_) | Command::StartBackupOf(_) => {
                snapshot.library.job = Some(library_job(
                    LibraryJobKind::Backup,
                    LibraryJobState::Running,
                ));
            }
            Command::StartOptimize(_) => {
                snapshot.library.job = Some(library_job(
                    LibraryJobKind::Optimize,
                    LibraryJobState::Running,
                ));
            }
            Command::SetAllThreads(all) => snapshot.library.all_threads = all,
            Command::SetUploadQuality(quality) => snapshot.upload_quality = quality,
            Command::SetOptimizeSettings(settings) => snapshot.library.settings = settings,
            Command::PreviewOptimize { settings, .. } => {
                snapshot.library.preview.sample = Some(Arc::new(sample(settings)));
            }
            Command::EstimateOptimize { mangas, tries } => {
                let heavy = |m: &&LibraryManga| m.site == KOMIKDEX && mangas.contains(&m.id);
                let library = &mut snapshot.library;
                let pages = library.mangas.iter().filter(heavy);
                let heavy_pages = pages.map(|m| m.heavy_pages).sum::<usize>();
                let before = heavy_pages as u64 * 1_310_000;
                library.estimate = Estimate {
                    after: vec![before * 17 / 100, before * 29 / 100, before * 46 / 100],
                    mangas,
                    tries,
                    heavy_pages,
                    likeness: vec![941, 986, 995],
                    sampled: 4,
                    before,
                    ..Default::default()
                };
            }
            Command::StopLibraryJob => {
                if let Some(job) = &mut snapshot.library.job {
                    job.state = LibraryJobState::Stopped;
                }
            }
            Command::RestoreBackup(_) => {}
            Command::RestoreImages(id) => snapshot.library.optimized.retain(|c| c.id != id),
            Command::CheckVersion => snapshot.sites[0].outdated = None,
            Command::CheckAccount | Command::ReadProject => {}
            Command::PrepareChapters(chapters) => {
                self.added
                    .extend(chapters.into_iter().map(|(folder, key)| folder.join(key)));
                snapshot.scanning = true;
                self.scanning = 8;
            }
            command @ (Command::SetProjectFolder(_)
            | Command::HideProject(_)
            | Command::PickVersion { .. }
            | Command::SearchTranslations { .. }
            | Command::AddPromos(_)
            | Command::SetPromo(_)
            | Command::RemovePromo(_)
            | Command::SetPlacement(_)) => project::apply(&mut snapshot.project, command),
            Command::DownloadUpdate => {
                if let Some(update) = &mut snapshot.update {
                    update.state = UpdateState::Downloading { percent: 0 };
                }
            }
            Command::CancelUpdate => {
                if let Some(update) = &mut snapshot.update {
                    update.state = UpdateState::Available;
                }
            }
            // Closes the window, as the real installer would have it do.
            Command::InstallUpdate => {
                if let Some(update) = &mut snapshot.update {
                    update.state = UpdateState::Launched;
                }
            }
        }
    }
}

impl DemoEngine {
    pub fn new(name: &str, on_change: OnChange) -> Self {
        Self {
            demo: Mutex::new(Demo {
                snapshot: scene(name),
                next_id: 1000,
                approval: 0,
                approving: KOMIKDEX,
                looking: 0,
                searching: 0,
                scanning: 0,
                added: Vec::new(),
                name: name.into(),
            }),
            wake: Condvar::new(),
            on_change,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Demo> {
        self.demo.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Advances the pretend work; sleeps for good while there is none.
    fn run(&self) {
        loop {
            let mut demo = self.lock();
            while !demo.busy() {
                demo = self.wake.wait(demo).unwrap_or_else(PoisonError::into_inner);
            }
            drop(demo);
            std::thread::sleep(TICK);
            let mut demo = self.lock();
            demo.step();
            let snapshot = demo.snapshot.clone();
            drop(demo);
            (self.on_change)(snapshot);
        }
    }
}

impl Engine for DemoEngine {
    fn send(&self, command: Command) {
        let mut demo = self.lock();
        demo.apply(command);
        let snapshot = demo.snapshot.clone();
        drop(demo);
        self.wake.notify_one();
        (self.on_change)(snapshot);
    }

    fn snapshot(&self) -> Snapshot {
        self.lock().snapshot.clone()
    }
}

/// A demo engine that also moves.
pub fn live(name: &str, on_change: OnChange) -> Arc<dyn Engine> {
    let engine = Arc::new(DemoEngine::new(name, on_change));
    let worker = engine.clone();
    std::thread::spawn(move || worker.run());
    engine
}
