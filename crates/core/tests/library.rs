#[path = "library/network.rs"]
mod network;
#[path = "library/repair.rs"]
mod repair;
#[path = "library/requests.rs"]
mod requests;
#[path = "library/scheduled.rs"]
mod scheduled;
#[path = "library/scope.rs"]
mod scope;
#[path = "library/viewer.rs"]
mod viewer;

mod common;

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use common::{Shared, World};
use image::{ImageFormat, ImageReader, RgbImage};
use komikdex_core::api::Timing;
use komikdex_core::auth::TokenStore;
use komikdex_core::engine::{
    Account, Command, Config, Delays, Engine, JobSteps, KOMIKDEX, LibraryJob, LibraryJobKind,
    LibraryJobState, MangaKey, MangaMatch, OptimizeSettings, Preview, Problem, QueuedState,
    RealEngine, Snapshot,
};
use komikdex_core::process::ProcessOptions;
use komikdex_core::{Result, Secret};
use serde_json::{Value, json};

#[derive(Default, Clone)]
struct MemoryStore(Arc<Mutex<Option<String>>>);

impl TokenStore for MemoryStore {
    fn load(&self) -> Result<Option<Secret>> {
        Ok(self.0.lock().unwrap().as_deref().map(Secret::new))
    }

    fn save(&self, token: &Secret) -> Result<()> {
        *self.0.lock().unwrap() = Some(token.expose().to_string());
        Ok(())
    }

    fn delete(&self) -> Result<()> {
        *self.0.lock().unwrap() = None;
        Ok(())
    }
}

/// Noisy, so that JPEG and PNG weigh far more than WebP.
fn noise(width: u32, height: u32, seed: u64) -> RgbImage {
    let mut rng = fastrand::Rng::with_seed(seed);
    RgbImage::from_fn(width, height, |_, _| image::Rgb([0; 3].map(|_| rng.u8(..))))
}

fn encoded(image: &RgbImage, format: ImageFormat) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    image.write_to(&mut out, format).unwrap();
    out.into_inner()
}

fn jpeg(width: u32, height: u32, quality: u8, seed: u64) -> Vec<u8> {
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality)
        .encode_image(&noise(width, height, seed))
        .unwrap();
    out
}

fn png(width: u32, height: u32, seed: u64) -> Vec<u8> {
    encoded(&noise(width, height, seed), ImageFormat::Png)
}

fn webp(width: u32, height: u32, seed: u64) -> Vec<u8> {
    let image = noise(width, height, seed);
    webp::Encoder::from_rgb(&image, width, height)
        .encode(60.0)
        .to_vec()
}

/// An EXIF segment saying the picture lies on its side.
fn sideways(jpeg: Vec<u8>) -> Vec<u8> {
    let mut exif = b"Exif\0\0MM\0\x2a\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0".to_vec();
    exif.extend([6, 0, 0, 0, 0, 0, 0]);
    let mut out = jpeg[..2].to_vec();
    out.extend([0xff, 0xe1]);
    out.extend((exif.len() as u16 + 2).to_be_bytes());
    out.extend(exif);
    out.extend(&jpeg[2..]);
    out
}

fn dimensions(data: &[u8]) -> (ImageFormat, (u32, u32)) {
    let reader = ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .unwrap();
    let format = reader.format().unwrap();
    (format, reader.into_dimensions().unwrap())
}

type Seen = Arc<(Mutex<Vec<Snapshot>>, Condvar)>;

struct Bench {
    world: Shared,
    base: String,
    _server: tokio::runtime::Runtime,
    data: tempfile::TempDir,
    backup: tempfile::TempDir,
    token: MemoryStore,
    seen: Seen,
    /// What the engine told the system about staying awake.
    awake: Arc<Mutex<Vec<bool>>>,
    engine: Option<RealEngine>,
}

fn komikdex(id: &str) -> MangaKey {
    MangaKey {
        site: KOMIKDEX,
        id: id.into(),
    }
}

fn settled(s: &Snapshot) -> bool {
    matches!(s.komikdex().account, Account::SignedIn { .. }) && s.library.loaded && !s.library.busy
}

fn job(s: &Snapshot) -> &LibraryJob {
    s.library.job.as_ref().unwrap()
}

/// A state from before the command may still arrive, with an old job or none.
fn under_way(s: &Snapshot) -> bool {
    s.library
        .job
        .as_ref()
        .is_some_and(|j| j.state == LibraryJobState::Running && !j.current.is_empty())
}

fn over(s: &Snapshot) -> bool {
    s.library.job.as_ref().is_some_and(|j| {
        matches!(
            j.state,
            LibraryJobState::Finished | LibraryJobState::Stopped
        )
    })
}

fn waiting(s: &Snapshot) -> Option<&str> {
    match s.library.job.as_ref().map(|j| &j.state) {
        Some(LibraryJobState::Waiting(why)) => Some(why),
        _ => None,
    }
}

impl Bench {
    /// Signed in, with the library loaded and a backup folder chosen.
    fn new(setup: impl FnOnce(&mut World)) -> Self {
        let server = tokio::runtime::Runtime::new().unwrap();
        let (world, base) = server.block_on(common::serve());
        world.lock().unwrap().library.can_optimize = true;
        setup(&mut world.lock().unwrap());
        let token = MemoryStore::default();
        token.save(&Secret::new("kdxd_test")).unwrap();
        let mut bench = Self {
            world,
            base,
            _server: server,
            data: tempfile::tempdir().unwrap(),
            backup: tempfile::tempdir().unwrap(),
            token,
            seen: Seen::default(),
            awake: Arc::default(),
            engine: None,
        };
        bench.start();
        bench.send(Command::LoadLibrary);
        bench.send(Command::SetBackupFolder(bench.backup.path().into()));
        bench.wait(settled);
        bench
    }

    fn config(&self) -> Config {
        Config {
            api_base: self.base.clone(),
            data_dir: self.data.path().to_path_buf(),
            token_store: Box::new(self.token.clone()),
            site_tokens: Arc::new(|_| Box::new(MemoryStore::default())),
            process: ProcessOptions::default(),
            open_browser: Arc::new(|_| {}),
            keep_awake: Arc::new({
                let told = self.awake.clone();
                move |on| told.lock().unwrap().push(on)
            }),
            zone: Default::default(),
            update: None,
            delays: Delays {
                api: Timing::fast(),
                search_debounce: Duration::from_millis(1),
                reconnect_min: Duration::from_millis(20),
                reconnect_max: Duration::from_millis(80),
                notify: Duration::from_millis(2),
                undo: Duration::from_millis(20),
                recheck: Duration::from_secs(30),
            },
        }
    }

    fn start(&mut self) {
        let seen = self.seen.clone();
        let engine = RealEngine::start(
            self.config(),
            Arc::new(move |snapshot| {
                seen.0.lock().unwrap().push(snapshot);
                seen.1.notify_all();
            }),
        );
        self.engine = Some(engine.unwrap());
    }

    fn send(&self, command: Command) {
        self.engine.as_ref().unwrap().send(command);
    }

    #[track_caller]
    fn wait_from(&self, mut next: usize, wanted: impl Fn(&Snapshot) -> bool) -> Snapshot {
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut seen = self.seen.0.lock().unwrap();
        loop {
            while next < seen.len() {
                if wanted(&seen[next]) {
                    return seen[next].clone();
                }
                next += 1;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "timed out; last state: {:#?}", seen.last());
            seen = self.seen.1.wait_timeout(seen, left).unwrap().0;
        }
    }

    /// The first state, from the newest one on, that satisfies `wanted`.
    #[track_caller]
    fn wait(&self, wanted: impl Fn(&Snapshot) -> bool) -> Snapshot {
        let newest = self.seen.0.lock().unwrap().len().saturating_sub(1);
        self.wait_from(newest, wanted)
    }

    /// Sends a command and waits for something it leads to.
    #[track_caller]
    fn after(&self, command: Command, wanted: impl Fn(&Snapshot) -> bool) -> Snapshot {
        // What was already on its way is not an answer to it.
        std::thread::sleep(Duration::from_millis(40));
        let next = self.seen.0.lock().unwrap().len();
        self.send(command);
        self.wait_from(next, wanted)
    }

    #[track_caller]
    fn run(&self, command: Command) -> LibraryJob {
        let s = self.after(command, |s| over(s) && settled(s));
        job(&s).clone()
    }

    #[track_caller]
    fn backup(&self) -> LibraryJob {
        self.run(Command::StartBackup(vec![komikdex("m1")]))
    }

    #[track_caller]
    fn optimize(&self) -> LibraryJob {
        self.run(Command::StartOptimize(vec!["m1".into()]))
    }

    fn set<T>(&self, change: impl FnOnce(&mut World) -> T) -> T {
        change(&mut self.world.lock().unwrap())
    }

    fn downloads(&self) -> usize {
        self.set(|w| std::mem::take(&mut w.library.downloads).len())
    }

    fn path(&self, path: &str) -> PathBuf {
        self.backup.path().join(path)
    }

    fn json(&self, path: &str) -> Value {
        serde_json::from_slice(&std::fs::read(self.path(path)).unwrap()).unwrap()
    }
}

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn two_chapters(world: &mut World) {
    world.add_chapter(
        "m1-1",
        1.0,
        vec![
            ("a.jpg", jpeg(300, 320, 95, 1)),
            ("b.webp", webp(301, 320, 2)),
        ],
    );
    world.add_chapter("m1-2", 2.5, vec![("a.png", png(302, 320, 3))]);
}

const FIRST: &str = "Judul Manga/Chapter 1 [Grup Lima]";
const SECOND: &str = "Judul Manga/Chapter 2.5 [Grup Lima]";

#[test]
fn the_library_counts_what_there_is_and_is_forgotten_on_sign_out() {
    let bench = Bench::new(two_chapters);
    let s = bench.wait(settled);
    let manga = &s.library.mangas[0];
    assert_eq!(manga.title, "Judul Manga");
    assert_eq!(
        (
            manga.chapters,
            manga.pages,
            manga.backed_up,
            manga.heavy_pages
        ),
        (2, 3, 0, 2)
    );
    assert!(s.library.can_optimize);
    assert_eq!(
        s.library.backup_folder.as_deref(),
        Some(bench.backup.path())
    );

    let s = bench.after(Command::SignOut(KOMIKDEX), |s| !s.library.loaded);
    assert!(s.library.mangas.is_empty() && s.library.job.is_none());
    assert!(s.library.backup_folder.is_some());

    // The next sign-in loads it again without being asked.
    bench.set(|w| w.approved = true);
    bench.after(Command::SignIn(KOMIKDEX), settled);
}

#[test]
fn a_website_without_the_routes_says_so() {
    let bench = Bench::new(two_chapters);
    bench.set(|w| w.library.unsupported = true);
    let s = bench.after(Command::LoadLibrary, |s| {
        !s.library.busy && s.library.error.is_some()
    });
    assert_eq!(
        s.library.error.as_deref(),
        Some("Situsnya belum mendukung fitur ini. Coba lagi nanti.")
    );
}

#[test]
fn a_folder_that_cannot_be_used_is_not_taken() {
    let bench = Bench::new(two_chapters);
    let missing = bench.path("tidak-ada");
    let s = bench.after(Command::SetBackupFolder(missing), |s| {
        s.library.error.is_some()
    });
    assert!(s.library.error.unwrap().contains("Pilih folder lain"));
    assert_eq!(
        s.library.backup_folder.as_deref(),
        Some(bench.backup.path())
    );
}

#[test]
fn folders_the_app_did_not_make_are_never_written_into() {
    let bench = Bench::new(two_chapters);
    let mine = bench.path("JUDUL manga");
    std::fs::create_dir(&mine).unwrap();
    std::fs::write(mine.join("punyaku.txt"), "punyaku").unwrap();
    bench.backup();
    assert_eq!(entries(&mine), ["punyaku.txt"]);
    assert_eq!(entries(&bench.path("Judul Manga (2)")).len(), 3);
}

#[test]
fn a_backup_holds_the_pages_and_says_what_they_are() {
    let bench = Bench::new(two_chapters);
    let done = bench.backup();
    assert_eq!(done.kind, LibraryJobKind::Backup);
    assert_eq!(done.state, LibraryJobState::Finished, "{done:?}");
    assert_eq!((done.chapters_done, done.chapters_total), (2, 2));
    assert_eq!((done.pages_done, done.pages_total), (3, 3));
    assert!(done.failures.is_empty(), "{done:?}");

    assert_eq!(entries(&bench.path("Judul Manga")).len(), 3);
    assert_eq!(
        entries(&bench.path(FIRST)),
        ["001.jpg", "002.webp", "chapter.json"]
    );
    let pages = bench.set(|w| w.page_bytes("m1-1"));
    assert_eq!(
        std::fs::read(bench.path(FIRST).join("001.jpg")).unwrap(),
        pages[0]
    );
    assert_eq!(
        std::fs::read(bench.path(FIRST).join("002.webp")).unwrap(),
        pages[1]
    );
    assert_eq!(done.bytes, {
        let second = bench.set(|w| w.page_bytes("m1-2"));
        pages
            .iter()
            .chain(&second)
            .map(|p| p.len() as u64)
            .sum::<u64>()
    });

    let chapter = bench.json(&format!("{FIRST}/chapter.json"));
    assert_eq!(chapter["format"], 1);
    assert_eq!(
        chapter["site"].as_str().unwrap().trim_end_matches('/'),
        bench.base
    );
    assert_eq!(
        (
            &chapter["mangaId"],
            &chapter["mangaTitle"],
            &chapter["chapterId"]
        ),
        (&json!("m1"), &json!("Judul Manga"), &json!("m1-1"))
    );
    assert_eq!(
        (
            &chapter["number"],
            &chapter["groupId"],
            &chapter["groupName"]
        ),
        (&json!(1.0), &json!(5), &json!("Grup Lima"))
    );
    assert_eq!(chapter["pages"][1]["entry"], "uploads/m1-1/b.webp");
    assert_eq!(chapter["pages"][1]["file"], "002.webp");
    let manga = bench.json("Judul Manga/manga.json");
    assert_eq!(
        (&manga["id"], &manga["title"]),
        (&json!("m1"), &json!("Judul Manga"))
    );
    assert_eq!(manga["details"]["author"], "Penulis");
    assert!(!bench.set(|w| w.token_leaked));

    let s = bench.wait(settled);
    assert_eq!(s.library.mangas[0].backed_up, 2);
    bench.downloads();
    let again = bench.backup();
    assert_eq!((again.chapters_total, bench.downloads()), (0, 0));
}

#[test]
fn renamed_folders_are_recognised_and_a_changed_chapter_reuses_its_pages() {
    let mut bench = Bench::new(two_chapters);
    bench.backup();
    std::fs::rename(bench.path("Judul Manga"), bench.path("Punyaku")).unwrap();
    std::fs::rename(
        bench.path("Punyaku/Chapter 1 [Grup Lima]"),
        bench.path("Punyaku/satu"),
    )
    .unwrap();
    std::fs::write(bench.path("Punyaku/satu/catatan.txt"), "punyaku").unwrap();
    bench.downloads();
    assert_eq!(bench.backup().chapters_total, 0);

    // A new first page: the other two move along.
    bench.set(|w| {
        w.objects
            .insert("uploads/m1-1/new.png".into(), png(305, 320, 9));
        w.library.chapters[0]
            .pages
            .insert(0, "uploads/m1-1/new.png".into());
        w.add_chapter("m1-3", 3.0, vec![("a.webp", webp(300, 320, 4))]);
    });
    // Also after closing the app, which forgets nothing that is in the folder.
    bench.engine = None;
    bench.seen = Seen::default();
    bench.start();
    bench.send(Command::LoadLibrary);
    bench.wait(|s| settled(s) && s.library.mangas[0].backed_up == 1);
    bench.downloads();
    let done = bench.backup();
    assert_eq!(
        (done.chapters_total, done.failures.len()),
        (2, 0),
        "{done:?}"
    );
    assert_eq!(
        bench.downloads(),
        2,
        "only the new page and the new chapter"
    );
    assert_eq!(
        entries(&bench.path("Punyaku/satu")),
        [
            "001.png",
            "002.jpg",
            "003.webp",
            "catatan.txt",
            "chapter.json"
        ]
    );
    assert_eq!(
        entries(&bench.path("Punyaku")),
        [
            "Chapter 2.5 [Grup Lima]",
            "Chapter 3 [Grup Lima]",
            "manga.json",
            "satu"
        ]
    );
    // What is gone from the website stays.
    bench.set(|w| w.library.chapters.remove(1));
    bench.backup();
    assert!(
        bench
            .path("Punyaku/Chapter 2.5 [Grup Lima]/001.png")
            .is_file()
    );
}

#[test]
fn a_broken_download_and_an_expired_address_are_tried_again() {
    let bench = Bench::new(two_chapters);
    bench.set(|w| {
        w.library.cut_short.insert("uploads/m1-1/a.jpg".into());
        w.library.expired.insert("uploads/m1-2/a.png".into());
    });
    // Left by an earlier run that was stopped.
    let leftover = bench.path(".kdx-tmp-0123456789abcdef");
    std::fs::create_dir_all(&leftover).unwrap();
    let done = bench.backup();
    assert_eq!(done.state, LibraryJobState::Finished, "{done:?}");
    assert!(done.failures.is_empty(), "{done:?}");
    assert!(!leftover.exists());
    assert_eq!(
        std::fs::read(bench.path(FIRST).join("001.jpg")).unwrap(),
        bench.set(|w| w.page_bytes("m1-1"))[0]
    );
    assert_eq!(bench.wait(settled).library.mangas[0].backed_up, 2);
}

#[test]
fn a_lost_connection_is_waited_out() {
    let bench = Bench::new(two_chapters);
    bench.set(|w| w.offline = true);
    bench.after(Command::StartBackup(vec![komikdex("m1")]), |s| {
        waiting(s).is_some_and(|w| w.contains("internet"))
    });
    bench.set(|w| w.offline = false);
    let s = bench.wait(over);
    assert_eq!(job(&s).state, LibraryJobState::Finished);
    assert_eq!(job(&s).chapters_done, 2);
}

#[test]
fn unreadable_pages_leave_an_incomplete_backup_that_is_tried_again() {
    let bench = Bench::new(two_chapters);
    bench.set(|w| w.library.no_url.insert("uploads/m1-1/b.webp".into()));
    let done = bench.backup();
    assert_eq!(done.failures.len(), 1, "{done:?}");
    assert_eq!(done.failures[0].chapter, "Judul Manga chapter 1");
    assert_eq!(entries(&bench.path(FIRST)), ["001.jpg", "chapter.json"]);
    assert_eq!(bench.wait(settled).library.mangas[0].backed_up, 1);

    bench.set(|w| w.library.no_url.clear());
    bench.downloads();
    let again = bench.backup();
    assert_eq!((again.chapters_total, again.failures.len()), (1, 0));
    assert_eq!(bench.downloads(), 1, "the readable page was kept");
    assert_eq!(
        entries(&bench.path(FIRST)),
        ["001.jpg", "002.webp", "chapter.json"]
    );

    // A complete copy is never traded for an incomplete one.
    bench.set(|w| {
        w.objects.remove("uploads/m1-1/b.webp");
        w.library.chapters[0].pages[1] = "uploads/m1-1/c.webp".into();
    });
    assert_eq!(bench.backup().failures.len(), 1);
    assert_eq!(
        entries(&bench.path(FIRST)),
        ["001.jpg", "002.webp", "chapter.json"]
    );
}

#[test]
fn stopping_signing_out_and_closing_end_a_job_cleanly() {
    let mut bench = Bench::new(two_chapters);
    let start = || Command::StartBackup(vec![komikdex("m1")]);
    bench.set(|w| w.library.download_delay = Duration::from_millis(200));
    bench.after(start(), under_way);
    // A second job is ignored while one runs.
    bench.send(Command::StartOptimize(vec!["m1".into()]));
    let s = bench.after(Command::StopLibraryJob, over);
    assert_eq!(
        (job(&s).state.clone(), job(&s).kind),
        (LibraryJobState::Stopped, LibraryJobKind::Backup)
    );
    bench.wait(settled);

    bench.after(start(), under_way);
    let s = bench.after(Command::SignOut(KOMIKDEX), |s| !s.library.loaded);
    assert!(s.library.job.is_none());
    bench.set(|w| w.approved = true);
    bench.after(Command::SignIn(KOMIKDEX), settled);

    bench.after(start(), under_way);
    let closing = Instant::now();
    bench.engine = None;
    assert!(closing.elapsed() < Duration::from_secs(5));
    bench.seen = Seen::default();
    bench.start();
    bench.send(Command::LoadLibrary);
    let s = bench.wait(settled);
    assert!(s.library.job.is_none(), "not resumed by itself");

    bench.set(|w| w.library.download_delay = Duration::ZERO);
    assert_eq!(bench.backup().state, LibraryJobState::Finished);
    assert_eq!(bench.wait(settled).library.mangas[0].backed_up, 2);
    let left = entries(&bench.path("Judul Manga"));
    assert!(left.iter().all(|n| !n.starts_with(".kdx")), "{left:?}");
}

#[test]
fn a_restored_chapter_is_uploaded_exactly_as_it_was() {
    let bench = Bench::new(|w| {
        w.add_chapter(
            "m1-1",
            1.0,
            vec![("a.webp", webp(300, 320, 1)), ("b.webp", webp(301, 320, 2))],
        );
        w.add_chapter(
            "m1-2",
            2.5,
            (0..11)
                .map(|i| {
                    let name: &'static str = Box::leak(format!("{i}.png").into_boxed_str());
                    (name, png(300 + i, 320, u64::from(i)))
                })
                .collect(),
        );
        w.add_chapter(
            "m1-3",
            3.0,
            vec![
                ("a.jpg", jpeg(300, 320, 90, 7)),
                ("b.webp", webp(301, 320, 8)),
            ],
        );
    });
    bench.backup();
    let s = bench.after(Command::RestoreBackup(bench.backup.path().into()), |s| {
        s.notice.is_some() && !s.scanning
    });
    assert_eq!(
        s.notice.as_deref(),
        Some("Semua chapter di cadangan ini masih ada di situs.")
    );

    let originals = bench.set(|w| {
        let originals: Vec<Vec<Vec<u8>>> = ["m1-1", "m1-2", "m1-3"]
            .iter()
            .map(|id| w.page_bytes(id))
            .collect();
        w.library.chapters.clear();
        originals
    });
    let s = bench.after(Command::RestoreBackup(bench.backup.path().into()), |s| {
        s.drafts.len() == 3 && !s.scanning && s.drafts.iter().all(|d| d.problems.is_empty())
    });
    for (draft, number) in s.drafts.iter().zip(["1", "2.5", "3"]) {
        assert_eq!(draft.number, number);
        assert_eq!(draft.title, format!("Ch. {number}"));
        assert_eq!(draft.targets[0].group, Some(5));
        assert!(matches!(&draft.targets[0].manga, MangaMatch::Found(m) if m.id == "m1"));
        assert!(draft.warnings.is_empty(), "{:?}", draft.warnings);
    }
    let ids = s.drafts.iter().map(|d| d.id).collect();
    bench.after(Command::Start(ids), |s| {
        s.queue.len() == 3 && s.queue.iter().all(|q| q.state == QueuedState::Done)
    });
    bench.set(|w| {
        for (chapter, original) in w.chapters.iter().zip(&originals) {
            let sent: Vec<&Vec<u8>> = chapter.2.iter().map(|k| &w.objects[k]).collect();
            assert!(
                sent.iter().copied().eq(original),
                "chapter {} changed",
                chapter.1
            );
        }
        assert_eq!(w.chapters.len(), 3);
        assert_eq!(w.finalize_compressed, [true, false, false]);
    });
}

#[test]
fn one_chapter_folder_brings_its_own_description() {
    let bench = Bench::new(two_chapters);
    bench.backup();
    std::fs::rename(bench.path(SECOND), bench.path("Judul Manga/99")).unwrap();
    // The group is not one of this account's, and the manga is gone.
    bench.set(|w| {
        w.library.chapters.clear();
        w.manga = vec![("m9".into(), "Judul Manga".into(), Value::Null)];
    });
    let folder = bench.path("Judul Manga/99");
    let s = bench.after(Command::AddPaths(vec![folder]), |s| {
        s.drafts
            .first()
            .is_some_and(|d| matches!(&d.targets[0].manga, MangaMatch::Found(m) if m.id == "m9"))
    });
    let draft = &s.drafts[0];
    assert_eq!(
        (draft.number.as_str(), draft.title.as_str()),
        ("2.5", "Ch. 2.5")
    );
    assert!(draft.warnings.is_empty(), "{:?}", draft.warnings);
    assert_eq!(draft.problems, Vec::<Problem>::new());
}

fn kinds(world: &mut World) {
    world.add_chapter(
        "m1-1",
        1.0,
        vec![
            ("0.jpg", jpeg(400, 600, 100, 1)),
            ("1.PNG.png", png(400, 800, 2)),
            ("2.jpeg", sideways(jpeg(600, 400, 100, 3))),
            ("3.png", png(3000, 400, 4)),
            ("4.webp", webp(400, 400, 5)),
            ("5.jpg", jpeg(400, 400, 5, 6)),
            ("6.png", png(400, 400, 7)),
        ],
    );
    world.library.no_url.insert("uploads/m1-1/6.png".into());
}

#[test]
fn optimising_shrinks_heavy_pages_and_can_be_undone() {
    let bench = Bench::new(kinds);
    let originals = bench.set(|w| w.page_bytes("m1-1"));
    assert_eq!(bench.wait(settled).library.mangas[0].heavy_pages, 6);
    let done = bench.optimize();
    assert_eq!(done.kind, LibraryJobKind::Optimize);
    assert_eq!(done.state, LibraryJobState::Finished, "{done:?}");
    assert!(done.failures.is_empty(), "{done:?}");
    assert_eq!((done.chapters_done, done.chapters_total), (1, 1));

    let pages = bench.set(|w| w.page_bytes("m1-1"));
    assert_eq!(pages.len(), originals.len());
    for (i, size) in [
        (0, (400, 600)),
        (1, (400, 800)),
        (2, (400, 600)),
        (3, (2500, 333)),
    ] {
        assert_eq!(dimensions(&pages[i]), (ImageFormat::WebP, size), "page {i}");
    }
    assert_eq!(pages[4..], originals[4..], "webp, not worth it, no address");
    let saved: usize = (0..4).map(|i| originals[i].len() - pages[i].len()).sum();
    assert_eq!(done.bytes, saved as u64);
    assert!(!bench.set(|w| w.token_leaked));

    let s = bench.wait(settled);
    // Only the page without an address is left.
    assert_eq!(s.library.mangas[0].heavy_pages, 1);
    let record = &s.library.optimized[0];
    assert_eq!(
        (
            record.id.as_str(),
            record.manga.as_str(),
            record.number.as_str()
        ),
        ("m1-1", "Judul Manga", "1")
    );
    assert_eq!((record.pages, record.saved), (4, saved as u64));
    assert!(record.restorable_until > 4_000_000_000);

    // What was not worth it is not downloaded again.
    bench.downloads();
    bench.optimize();
    assert_eq!(bench.downloads(), 0);

    let s = bench.after(Command::RestoreImages("m1-1".into()), |s| {
        s.library.optimized.is_empty() && settled(s)
    });
    assert_eq!(bench.set(|w| w.page_bytes("m1-1")), originals);
    assert_eq!(s.library.mangas[0].heavy_pages, 1, "not offered again");
    bench.optimize();
    assert_eq!(bench.downloads(), 0);
    assert_eq!(bench.set(|w| w.page_bytes("m1-1")), originals);
}

#[test]
fn a_long_strip_is_cut_and_can_be_put_back() {
    let bench = Bench::new(|w| {
        let pages = vec![
            ("0.jpg", jpeg(400, 600, 100, 1)),
            ("1.jpg", jpeg(400, 2000, 100, 2)),
            ("2.jpg", jpeg(400, 600, 100, 3)),
        ];
        w.add_chapter("m1-1", 1.0, pages);
    });
    let originals = bench.set(|w| w.page_bytes("m1-1"));
    let done = bench.optimize();
    assert!(done.failures.is_empty(), "{done:?}");
    assert_eq!((done.pages_done, done.pages_total), (3, 3));
    let pages = bench.set(|w| w.page_bytes("m1-1"));
    let sizes: Vec<_> = pages.iter().map(|p| dimensions(p).1).collect();
    assert_eq!(
        sizes,
        [
            (400, 600),
            (400, 533),
            (400, 533),
            (400, 533),
            (400, 401),
            (400, 600)
        ]
    );
    let bytes = |pages: &[Vec<u8>]| pages.iter().map(Vec::len).sum::<usize>();
    assert_eq!(done.bytes as usize, bytes(&originals) - bytes(&pages));
    assert_eq!(bench.wait(settled).library.optimized[0].pages, 3);

    bench.after(Command::RestoreImages("m1-1".into()), |s| {
        s.library.optimized.is_empty() && settled(s)
    });
    assert_eq!(bench.set(|w| w.page_bytes("m1-1")), originals);
}

#[test]
fn many_slices_are_sent_in_parts() {
    // Eight slices each, of which a request holds 200.
    let bench = Bench::new(|w| {
        let pages = (0..30u64)
            .map(|i| {
                let name: &'static str = Box::leak(format!("{i}.png").into_boxed_str());
                (name, png(60, 640, i))
            })
            .collect();
        w.add_chapter("m1-1", 1.0, pages);
    });
    let done = bench.optimize();
    assert!(done.failures.is_empty(), "{done:?}");
    assert_eq!((done.pages_done, done.pages_total), (30, 30));
    assert_eq!(bench.set(|w| w.library.batches.clone()), [25, 5]);
    assert_eq!(bench.set(|w| w.page_bytes("m1-1").len()), 240);
}

fn many(count: u32) -> impl FnOnce(&mut World) {
    move |w| {
        let pages = (0..count)
            .map(|i| {
                let name: &'static str = Box::leak(format!("{i}.png").into_boxed_str());
                (name, png(300, 8, u64::from(i)))
            })
            .collect();
        w.add_chapter("m1-1", 1.0, pages);
    }
}

#[test]
fn pages_are_replaced_fifty_at_a_time() {
    let bench = Bench::new(many(60));
    let done = bench.optimize();
    assert_eq!((done.pages_done, done.pages_total), (60, 60), "{done:?}");
    assert_eq!(bench.set(|w| w.library.batches.clone()), [50, 10]);
    assert_eq!(bench.wait(settled).library.optimized[0].pages, 60);
}

#[test]
fn several_chapters_at_once_lose_nothing() {
    let bench = Bench::new(|w| {
        for chapter in 0..7u64 {
            let page = |i| png(300, 80, chapter * 10 + i);
            let pages = vec![("0.png", page(0)), ("1.png", page(1)), ("2.png", page(2))];
            let id: &'static str = Box::leak(format!("m1-{chapter}").into_boxed_str());
            w.add_chapter(id, chapter as f64, pages);
        }
    });
    bench.after(Command::SetAllThreads(true), |s| s.library.all_threads);
    let done = bench.optimize();
    assert!(done.failures.is_empty(), "{done:?}");
    assert_eq!((done.chapters_done, done.pages_done), (7, 21));
    assert_eq!(done.steps, JobSteps::default());
    let optimized = bench.wait(settled).library.optimized;
    assert_eq!(optimized.iter().map(|c| c.pages).sum::<usize>(), 21);
}

#[test]
fn a_changed_chapter_is_redone_twice_at_most() {
    let bench = Bench::new(many(2));
    bench.set(|w| w.library.conflicts = 2);
    let done = bench.optimize();
    assert!(done.failures.is_empty(), "{done:?}");
    assert_eq!(bench.set(|w| w.library.batches.clone()), [2]);

    let bench = Bench::new(many(2));
    bench.set(|w| w.library.conflicts = 3);
    let done = bench.optimize();
    assert_eq!(done.failures.len(), 1, "{done:?}");
    let s = bench.wait(settled);
    assert!(s.library.optimized.is_empty(), "nothing was replaced");
}

#[test]
fn refused_pages_are_reported_and_the_rest_replaced() {
    let bench = Bench::new(many(3));
    bench.set(|w| w.library.reject = vec![1]);
    let done = bench.optimize();
    assert_eq!(done.failures[0].message, "Halaman 2 ditolak: Bukan webp");
    assert_eq!(done.pages_done, 3);
    assert_eq!(bench.set(|w| w.library.batches.clone()), [2]);
    assert_eq!(bench.wait(settled).library.optimized[0].pages, 2);
}

#[test]
fn a_lost_answer_is_learnt_from_the_chapter() {
    let bench = Bench::new(many(2));
    bench.set(|w| w.library.lose_answer = true);
    let done = bench.optimize();
    assert!(done.failures.is_empty(), "{done:?}");
    assert_eq!((done.pages_done, done.bytes > 0), (2, true));
    assert_eq!(bench.set(|w| w.library.batches.clone()), [2]);
    assert_eq!(bench.wait(settled).library.optimized[0].pages, 2);
}

#[test]
fn optimising_lets_uploads_go_first() {
    let bench = Bench::new(two_chapters);
    let folder = bench.data.path().join("baru/Judul Manga/Ch 9");
    std::fs::create_dir_all(&folder).unwrap();
    noise(300, 320, 1).save(folder.join("1.png")).unwrap();
    let s = bench.after(Command::AddPaths(vec![folder]), |s| {
        s.drafts.first().is_some_and(|d| d.problems.is_empty())
    });
    bench.set(|w| w.put_delay = Duration::from_millis(300));
    bench.send(Command::Start(vec![s.drafts[0].id]));
    bench.after(Command::StartOptimize(vec!["m1".into()]), |s| {
        waiting(s) == Some("Menunggu unggahan selesai")
    });
    assert_eq!(bench.downloads(), 0);
    let s = bench.wait(over);
    assert_eq!(s.queue[0].state, QueuedState::Done);
    assert_eq!(job(&s).state, LibraryJobState::Finished);
}

#[test]
fn optimising_needs_the_permission() {
    let bench = Bench::new(two_chapters);
    bench.set(|w| w.library.can_optimize = false);
    let done = bench.optimize();
    assert_eq!(done.state, LibraryJobState::Stopped);
    assert!(done.failures[0].message.contains("tidak boleh"), "{done:?}");
    assert_eq!(bench.downloads(), 0);
}

#[test]
fn settings_are_kept_and_give_skipped_pages_another_chance() {
    let mut bench = Bench::new(kinds);
    bench.optimize();
    assert_eq!(bench.wait(settled).library.mangas[0].heavy_pages, 1);
    let settings = OptimizeSettings {
        quality: 40,
        min_saving: 1,
        ..Default::default()
    };
    let s = bench.after(Command::SetOptimizeSettings(settings), |s| {
        s.library.settings == settings
    });
    // The one that was not worth it, and the one without an address.
    assert_eq!(s.library.mangas[0].heavy_pages, 2);

    bench.engine = None;
    bench.seen = Seen::default();
    bench.start();
    let s = bench.after(Command::LoadLibrary, settled);
    assert_eq!(s.library.settings, settings);
}

#[test]
fn a_preview_changes_nothing() {
    let bench = Bench::new(kinds);
    let originals = bench.set(|w| w.page_bytes("m1-1"));
    let preview = |mangas: Vec<String>, nth| Command::PreviewOptimize {
        mangas,
        settings: OptimizeSettings::default(),
        nth,
    };
    // Being busy may pass too quickly to be seen, so the answer has to be new.
    let mut last = Preview::default();
    let mut answer = |command| {
        let s = bench.after(command, |s| {
            !s.library.preview.busy && s.library.preview != last
        });
        last = s.library.preview.clone();
        last.clone()
    };
    let mut pages = std::collections::HashSet::new();
    for nth in 0..3 {
        let shown = answer(preview(vec!["m1".into()], nth));
        if let Some(sample) = &shown.sample {
            assert!(sample.after.bytes > 0);
            pages.insert(sample.page.clone());
        } else {
            assert!(shown.error.is_some());
        }
    }
    assert!(pages.len() > 1, "{pages:?}");
    assert_eq!(bench.set(|w| w.page_bytes("m1-1")), originals);

    // The page looked at last is still there for other settings.
    answer(preview(vec!["m1".into()], 0));
    bench.downloads();
    let mut other = preview(vec!["m1".into()], 0);
    if let Command::PreviewOptimize { settings, .. } = &mut other {
        settings.quality = 40;
    }
    assert_eq!(answer(other).sample.unwrap().settings.quality, 40);
    assert_eq!(bench.downloads(), 0);

    let nothing = answer(preview(vec!["tidak-ada".into()], 0));
    assert_eq!(
        nothing.error.as_deref(),
        Some("Tidak ada halaman yang bisa dicoba.")
    );
}

#[test]
fn an_estimate_covers_every_heavy_page_and_changes_nothing() {
    let bench = Bench::new(many(60));
    let originals = bench.set(|w| w.page_bytes("m1-1"));
    let tries = vec![
        OptimizeSettings::default(),
        OptimizeSettings {
            min_saving: 100,
            ..Default::default()
        },
    ];
    let command = Command::EstimateOptimize {
        mangas: vec!["m1".into()],
        tries,
    };
    let s = bench.after(command.clone(), |s| s.library.estimate.sampled > 0);
    let estimate = &s.library.estimate;
    assert_eq!((estimate.sampled, estimate.heavy_pages), (4, 60));
    let all: usize = originals.iter().map(Vec::len).sum();
    assert!(estimate.before.abs_diff(all as u64) < all as u64 / 10);
    assert!(estimate.after[0] < estimate.before);
    assert!(estimate.likeness[0] < 1000);
    // Settings that would replace next to nothing.
    assert!(estimate.after[1] > estimate.before * 9 / 10);
    assert_eq!(bench.downloads(), 4);
    assert_eq!(bench.set(|w| w.page_bytes("m1-1")), originals);

    // Known already, until something was optimised.
    bench.send(command);
    bench.optimize();
    let s = bench.wait(settled);
    assert_eq!(s.library.estimate.sampled, 0);
}

fn refused(s: &Snapshot) -> bool {
    s.komikdex().outdated.is_some()
}

#[test]
fn an_old_version_stops_a_library_job_without_failures() {
    let bench = Bench::new(two_chapters);
    bench.set(|w| w.outdated_from = Some(("/desktop/library/chapters", 2)));
    let s = bench.after(Command::StartBackup(vec![komikdex("m1")]), |s| {
        refused(s) && over(s)
    });
    assert_eq!(job(&s).state, LibraryJobState::Stopped);
    assert_eq!(job(&s).failures, []);
    assert!(matches!(s.komikdex().account, Account::SignedIn { .. }));
    let asked = bench.set(|w| w.requests.len());
    // Nothing starts and nothing is asked.
    bench.send(Command::StartBackup(vec![komikdex("m1")]));
    bench.send(Command::StartOptimize(vec!["m1".into()]));
    bench.send(Command::LoadLibrary);
    bench.send(Command::RestoreImages("m1-1".into()));
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(bench.set(|w| w.requests.len()), asked);

    bench.set(|w| w.outdated = false);
    bench.after(Command::CheckVersion, |s| {
        s.komikdex().outdated.is_none() && settled(s)
    });
    // The stopped job may still be shown at first, so wait for the new one's end.
    bench.after(Command::StartBackup(vec![komikdex("m1")]), |s| {
        settled(s)
            && s.library.mangas[0].backed_up == 2
            && job(s).state == LibraryJobState::Finished
    });
}

#[test]
fn a_refused_replacement_leaves_the_page_as_it_was() {
    let bench = Bench::new(two_chapters);
    let pages = bench.set(|w| w.page_bytes("m1-1"));
    // The addresses are given out, the replacement itself is refused.
    bench.set(|w| w.outdated_from = Some(("/desktop/library/chapters/m1-1/replacements", 2)));
    let s = bench.after(Command::StartOptimize(vec!["m1".into()]), |s| {
        refused(s) && over(s)
    });
    assert_eq!(job(&s).failures, []);
    // The other chapter may have been through already.
    let optimized = &s.library.optimized;
    assert!(optimized.iter().all(|c| c.id != "m1-1"), "{optimized:?}");
    assert_eq!(bench.set(|w| w.page_bytes("m1-1")), pages);
}

#[test]
fn a_library_that_cannot_be_loaded_says_why() {
    let mut bench = Bench::new(two_chapters);
    bench.engine = None;
    bench.seen = Seen::default();
    bench.set(|w| w.outdated = true);
    bench.start();
    bench.wait(|s| refused(s) && matches!(s.komikdex().account, Account::SignedIn { .. }));
    let s = bench.after(Command::LoadLibrary, |s| s.library.error.is_some());
    assert!(!s.library.loaded && !s.library.busy);

    bench.set(|w| w.outdated = false);
    let s = bench.after(Command::CheckVersion, settled);
    assert_eq!(s.library.error, None);
}
