mod common;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use common::{Finalize, Shared};
use komikdex_core::api::Timing;
use komikdex_core::auth::TokenStore;
use komikdex_core::engine::{
    AccessState, Account, Command, Config, Delays, Draft, Engine, GroupRef, KOMIKDEX, KeepAwake,
    MangaMatch, MangaRef, NewTitle, Problem, QueuedState, RealEngine, Snapshot, UpdateState,
    ViewAs,
};
use komikdex_core::process::ProcessOptions;
use komikdex_core::schedule::{self, Gap, Plan, Publish, Schedule, WallTime, Zone};
use komikdex_core::update::UpdateConfig;
use komikdex_core::{Error, Result, Secret};
use serde_json::json;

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

type Seen = Arc<(Mutex<Vec<(Instant, Snapshot)>>, Condvar)>;

struct Bench {
    world: Shared,
    base: String,
    /// Keeps the fake server running.
    _server: tokio::runtime::Runtime,
    data: tempfile::TempDir,
    files: tempfile::TempDir,
    token: MemoryStore,
    seen: Seen,
    engine: Option<RealEngine>,
    notify: Duration,
    reconnect: Duration,
    undo: Duration,
    update: Option<UpdateConfig>,
    /// What the engine said about staying awake.
    awake: Arc<Mutex<Vec<bool>>>,
}

fn delays() -> Delays {
    Delays {
        api: Timing::fast(),
        search_debounce: Duration::from_millis(1),
        reconnect_min: Duration::from_millis(20),
        reconnect_max: Duration::from_millis(80),
        notify: Duration::from_millis(2),
        undo: Duration::from_millis(20),
        recheck: Duration::from_millis(30),
    }
}

fn state_of(snapshot: &Snapshot) -> Vec<&QueuedState> {
    snapshot.queue.iter().map(|q| &q.state).collect()
}

fn all_done(snapshot: &Snapshot) -> bool {
    !snapshot.queue.is_empty() && snapshot.queue.iter().all(|q| q.state == QueuedState::Done)
}

fn ready(count: usize) -> impl Fn(&Snapshot) -> bool {
    move |s| s.drafts.len() == count && s.drafts.iter().all(|d| d.problems.is_empty())
}

fn ids(snapshot: &Snapshot) -> Vec<u64> {
    snapshot.drafts.iter().map(|d| d.id).collect()
}

fn uploading(s: &Snapshot) -> bool {
    matches!(
        s.queue.first().map(|q| &q.state),
        Some(QueuedState::Uploading { .. })
    )
}

impl Bench {
    fn new() -> Self {
        let server = tokio::runtime::Runtime::new().unwrap();
        let (world, base) = server.block_on(common::serve());
        let token = MemoryStore::default();
        token.save(&Secret::new("kdxd_test")).unwrap();
        Self {
            world,
            base,
            _server: server,
            data: tempfile::tempdir().unwrap(),
            files: tempfile::tempdir().unwrap(),
            token,
            seen: Seen::default(),
            engine: None,
            notify: delays().notify,
            reconnect: Duration::from_millis(20),
            undo: delays().undo,
            update: None,
            awake: Arc::default(),
        }
    }

    fn keep_awake(&self) -> KeepAwake {
        let told = self.awake.clone();
        Arc::new(move |on| told.lock().unwrap().push(on))
    }

    fn started() -> Self {
        let mut bench = Self::new();
        bench.start();
        bench.wait(signed_in);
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
            keep_awake: self.keep_awake(),
            zone: Zone(|_| 7 * 3600),
            update: self.update.clone(),
            delays: Delays {
                notify: self.notify,
                reconnect_min: self.reconnect,
                reconnect_max: self.reconnect * 4,
                undo: self.undo,
                ..delays()
            },
        }
    }

    fn try_start(&self) -> Result<RealEngine> {
        let seen = self.seen.clone();
        RealEngine::start(
            self.config(),
            Arc::new(move |snapshot| {
                seen.0.lock().unwrap().push((Instant::now(), snapshot));
                seen.1.notify_all();
            }),
        )
    }

    fn start(&mut self) {
        self.engine = Some(self.try_start().unwrap());
    }

    /// Closes the app and opens it again.
    fn restart(&mut self) {
        self.engine = None;
        // The old engine may still be delivering its last state.
        self.seen = Seen::default();
        self.start();
    }

    fn send(&self, command: Command) {
        self.engine.as_ref().unwrap().send(command);
    }

    /// The first state, from the newest one on, that satisfies `wanted`.
    #[track_caller]
    fn wait(&self, wanted: impl Fn(&Snapshot) -> bool) -> Snapshot {
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut seen = self.seen.0.lock().unwrap();
        let mut next = seen.len().saturating_sub(1);
        loop {
            while next < seen.len() {
                if wanted(&seen[next].1) {
                    return seen[next].1.clone();
                }
                next += 1;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "timed out; last state: {:#?}", seen.last());
            seen = self.seen.1.wait_timeout(seen, left).unwrap().0;
        }
    }

    /// A chapter folder with `pages` images, under a series folder.
    fn chapter(&self, path: &str, pages: usize) -> PathBuf {
        let folder = self.files.path().join(path);
        std::fs::create_dir_all(&folder).unwrap();
        for i in 0..pages {
            let image =
                image::RgbImage::from_pixel(300 + i as u32, 320, image::Rgb([i as u8, 9, 9]));
            image.save(folder.join(format!("{}.png", i + 1))).unwrap();
        }
        folder
    }

    fn path(&self, path: &str) -> PathBuf {
        self.files.path().join(path)
    }

    fn add(&self, paths: &[&Path]) {
        self.send(Command::AddPaths(
            paths.iter().map(|p| p.to_path_buf()).collect(),
        ));
    }

    /// Adds chapters of "Judul Manga" and waits until they can start.
    fn drafts(&self, numbers: &[u32]) -> Snapshot {
        for n in numbers {
            // More than are sent at once, so "uploading" lasts long enough to be seen.
            self.chapter(&format!("Judul Manga/Ch {n}"), 6);
        }
        self.add(&[&self.path("Judul Manga")]);
        self.wait(ready(numbers.len()))
    }

    fn published(&self) -> Vec<f64> {
        let world = self.world.lock().unwrap();
        assert!(!world.token_leaked);
        world.chapters.iter().map(|c| c.1).collect()
    }

    fn set(&self, change: impl FnOnce(&mut common::World)) {
        change(&mut self.world.lock().unwrap());
    }

    /// Slow enough to act while a chapter is being sent.
    fn slow_uploads(&self, millis: u64) {
        self.set(|w| w.put_delay = Duration::from_millis(millis));
    }

    fn work_dirs(&self) -> usize {
        std::fs::read_dir(self.data.path().join("work")).map_or(0, |d| d.count())
    }
}

fn signed_in(s: &Snapshot) -> bool {
    matches!(s.komikdex().account, Account::SignedIn { .. }) && !s.komikdex().groups.is_empty()
}

#[test]
fn a_dropped_series_is_edited_and_uploaded_in_order() {
    let bench = Bench::started();
    for n in [10, 2, 1] {
        bench.chapter(&format!("Judul Manga/Ch {n}"), 2);
    }
    bench.add(&[&bench.path("Judul Manga")]);
    let s = bench.wait(ready(3));
    let numbers: Vec<&str> = s.drafts.iter().map(|d| d.number.as_str()).collect();
    assert_eq!(numbers, ["1", "2", "10"]);
    let first: &Draft = &s.drafts[0];
    assert_eq!(
        first.targets[0].manga,
        MangaMatch::Found(MangaRef {
            id: "m1".into(),
            title: "Judul Manga".into()
        })
    );
    assert_eq!((first.targets[0].group, first.pages), (Some(5), 2));
    assert_eq!(first.guessed_series, "Judul Manga");

    bench.send(Command::SetNumber(s.drafts[2].id, "3,5".into()));
    bench.send(Command::SetTitle(s.drafts[2].id, " Akhir ".into()));
    // Adding the same folders again does nothing.
    bench.add(&[&bench.path("Judul Manga"), &bench.path("Judul Manga/Ch 1")]);
    bench.send(Command::Start(ids(&s)));
    let s = bench.wait(all_done);
    assert!(s.drafts.is_empty());
    assert_eq!(
        (s.queue[2].number.as_str(), s.queue[2].title.as_str()),
        ("3.5", "Akhir")
    );
    assert_eq!(s.queue[0].group, "Grup Lima");
    assert_eq!(bench.published(), [1.0, 2.0, 3.5]);
    assert_eq!(bench.world.lock().unwrap().searches, ["Judul Manga"]);

    bench.send(Command::ClearFinished);
    bench.wait(|s| s.queue.is_empty());
}

#[test]
fn the_queue_and_drafts_survive_a_restart() {
    let mut bench = Bench::started();
    bench.slow_uploads(60);
    let s = bench.drafts(&[1, 2, 3]);
    bench.send(Command::Start(ids(&s)[..2].to_vec()));
    bench.wait(uploading);
    bench.restart();
    let s = bench.engine.as_ref().unwrap().snapshot();
    assert_eq!((s.drafts.len(), s.queue.len()), (1, 2), "{s:?}");
    // Waiting items continue by themselves.
    bench.wait(|s| all_done(s) && ready(1)(s));
    assert_eq!(bench.published(), [1.0, 2.0]);
}

#[test]
fn the_upload_quality_is_remembered() {
    let mut bench = Bench::started();
    bench.wait(signed_in);
    let set = |bench: &Bench, quality| {
        bench.send(Command::SetUploadQuality(quality));
        bench.wait(|s| s.upload_quality == quality);
    };
    set(&bench, Some(60));
    bench.restart();
    assert_eq!(bench.wait(signed_in).upload_quality, Some(60));
    set(&bench, None);
    bench.restart();
    assert_eq!(bench.wait(signed_in).upload_quality, None);
}

#[test]
fn closing_the_app_does_not_start_the_next_chapter() {
    let mut bench = Bench::started();
    bench.slow_uploads(60);
    let s = bench.drafts(&[1, 2]);
    bench.send(Command::Start(ids(&s)));
    bench.wait(uploading);
    bench.engine = None;
    assert!(bench.published().is_empty(), "{:?}", bench.published());
}

#[test]
fn a_failed_title_search_is_tried_again_with_the_next_folder() {
    let bench = Bench::started();
    bench.set(|w| w.offline = true);
    let first = bench.chapter("Judul Manga/Ch 1", 1);
    bench.add(&[&first]);
    bench.wait(|s| {
        s.drafts
            .first()
            .is_some_and(|d| d.targets[0].manga == MangaMatch::Unsure(Vec::new()))
    });
    bench.set(|w| w.offline = false);
    let second = bench.chapter("Judul Manga/Ch 2", 1);
    bench.add(&[&second]);
    bench.wait(ready(2));
}

#[test]
fn pause_keeps_the_chapter_waiting_and_resume_finishes_it() {
    let mut bench = Bench::started();
    bench.slow_uploads(60);
    let s = bench.drafts(&[1, 2]);
    bench.send(Command::Start(ids(&s)));
    bench.wait(uploading);
    bench.send(Command::Pause);
    bench.wait(|s| s.paused && state_of(s) == [&QueuedState::Waiting, &QueuedState::Waiting]);
    // Still paused after a restart.
    bench.restart();
    let s = bench.wait(signed_in);
    assert!(s.paused);
    std::thread::sleep(Duration::from_millis(100));
    assert!(bench.published().is_empty());
    bench.send(Command::Resume);
    bench.wait(|s| !s.paused && all_done(s));
    assert_eq!(bench.published(), [1.0, 2.0]);
}

#[test]
fn a_lost_connection_pauses_and_recovers_by_itself() {
    let bench = Bench::started();
    let s = bench.drafts(&[1, 2]);
    bench.set(|w| w.offline = true);
    bench.send(Command::Start(ids(&s)));
    let s = bench.wait(|s| s.paused && s.notice.is_some());
    assert_eq!(state_of(&s), [&QueuedState::Waiting, &QueuedState::Waiting]);
    // Several automatic attempts fail without failing the chapter.
    std::thread::sleep(Duration::from_millis(200));
    bench.set(|w| w.offline = false);
    let s = bench.wait(all_done);
    assert!(!s.paused && s.notice.is_none(), "{s:?}");
    assert_eq!(bench.published(), [1.0, 2.0]);
}

#[test]
fn an_ended_session_keeps_the_queue_until_signing_in_again() {
    let bench = Bench::started();
    let s = bench.drafts(&[1, 2]);
    bench.set(|w| w.revoked = true);
    bench.send(Command::Start(ids(&s)));
    let s = bench.wait(|s| matches!(s.komikdex().account, Account::SignedOut { .. }));
    let Account::SignedOut { reason } = &s.komikdex().account else {
        unreachable!()
    };
    assert!(
        reason.as_ref().unwrap().contains("Masuk lagi"),
        "{reason:?}"
    );
    assert_eq!(state_of(&s), [&QueuedState::Waiting, &QueuedState::Waiting]);
    assert!(bench.token.load().unwrap().is_none());

    bench.send(Command::SignIn(KOMIKDEX));
    let s = bench.wait(
        |s| matches!(&s.komikdex().account, Account::SigningIn { code, .. } if !code.is_empty()),
    );
    let Account::SigningIn { code, url } = &s.komikdex().account else {
        unreachable!()
    };
    assert_eq!(
        (code.as_str(), url.ends_with("/verify")),
        ("ABCD-1234", true)
    );
    bench.set(|w| w.approved = true);
    bench.wait(all_done);
    assert_eq!(bench.published(), [1.0, 2.0]);
    let device = bench.world.lock().unwrap().device_name.clone();
    assert!(!device.is_empty());
}

#[test]
fn signing_in_can_be_cancelled_and_signing_out_forgets_the_token() {
    let bench = Bench::started();
    bench.send(Command::SignOut(KOMIKDEX));
    bench.wait(|s| {
        s.komikdex().account == Account::SignedOut { reason: None }
            && s.komikdex().groups.is_empty()
    });
    assert!(bench.token.load().unwrap().is_none());
    bench.send(Command::SignIn(KOMIKDEX));
    bench.wait(
        |s| matches!(&s.komikdex().account, Account::SigningIn { code, .. } if !code.is_empty()),
    );
    bench.send(Command::CancelSignIn(KOMIKDEX));
    bench.wait(|s| s.komikdex().account == Account::SignedOut { reason: None });
    assert_eq!(bench.world.lock().unwrap().logouts, 1);
}

#[test]
fn another_account_without_the_group_cannot_upload_the_queue() {
    let bench = Bench::started();
    let s = bench.drafts(&[1]);
    bench.send(Command::Pause);
    bench.send(Command::Start(ids(&s)));
    bench.send(Command::SignOut(KOMIKDEX));
    bench.wait(|s| s.queue.len() == 1 && !signed_in(s));
    bench.set(|w| {
        w.groups = vec![(9, "Grup Lain".into())];
        w.approved = true;
    });
    bench.send(Command::SignIn(KOMIKDEX));
    bench.send(Command::Resume);
    let s = bench.wait(|s| matches!(s.queue[0].state, QueuedState::Failed { .. }));
    let QueuedState::Failed { message, .. } = &s.queue[0].state else {
        unreachable!()
    };
    assert!(message.contains("Grup Lima"), "{message}");
    assert!(bench.published().is_empty());
}

#[test]
fn removing_the_running_chapter_cancels_and_cleans_it() {
    let bench = Bench::started();
    bench.slow_uploads(60);
    let s = bench.drafts(&[1, 2]);
    bench.send(Command::Start(ids(&s)));
    let s = bench.wait(uploading);
    bench.send(Command::Remove(vec![s.queue[0].id]));
    let s = bench.wait(all_done);
    assert_eq!(s.queue.len(), 1);
    assert_eq!(bench.published(), [2.0]);
    assert_eq!(bench.work_dirs(), 0);
}

fn numbers(s: &Snapshot) -> (Vec<&str>, Vec<&str>) {
    let drafts = s.drafts.iter().map(|d| d.number.as_str());
    let queue = s.queue.iter().map(|q| q.number.as_str());
    (drafts.collect(), queue.collect())
}

/// With enough time to undo.
fn undoable() -> Bench {
    let mut bench = Bench::new();
    bench.undo = Duration::from_secs(60);
    bench.start();
    bench.wait(signed_in);
    bench
}

#[test]
fn what_was_removed_goes_back_where_it_was() {
    let bench = undoable();
    let s = bench.drafts(&[1, 2, 3, 4, 5]);
    let id = |n: usize| s.drafts[n - 1].id;
    bench.send(Command::SetTitle(id(2), "Diketik".into()));
    bench.send(Command::Remove(vec![id(2)]));
    let gone = bench.wait(|s| s.drafts.len() == 4);
    let removed = gone.removed.unwrap();
    assert_eq!(
        (removed.chapters, removed.name.as_str(), removed.site),
        (1, "Judul Manga chapter 2", None)
    );
    // Those removed soon after belong to the same undo.
    bench.send(Command::Remove(vec![id(5), id(1)]));
    let gone = bench.wait(|s| s.drafts.len() == 2);
    assert_eq!(gone.removed.unwrap().chapters, 3);
    bench.send(Command::UndoRemove);
    let back = bench.wait(ready(5));
    assert_eq!(numbers(&back).0, ["1", "2", "3", "4", "5"]);
    assert_eq!(back.drafts[1].title, "Diketik");
    assert_eq!(back.removed, None);

    bench.send(Command::Pause);
    bench.send(Command::Start(ids(&back)));
    bench.wait(|s| s.queue.len() == 5);
    bench.send(Command::Remove(vec![id(3)]));
    bench.wait(|s| s.queue.len() == 4);
    bench.send(Command::UndoRemove);
    let back = bench.wait(|s| s.queue.len() == 5);
    assert_eq!(numbers(&back).1, ["1", "2", "3", "4", "5"]);
}

#[test]
fn a_running_chapter_that_was_removed_by_mistake_goes_on() {
    let bench = undoable();
    bench.slow_uploads(60);
    let s = bench.drafts(&[1, 2]);
    bench.send(Command::Start(ids(&s)));
    let s = bench.wait(uploading);
    let first = s.queue[0].id;
    bench.send(Command::Remove(vec![first]));
    // Before and after it has stopped.
    bench.send(Command::UndoRemove);
    bench.wait(|s| s.queue.len() == 2 && uploading(s));
    bench.send(Command::Remove(vec![first]));
    bench.wait(|s| s.queue.len() == 1 && uploading(s));
    bench.send(Command::UndoRemove);
    let s = bench.wait(|s| all_done(s) && s.queue.len() == 2);
    assert_eq!(s.queue[0].id, first);
    let mut published = bench.published();
    published.sort_by(f64::total_cmp);
    assert_eq!(published, [1.0, 2.0]);
    assert_eq!(bench.work_dirs(), 0);
}

#[test]
fn a_folder_that_is_added_again_is_not_listed_twice() {
    let bench = undoable();
    let s = bench.drafts(&[1, 2]);
    bench.send(Command::Remove(ids(&s)));
    bench.wait(|s| s.drafts.is_empty());
    bench.add(&[&bench.path("Judul Manga/Ch 1")]);
    let s = bench.wait(ready(1));
    assert_eq!(s.removed, None);
    bench.send(Command::UndoRemove);
    bench.send(Command::SetTitle(s.drafts[0].id, "Sesudah".into()));
    let s = bench.wait(|s| s.drafts.iter().any(|d| d.title == "Sesudah"));
    assert_eq!(s.drafts.len(), 1);
}

#[test]
fn the_time_to_undo_ends() {
    let mut bench = Bench::new();
    bench.undo = Duration::from_millis(300);
    bench.start();
    bench.wait(signed_in);
    let s = bench.drafts(&[1]);
    bench.send(Command::Remove(ids(&s)));
    bench.wait(|s| s.removed.is_some());
    bench.wait(|s| s.removed.is_none());
    bench.send(Command::UndoRemove);
    bench.send(Command::Pause);
    let s = bench.wait(|s| s.paused);
    assert!(s.drafts.is_empty());
}

#[test]
fn a_rejected_page_can_be_retried() {
    let bench = Bench::started();
    let s = bench.drafts(&[1]);
    bench.set(|w| w.finalize_plan = [Finalize::Reject(vec![1])].into());
    bench.send(Command::Start(ids(&s)));
    let s = bench.wait(|s| {
        matches!(
            s.queue.first().map(|q| &q.state),
            Some(QueuedState::Failed { .. })
        )
    });
    let QueuedState::Failed {
        message,
        pages,
        can_retry,
    } = &s.queue[0].state
    else {
        unreachable!()
    };
    assert!(*can_retry, "{message}");
    assert_eq!(
        (pages[0].file.as_str(), pages[0].reason.as_str()),
        ("2.png", "rusak")
    );
    bench.send(Command::Retry(vec![s.queue[0].id]));
    bench.wait(all_done);
    assert_eq!(bench.published(), [1.0]);
}

#[test]
fn unusable_and_repeated_chapters_stay_drafts() {
    let bench = Bench::started();
    bench.set(|w| w.chapters.push((5, 1.0, Vec::new())));
    for name in ["Ch 1", "Ch 2", "Ch 02", "Extra"] {
        bench.chapter(&format!("Judul Manga/{name}"), 1);
    }
    bench.add(&[&bench.path("Judul Manga")]);
    let s = bench.wait(|s| s.drafts.len() == 4 && s.drafts[0].problems == [Problem::AlreadyExists]);
    let problems = |s: &Snapshot, i: usize| s.drafts[i].problems.clone();
    assert_eq!(problems(&s, 1), [Problem::Repeated]);
    assert_eq!(problems(&s, 2), [Problem::Repeated]);
    assert_eq!(problems(&s, 3), [Problem::NoNumber]);

    bench.send(Command::Start(ids(&s)));
    let extra = s.drafts[3].id;
    for (text, problem) in [
        ("abc", true),
        ("1.234", true),
        ("-1", true),
        ("12,5", false),
    ] {
        bench.send(Command::SetNumber(extra, text.into()));
        let s = bench.wait(|s| s.drafts.len() == 4 && s.drafts[3].number == text);
        let expected: &[Problem] = if problem { &[Problem::BadNumber] } else { &[] };
        assert_eq!(problems(&s, 3), expected, "{text}");
    }
    let s = bench.engine.as_ref().unwrap().snapshot();
    assert!(s.queue.is_empty(), "nothing with a problem was queued");
}

#[test]
fn what_the_website_got_elsewhere_fails_without_a_retry() {
    let bench = Bench::started();
    let s = bench.drafts(&[1]);
    bench.set(|w| w.chapters.push((5, 1.0, Vec::new())));
    bench.send(Command::Start(ids(&s)));
    bench.wait(|s| {
        matches!(
            s.queue.first().map(|q| &q.state),
            Some(QueuedState::Failed {
                can_retry: false,
                ..
            })
        )
    });
}

#[test]
fn a_chosen_title_is_remembered_for_the_series() {
    let mut bench = Bench::started();
    bench.set(|w| {
        w.manga = vec![("m7".into(), "Komik Aneh Sekali".into(), json!(null))];
    });
    let first = bench.chapter("Komik Aneh/Ch 1", 1);
    bench.add(&[&first]);
    let s = bench.wait(|s| {
        s.drafts
            .first()
            .is_some_and(|d| d.targets[0].manga != MangaMatch::Searching)
    });
    let suggestion = MangaRef {
        id: "m7".into(),
        title: "Komik Aneh Sekali".into(),
    };
    assert_eq!(
        s.drafts[0].targets[0].manga,
        MangaMatch::Unsure(vec![suggestion.clone()])
    );
    assert_eq!(s.drafts[0].problems, [Problem::NoManga]);

    bench.send(Command::SearchManga(KOMIKDEX, "aneh".into()));
    let s = bench.wait(|s| !s.search.busy && !s.search.results.is_empty());
    assert_eq!(s.search.query, "aneh");
    bench.send(Command::SetManga(
        ids(&s),
        KOMIKDEX,
        s.search.results[0].clone(),
    ));
    bench.wait(ready(1));

    bench.restart();
    bench.wait(signed_in);
    let searches = bench.world.lock().unwrap().searches.len();
    let second = bench.chapter("Komik Aneh/Ch 2", 1);
    bench.add(&[&second]);
    let s = bench.wait(ready(2));
    assert_eq!(s.drafts[1].targets[0].manga, MangaMatch::Found(suggestion));
    assert_eq!(bench.world.lock().unwrap().searches.len(), searches);
}

#[test]
fn an_alternative_title_is_a_confident_match() {
    let bench = Bench::started();
    bench.set(|w| {
        w.manga = vec![
            ("a".into(), "Attack".into(), json!(null)),
            (
                "b".into(),
                "Shingeki".into(),
                json!([{"title": "Serangan Tïtan!"}, 7, {"en": "Attack on Titan"}]),
            ),
        ];
    });
    let folder = bench.chapter("Serangan Titan/Ch 1", 1);
    bench.add(&[&folder]);
    let s = bench.wait(ready(1));
    let MangaMatch::Found(manga) = &s.drafts[0].targets[0].manga else {
        panic!("{s:?}")
    };
    assert_eq!(manga.id, "b");
}

#[test]
fn snapshots_are_coalesced_and_the_last_one_arrives() {
    let mut bench = Bench::new();
    bench.notify = Duration::from_millis(50);
    bench.start();
    bench.wait(signed_in);
    let s = bench.drafts(&[1]);
    let before = bench.seen.0.lock().unwrap().len();
    let started = Instant::now();
    for i in 0..500 {
        bench.send(Command::SetTitle(s.drafts[0].id, format!("t{i}")));
    }
    bench.wait(|s| s.drafts[0].title == "t499");
    let calls = bench.seen.0.lock().unwrap().len() - before;
    let most = started.elapsed().as_millis() as usize / 50 + 2;
    assert!(calls <= most, "{calls} calls, expected at most {most}");
    let seen = bench.seen.0.lock().unwrap();
    for pair in seen.windows(2) {
        assert!(pair[1].0 - pair[0].0 >= Duration::from_millis(50));
    }
}

#[test]
fn only_one_engine_may_own_the_queue() {
    let bench = Bench::started();
    let second = bench.try_start().map(drop);
    assert!(matches!(second, Err(Error::AlreadyRunning)), "{second:?}");
}

#[test]
fn starting_offline_stays_signed_in_under_the_last_name() {
    let mut bench = Bench::started();
    bench.set(|w| w.offline = true);
    bench.restart();
    let s = bench.wait(|s| s.notice.is_some());
    assert_eq!(
        s.komikdex().account,
        Account::SignedIn {
            name: "Budi".into()
        }
    );
    assert_eq!(s.komikdex().groups.len(), 1);
    bench.set(|w| w.offline = false);
    bench.wait(|s| s.notice.is_none() && signed_in(s));
}

#[test]
fn reaching_the_server_again_ends_an_offline_start_at_once() {
    let mut bench = Bench::started();
    bench.chapter("Judul Manga/Ch 1", 1);
    bench.set(|w| w.offline = true);
    // No planned check comes in time.
    bench.reconnect = Duration::from_secs(600);
    bench.restart();
    bench.wait(|s| s.notice.is_some());
    bench.add(&[&bench.path("Judul Manga")]);
    bench.wait(|s| {
        s.drafts
            .first()
            .is_some_and(|d| d.targets[0].manga == MangaMatch::Unsure(Vec::new()))
    });

    bench.set(|w| w.offline = false);
    bench.send(Command::SearchManga(KOMIKDEX, "judul".into()));
    let s = bench.wait(|s| s.notice.is_none() && ready(1)(s));
    assert!(matches!(s.drafts[0].targets[0].manga, MangaMatch::Found(_)));
}

#[test]
fn a_title_search_lost_with_the_connection_is_repeated() {
    let bench = Bench::started();
    bench.chapter("Judul Manga/Ch 1", 1);
    bench.wait(|s| s.komikdex().groups_known);
    bench.set(|w| w.offline = true);
    bench.add(&[&bench.path("Judul Manga")]);
    bench.wait(|s| {
        s.drafts
            .first()
            .is_some_and(|d| d.targets[0].manga == MangaMatch::Unsure(Vec::new()))
    });
    bench.set(|w| w.offline = false);
    bench.wait(ready(1));
}

#[test]
fn groups_are_known_only_once_the_website_or_the_cache_said_so() {
    let mut bench = Bench::started();
    bench.wait(|s| signed_in(s) && s.komikdex().groups_known);
    bench.send(Command::SignOut(KOMIKDEX));
    bench.wait(|s| {
        s.komikdex().account == Account::SignedOut { reason: None } && !s.komikdex().groups_known
    });
    bench.set(|w| {
        w.groups = Vec::new();
        w.approved = true;
    });
    bench.send(Command::SignIn(KOMIKDEX));
    let s = bench.wait(|s| s.komikdex().groups_known);
    assert!(s.komikdex().groups.is_empty());

    // An empty list is not kept for later, so offline nothing is known.
    bench.set(|w| w.offline = true);
    bench.restart();
    let s = bench.wait(|s| s.notice.is_some());
    assert!(!s.komikdex().groups_known);
}

#[test]
fn drafts_lose_their_group_when_the_account_has_none() {
    let bench = Bench::started();
    bench.drafts(&[1]);
    bench.send(Command::SignOut(KOMIKDEX));
    bench.wait(|s| s.komikdex().account == Account::SignedOut { reason: None });
    bench.set(|w| {
        w.groups = Vec::new();
        w.approved = true;
    });
    bench.send(Command::SignIn(KOMIKDEX));
    bench.wait(|s| {
        s.komikdex().groups_known
            && s.drafts[0].targets[0].group.is_none()
            && s.drafts[0].problems.contains(&Problem::NoGroup)
    });
}

#[test]
fn a_rejected_stored_token_signs_out_at_start() {
    let mut bench = Bench::new();
    bench.set(|w| w.revoked = true);
    bench.start();
    bench.wait(|s| {
        matches!(
            &s.komikdex().account,
            Account::SignedOut { reason: Some(_) }
        )
    });
}

#[test]
fn a_damaged_database_does_not_stop_the_app() {
    let mut bench = Bench::new();
    std::fs::write(bench.data.path().join("uploads.db"), [7u8; 4096]).unwrap();
    bench.start();
    let s = bench.wait(signed_in);
    assert!(s.notice.unwrap().contains("rusak"));
    let s = bench.drafts(&[1]);
    bench.send(Command::Start(ids(&s)));
    bench.wait(all_done);
}

fn refused(s: &Snapshot) -> bool {
    s.komikdex()
        .outdated
        .as_ref()
        .is_some_and(|o| o.min_version.as_deref() == Some("1.2.0"))
}

fn requests(bench: &Bench) -> usize {
    bench.world.lock().unwrap().requests.len()
}

/// Until the server has been asked `count` times in all.
fn wait_requests(bench: &Bench, count: usize) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while requests(bench) < count {
        assert!(Instant::now() < deadline, "not asked again");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Nothing is sent for a while.
fn assert_silent(bench: &Bench) {
    std::thread::sleep(Duration::from_millis(100));
    let before = requests(bench);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(requests(bench), before);
}

#[test]
fn signing_in_with_an_old_version_says_so() {
    let mut bench = Bench::new();
    bench.token.delete().unwrap();
    bench.set(|w| w.outdated = true);
    bench.start();
    bench.wait(|s| s.komikdex().account == Account::SignedOut { reason: None });
    bench.send(Command::SignIn(KOMIKDEX));
    let s = bench.wait(|s| refused(s) && matches!(s.komikdex().account, Account::SignedOut { .. }));
    // The banner says it; no second message is needed.
    assert_eq!(s.komikdex().account, Account::SignedOut { reason: None });
    assert_eq!(requests(&bench), 1);

    // Still too old.
    bench.send(Command::CheckVersion);
    wait_requests(&bench, 2);
    bench.wait(refused);
    assert_silent(&bench);
    assert_eq!(requests(&bench), 2);

    bench.set(|w| {
        w.outdated = false;
        w.approved = true;
    });
    bench.send(Command::CheckVersion);
    bench.wait(|s| s.komikdex().outdated.is_none());
    bench.send(Command::SignIn(KOMIKDEX));
    bench.wait(signed_in);
}

#[test]
fn an_old_version_stops_the_queue_without_losing_anything() {
    let mut bench = Bench::started();
    let s = bench.drafts(&[1, 2]);
    bench.slow_uploads(50);
    // The second round of addresses, after one expired.
    bench.set(|w| {
        w.put_failures.insert(2, 403);
        w.outdated_from = Some(("/chapters/presigned-urls", 2));
    });
    bench.send(Command::Start(ids(&s)));
    let s = bench.wait(|s| refused(s) && state_of(s) == [&QueuedState::Waiting; 2]);
    assert!(signed_in(&s), "{:?}", s.komikdex().account);
    assert!(!s.paused);
    assert_silent(&bench);
    assert!(bench.work_dirs() > 0);
    let sent = bench.world.lock().unwrap().put_count;
    bench.send(Command::SignIn(KOMIKDEX));
    bench.send(Command::Resume);
    assert_silent(&bench);

    // The next start asks the server again, and finds it still refusing.
    bench.restart();
    let s = bench.wait(|s| refused(s) && signed_in(s));
    assert_eq!(state_of(&s), [&QueuedState::Waiting; 2]);
    assert_eq!(s.notice, None);
    assert_silent(&bench);
    assert_eq!(bench.world.lock().unwrap().put_count, sent);

    bench.set(|w| w.outdated = false);
    bench.slow_uploads(0);
    bench.send(Command::CheckVersion);
    bench.wait(|s| s.komikdex().outdated.is_none() && all_done(s));
    assert_eq!(bench.published(), [1.0, 2.0]);
    // Five pages had arrived before the refusal.
    assert_eq!(bench.world.lock().unwrap().put_count, 13);
}

#[test]
fn checking_again_while_still_too_old_holds_the_queue_again() {
    let bench = Bench::started();
    let s = bench.drafts(&[1]);
    bench.set(|w| w.outdated_from = Some(("/uploads/rules", 1)));
    bench.send(Command::Start(ids(&s)));
    bench.wait(refused);
    let before = requests(&bench);
    bench.send(Command::CheckVersion);
    wait_requests(&bench, before + 1);
    let s = bench.wait(refused);
    assert_eq!(state_of(&s), [&QueuedState::Waiting]);
    assert!(signed_in(&s));
    assert_silent(&bench);
    // Only the account was asked about.
    assert_eq!(requests(&bench), before + 1);
}

#[test]
fn a_title_search_can_find_the_version_too_old() {
    let bench = Bench::started();
    bench.set(|w| w.outdated_from = Some(("/desktop/titles", 1)));
    bench.chapter("Judul Manga/Ch 1", 2);
    bench.add(&[&bench.path("Judul Manga")]);
    bench.wait(|s| refused(s) && s.drafts.len() == 1);
    bench.send(Command::SearchManga(KOMIKDEX, "judul".into()));
    bench.wait(|s| s.search.error.is_some() && !s.search.busy);
    assert_silent(&bench);

    bench.set(|w| w.outdated = false);
    bench.send(Command::CheckVersion);
    bench.wait(ready(1));
}

/// A pretend GitHub with version 9.0.0; the bench looks there for updates.
fn publish(bench: &mut Bench, installer: &'static [u8]) -> wiremock::MockServer {
    use sha2::Digest;
    use wiremock::matchers::path;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = bench._server.block_on(MockServer::start());
    let name = "KomikDex-Setup-9.0.0.exe";
    let file = format!("/Alterkai/komikdex-desktop/releases/download/v9.0.0/{name}");
    let release = json!({
        "tag_name": "v9.0.0",
        "assets": [{
            "name": name,
            "browser_download_url": format!("{}{file}", server.uri()),
            "size": installer.len(),
            "digest": format!("sha256:{}", hex::encode(sha2::Sha256::digest(installer))),
        }],
    });
    bench._server.block_on(async {
        Mock::given(path("/repos/Alterkai/komikdex-desktop/releases/latest"))
            .respond_with(ResponseTemplate::new(200).set_body_json(release))
            .mount(&server)
            .await;
        Mock::given(path(file.as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(installer))
            .mount(&server)
            .await;
    });
    bench.update = Some(UpdateConfig {
        api_base: server.uri(),
        download_base: server.uri(),
        current: "1.0.0".into(),
        installed: true,
        first_check: Duration::from_millis(5),
        ..UpdateConfig::default()
    });
    server
}

fn update_state(wanted: UpdateState) -> impl Fn(&Snapshot) -> bool {
    move |s| s.update.as_ref().is_some_and(|u| u.state == wanted)
}

#[test]
fn a_new_version_is_downloaded_and_checked_again_before_it_runs() {
    let mut bench = Bench::new();
    let _github = publish(&mut bench, b"pretend installer");
    let left = bench.data.path().join("updates/old.part");
    std::fs::create_dir_all(left.parent().unwrap()).unwrap();
    std::fs::write(&left, b"old").unwrap();
    bench.start();
    assert!(!left.exists(), "leftovers go at start");

    let found = bench.wait(update_state(UpdateState::Available));
    let update = found.update.unwrap();
    assert_eq!(
        (update.version.as_str(), update.installable),
        ("9.0.0", true)
    );

    bench.send(Command::DownloadUpdate);
    bench.wait(update_state(UpdateState::Ready));
    let file = bench.data.path().join("updates/KomikDex-Setup-9.0.0.exe");
    std::fs::write(&file, b"tampered with!!!!").unwrap();
    bench.send(Command::InstallUpdate);
    bench.wait(|s| {
        matches!(
            s.update.as_ref().map(|u| &u.state),
            Some(UpdateState::Failed(_))
        )
    });
}

#[test]
fn a_copy_that_was_not_installed_is_only_told_about_it() {
    let mut bench = Bench::new();
    let github = publish(&mut bench, b"pretend installer");
    bench.update.as_mut().unwrap().installed = false;
    bench.start();
    let found = bench.wait(update_state(UpdateState::Available));
    assert!(!found.update.unwrap().installable);
    bench.send(Command::DownloadUpdate);
    bench.send(Command::Pause);
    bench.wait(|s| s.paused);
    let asked = bench._server.block_on(github.received_requests()).unwrap();
    assert_eq!(asked.len(), 1);
}

#[test]
fn being_refused_as_too_old_looks_for_an_update_at_once() {
    let mut bench = Bench::new();
    let _github = publish(&mut bench, b"pretend installer");
    bench.update.as_mut().unwrap().first_check = Duration::from_secs(3600);
    bench.set(|w| w.outdated = true);
    bench.start();
    bench.wait(|s| s.komikdex().outdated.is_some() && s.update.is_some());
}

const HOUR: i64 = 3600;
const DAY: i64 = 24 * HOUR;
/// Of every engine in these tests: UTC+7, all year.
const ZONE: Zone = Zone(|_| 7 * HOUR);

/// Tomorrow at 19.00.
fn tomorrow() -> WallTime {
    WallTime {
        hour: 19,
        minute: 0,
        ..ZONE.to_wall(schedule::now()).plus_days(1)
    }
}

fn scheduled(gap: Gap) -> Plan {
    let first = tomorrow();
    Plan::Schedule(Schedule { first, gap })
}

/// (number, time) of every draft, in the order shown.
fn times(s: &Snapshot) -> Vec<(&str, Option<Publish>)> {
    s.drafts
        .iter()
        .map(|d| (d.number.as_str(), d.publish))
        .collect()
}

fn planned(plan: Plan) -> impl Fn(&Snapshot) -> bool {
    move |s| !s.drafts.is_empty() && s.drafts.iter().all(|d| d.plan == plan)
}

fn draft<'a>(s: &'a Snapshot, number: &str) -> &'a Draft {
    s.drafts.iter().find(|d| d.number == number).unwrap()
}

impl Bench {
    /// Chapters of "Judul Manga" with one page each.
    fn numbered(&self, numbers: &[&str]) -> Snapshot {
        let folder = self.path("Judul Manga");
        for n in numbers {
            self.chapter(&format!("Judul Manga/Ch {n}"), 1);
        }
        self.add(&[&folder]);
        self.wait(ready(numbers.len()))
    }

    /// (number, "draft" or the time) of what is on the website but not published.
    fn unpublished(&self) -> Vec<(f64, String)> {
        let world = self.world.lock().unwrap();
        world
            .unpublished
            .iter()
            .map(|c| (c.1, c.3.clone()))
            .collect()
    }

    fn told(&self) -> Vec<bool> {
        self.awake.lock().unwrap().clone()
    }

    /// A chapter already shows as waiting while the last of its work still stops.
    #[track_caller]
    fn wait_told(&self, expected: &[bool]) {
        let start = Instant::now();
        while self.told() != expected && start.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(self.told(), expected);
    }
}

#[test]
fn a_schedule_follows_the_chapter_numbers() {
    let bench = Bench::started();
    let s = bench.numbered(&["10", "2", "1", "1.5"]);
    assert!(s.drafts.iter().all(|d| d.publish == Some(Publish::Now)));
    bench.send(Command::SetPlan(ids(&s), scheduled(Gap::Days(1))));
    let s = bench.wait(planned(scheduled(Gap::Days(1))));
    let first = ZONE.to_unix(tomorrow());
    let day = |n: i64| Some(Publish::At(first + n * DAY));
    let expected = [
        ("1", day(0)),
        ("1.5", day(1)),
        ("2", day(2)),
        ("10", day(3)),
    ];
    assert_eq!(times(&s), expected);

    // Its own time moves only that one, until the plan is chosen anew.
    let own = first + 5 * HOUR;
    bench.send(Command::SetTime(draft(&s, "1.5").id, Some(own)));
    let s = bench.wait(|s| draft(s, "1.5").own_time);
    let mut moved = expected;
    moved[1].1 = Some(Publish::At(own));
    assert_eq!(times(&s), moved);
    bench.send(Command::SetTime(draft(&s, "1.5").id, None));
    let s = bench.wait(|s| !draft(s, "1.5").own_time);
    assert_eq!(times(&s), expected);

    // Another number is another place; without one there is no time.
    bench.send(Command::SetNumber(draft(&s, "10").id, "0".into()));
    let s = bench.wait(|s| s.drafts.iter().any(|d| d.number == "0"));
    assert_eq!(draft(&s, "0").publish, day(0));
    assert_eq!(draft(&s, "2").publish, day(3));
    bench.send(Command::SetNumber(draft(&s, "0").id, "".into()));
    let s = bench.wait(|s| s.drafts.iter().any(|d| d.number.is_empty()));
    assert_eq!(draft(&s, "").publish, None);
    assert_eq!(draft(&s, "1").publish, day(0));

    bench.send(Command::SetPlan(ids(&s), scheduled(Gap::Hours(6))));
    let s = bench.wait(planned(scheduled(Gap::Hours(6))));
    assert_eq!(draft(&s, "2").publish, Some(Publish::At(first + 12 * HOUR)));
    bench.send(Command::SetPlan(ids(&s), scheduled(Gap::Together)));
    let s = bench.wait(planned(scheduled(Gap::Together)));
    assert_eq!(draft(&s, "2").publish, day(0));
}

#[test]
fn folders_added_later_follow_the_plan() {
    let bench = Bench::started();
    let s = bench.numbered(&["1", "3"]);
    bench.send(Command::SetPlan(ids(&s), Plan::Draft));
    bench.wait(planned(Plan::Draft));
    let s = bench.numbered(&["1", "3", "2"]);
    assert!(planned(Plan::Draft)(&s), "{s:?}");
}

#[test]
fn times_out_of_reach_stop_only_the_chapters_concerned() {
    let bench = Bench::started();
    let s = bench.numbered(&["1", "2", "3"]);
    bench.send(Command::SetPlan(ids(&s), scheduled(Gap::Days(80))));
    bench.send(Command::SetTime(ids(&s)[0], Some(schedule::now() - 60)));
    let s = bench.wait(|s| s.drafts.first().is_some_and(|d| d.own_time));
    let problems: Vec<_> = s.drafts.iter().map(|d| d.problems.clone()).collect();
    assert_eq!(
        problems,
        [vec![Problem::TimePassed], vec![], vec![Problem::TimeTooFar]]
    );
    bench.send(Command::Start(ids(&s)));
    let s = bench.wait(all_done);
    assert_eq!((s.queue.len(), s.drafts.len()), (1, 2));
}

#[test]
fn what_stays_behind_keeps_its_time() {
    let bench = Bench::started();
    let s = bench.numbered(&["1", "2", "3", "4"]);
    bench.send(Command::SetPlan(ids(&s), scheduled(Gap::Days(1))));
    let before = bench.wait(planned(scheduled(Gap::Days(1))));
    // Not the first ones, so what is left has a hole.
    bench.send(Command::Start(vec![ids(&s)[0], ids(&s)[2]]));
    let after = bench.wait(|s| all_done(s) && s.drafts.len() == 2);
    for number in ["2", "4"] {
        assert_eq!(
            draft(&after, number).publish,
            draft(&before, number).publish
        );
    }
    // What is added next goes on after them.
    bench.chapter("Judul Manga/Ch 5", 1);
    bench.add(&[&bench.path("Judul Manga/Ch 5")]);
    let s = bench.wait(ready(3));
    let first = ZONE.to_unix(tomorrow());
    assert_eq!(
        draft(&s, "5").publish,
        Some(Publish::At(first + 4 * DAY)),
        "{s:?}"
    );
}

#[test]
fn drafts_and_schedules_reach_the_website_and_the_queue_says_so() {
    let mut bench = Bench::started();
    let s = bench.numbered(&["1", "2"]);
    bench.send(Command::SetPlan(ids(&s), scheduled(Gap::Days(7))));
    bench.wait(planned(scheduled(Gap::Days(7))));
    // Kept without having started, too.
    bench.restart();
    let s = bench.wait(|s| ready(2)(s) && signed_in(s));
    assert!(planned(scheduled(Gap::Days(7)))(&s));
    bench.send(Command::Start(ids(&s)));
    let s = bench.wait(all_done);
    let first = ZONE.to_unix(tomorrow());
    let expected = [first, first + 7 * DAY];
    assert_eq!(
        s.queue
            .iter()
            .map(|q| (q.publish, q.late))
            .collect::<Vec<_>>(),
        expected.map(|at| (Publish::At(at), false))
    );
    assert_eq!(
        bench.unpublished(),
        [
            (1.0, schedule::iso(expected[0])),
            (2.0, schedule::iso(expected[1]))
        ]
    );
    bench.restart();
    let s = bench.wait(all_done);
    assert_eq!(s.queue[1].publish, Publish::At(expected[1]));

    let s = bench.numbered(&["1", "2", "3"][2..]);
    bench.send(Command::SetPlan(ids(&s), Plan::Draft));
    bench.wait(planned(Plan::Draft));
    bench.send(Command::Start(ids(&s)));
    bench.wait(|s| s.queue.len() == 3 && all_done(s));
    assert_eq!(bench.unpublished()[2], (3.0, "draft".into()));
    assert!(bench.published().is_empty());
}

#[test]
fn a_time_that_came_while_waiting_publishes_at_once() {
    let bench = Bench::started();
    let s = bench.numbered(&["1"]);
    bench.send(Command::SetPlan(ids(&s), scheduled(Gap::Together)));
    bench.send(Command::SetTime(ids(&s)[0], Some(schedule::now() + 120)));
    bench.wait(|s| s.drafts.first().is_some_and(|d| d.own_time));
    bench.send(Command::Start(ids(&s)));
    let s = bench.wait(all_done);
    assert_eq!((s.queue[0].publish, s.queue[0].late), (Publish::Now, true));
    assert_eq!(bench.published(), [1.0]);
}

/// Not a test: the program that the next one starts and kills.
#[test]
#[ignore = "only run by being_killed_loses_and_repeats_nothing"]
fn the_program_that_is_killed() {
    let (Ok(base), Ok(data)) = (std::env::var("KDX_BASE"), std::env::var("KDX_DATA")) else {
        return;
    };
    let mut bench = Bench::new();
    bench.base = base;
    let config = Config {
        data_dir: data.into(),
        ..bench.config()
    };
    let _engine = RealEngine::start(config, Arc::new(|_| {})).unwrap();
    std::thread::sleep(Duration::from_secs(60));
}

#[test]
fn being_killed_loses_and_repeats_nothing() {
    let mut bench = Bench::started();
    let s = bench.drafts(&[1, 2, 3]);
    bench.send(Command::SetPlan(ids(&s), scheduled(Gap::Days(1))));
    let s = bench.wait(planned(scheduled(Gap::Days(1))));
    bench.set(|w| w.offline = true);
    bench.send(Command::Start(ids(&s)));
    bench.wait(|s| s.queue.len() == 3);
    bench.engine = None;
    bench.set(|w| {
        w.offline = false;
        w.put_delay = Duration::from_millis(50);
        // Made, but the answer never comes.
        w.finalize_plan = [Finalize::Normal, Finalize::PublishThenHang].into();
    });

    // Once while pages are sent, once while the second chapter is being made.
    let moments: [fn(&common::World) -> bool; 2] =
        [|w| w.put_count >= 2, |w| w.unpublished.len() == 2];
    for moment in moments {
        let mut program = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["the_program_that_is_killed", "--exact", "--ignored"])
            .env("KDX_BASE", &bench.base)
            .env("KDX_DATA", bench.data.path())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let start = Instant::now();
        while !moment(&bench.world.lock().unwrap()) {
            assert!(start.elapsed() < Duration::from_secs(30), "nothing came");
            std::thread::sleep(Duration::from_millis(2));
        }
        program.kill().unwrap();
        program.wait().unwrap();
    }

    bench.restart();
    let s = bench.wait(all_done);
    let first = ZONE.to_unix(tomorrow());
    let expected = [0, 1, 2].map(|n| first + n * DAY);
    assert_eq!(
        s.queue.iter().map(|q| q.publish).collect::<Vec<_>>(),
        expected.map(Publish::At)
    );
    let numbers = [1.0, 2.0, 3.0];
    assert_eq!(
        bench.unpublished(),
        std::array::from_fn::<_, 3, _>(|n| (numbers[n], schedule::iso(expected[n])))
    );
    assert!(bench.published().is_empty());
    assert_eq!(bench.work_dirs(), 0);
    // At most what was under way at the first kill is sent twice.
    let sent = bench.world.lock().unwrap().put_count;
    assert!((18..=22).contains(&sent), "{sent} pages sent");
}

#[test]
fn the_computer_stays_awake_only_while_there_is_work() {
    let mut bench = Bench::started();
    let s = bench.drafts(&[1, 2]);
    assert!(bench.told().is_empty());
    bench.slow_uploads(40);
    bench.send(Command::Start(ids(&s)));
    bench.wait(uploading);
    bench.wait_told(&[true]);
    bench.send(Command::Pause);
    bench.wait(|s| s.queue[0].state == QueuedState::Waiting);
    bench.wait_told(&[true, false]);
    bench.send(Command::Resume);
    bench.wait(all_done);
    // Once for the whole queue.
    bench.wait_told(&[true, false, true, false]);

    // A failed chapter ends it too, and so does closing the app.
    let broken = bench.chapter("Judul Manga/Ch 3", 1);
    bench.chapter("Judul Manga/Ch 4", 6);
    std::fs::write(broken.join("1.png"), b"no image").unwrap();
    bench.add(&[&bench.path("Judul Manga/Ch 3")]);
    let s = bench.wait(ready(1));
    bench.send(Command::Start(ids(&s)));
    bench.wait(|s| matches!(state_of(s).last(), Some(QueuedState::Failed { .. })));
    bench.wait_told(&[true, false, true, false, true, false]);
    bench.add(&[&bench.path("Judul Manga/Ch 4")]);
    let s = bench.wait(ready(1));
    bench.send(Command::Start(ids(&s)));
    bench.wait(|s| matches!(state_of(s).last(), Some(QueuedState::Uploading { .. })));
    bench.wait_told(&[true, false, true, false, true, false, true]);
    bench.engine = None;
    assert_eq!(bench.told().last(), Some(&false));
}

/// Puts the database that 1.0.0 really made where this engine looks for it.
fn bring_1_0_0(bench: &Bench) {
    const SITE: &str = "http://127.0.0.1:36271/";
    const FILES: &str = "/tmp/.tmpnpJ9vi";
    let id = |site: &str, number: &str| {
        use sha2::Digest;
        let mut hash = sha2::Sha256::new();
        for part in [site, "m1", "5", number] {
            hash.update(part.len().to_le_bytes());
            hash.update(part.as_bytes());
        }
        hex::encode(hash.finalize())
    };
    let made = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/uploads-1.0.0.db");
    let path = bench.data.path().join("uploads.db");
    std::fs::copy(made, &path).unwrap();
    // Only what depends on the computer it was made on is changed.
    let db = rusqlite::Connection::open(&path).unwrap();
    db.pragma_update(None, "foreign_keys", false).unwrap();
    let files = json!(bench.files.path()).to_string();
    for (table, column) in [
        ("engine_drafts", "data"),
        ("engine_queue", "data"),
        ("library_settings", "value"),
    ] {
        let query = format!("UPDATE {table} SET {column} = replace({column}, ?1, ?2)");
        db.execute(&query, [FILES, files.trim_matches('"')])
            .unwrap();
    }
    let site = format!("{}/", bench.base);
    for number in ["2", "3"] {
        let ids = [id(SITE, number), id(&site, number)];
        let changed = db.execute("UPDATE uploads SET id = ?2 WHERE id = ?1", ids.clone());
        assert_eq!(changed.unwrap(), 1);
        db.execute("UPDATE pages SET upload_id = ?2 WHERE upload_id = ?1", ids)
            .unwrap();
    }
}

#[test]
fn the_queue_of_1_0_0_goes_on_after_the_update() {
    let bench = Bench::new();
    bring_1_0_0(&bench);
    old_data_goes_on(bench, 0);
}

#[test]
fn the_queue_of_1_1_0_goes_on_after_the_update() {
    let bench = Bench::new();
    bring_1_0_0(&bench);
    // What 1.1.0 changed when it opened that.
    let db = rusqlite::Connection::open(bench.data.path().join("uploads.db")).unwrap();
    db.execute_batch(
        "ALTER TABLE uploads ADD COLUMN publish TEXT; PRAGMA user_version = 2;
         UPDATE engine_drafts SET data = json_set(data, '$.plan', 'Now', '$.own_time', NULL);
         UPDATE engine_queue SET data =
             json_set(data, '$.publish', 'Now', '$.outcome', NULL, '$.exists', json('false'));",
    )
    .unwrap();
    drop(db);
    old_data_goes_on(bench, 2);
}

fn old_data_goes_on(mut bench: Bench, version: u32) {
    for n in [1, 2, 4, 5] {
        bench.chapter(&format!("Judul Manga/Ch {n}"), 3);
    }
    // Only looked at, to see that it is the same folder as before.
    let folder = bench.chapter("Judul Manga/Ch 3", 0);
    let at = std::time::UNIX_EPOCH + Duration::from_secs(1_790_000_000);
    for (name, size) in [("1.png", 2639), ("2.png", 2239), ("3.png", 2479)] {
        std::fs::write(folder.join(name), vec![0; size]).unwrap();
        let file = std::fs::File::options()
            .write(true)
            .open(folder.join(name))
            .unwrap();
        file.set_modified(at).unwrap();
    }
    // 1.0.0 was closed after asking for chapter 3 and before the answer.
    bench.set(|w| w.chapters = vec![(5, 1.0, Vec::new()), (5, 3.0, Vec::new())]);
    bench.start();
    let s = bench.wait(|s| {
        ready(1)(s)
            && state_of(s)
                .iter()
                .filter(|q| **q == &QueuedState::Done)
                .count()
                == 3
    });
    assert!(matches!(
        state_of(&s)[1],
        QueuedState::Failed {
            can_retry: true,
            ..
        }
    ));
    assert!(s.queue.iter().all(|q| q.publish == Publish::Now && !q.late));
    assert_eq!((s.drafts[0].plan, s.drafts[0].own_time), (Plan::Now, false));
    assert_eq!(bench.published(), [1.0, 3.0, 4.0]);
    assert_eq!(bench.world.lock().unwrap().finalize_count, 1);
    let copy = format!("uploads.db.versi-{version}");
    assert!(bench.data.path().join(copy).exists());
    // All of it is about KomikDex, where the person is still signed in.
    assert!(s.komikdex().signed_in());
    assert!(s.queue.iter().all(|q| q.site == KOMIKDEX));
    assert_eq!(s.drafts[0].targets.len(), 1);
    assert_eq!(s.drafts[0].targets[0].site, KOMIKDEX);
    assert_eq!(s.drafts[0].targets[0].group, Some(5));

    // The rest works like any other, with what is new.
    bench.send(Command::SetPlan(ids(&s), Plan::Draft));
    bench.wait(planned(Plan::Draft));
    bench.send(Command::Start(ids(&s)));
    bench.send(Command::Retry(vec![s.queue[1].id]));
    bench.wait(|s| s.queue.len() == 5 && all_done(s));
    assert_eq!(bench.published(), [1.0, 3.0, 4.0, 2.0]);
    assert_eq!(bench.unpublished(), [(5.0, "draft".into())]);
}

#[test]
fn data_of_a_newer_version_is_explained_and_left_alone() {
    let bench = Bench::new();
    let path = bench.data.path().join("uploads.db");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TABLE later (x); PRAGMA user_version = 99;")
        .unwrap();
    drop(db);
    let before = std::fs::read(&path).unwrap();
    let started = bench.try_start().map(drop);
    assert!(matches!(started, Err(Error::NewerData)), "{started:?}");
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn a_number_taken_by_an_unlisted_draft_says_so() {
    let mut bench = Bench::started();
    let s = bench.numbered(&["1"]);
    bench.set(|w| w.unpublished.push((5, 1.0, Vec::new(), "draft".into())));
    bench.send(Command::Start(ids(&s)));
    let failed = |s: &Snapshot| {
        let Some(chapter) = s.queue.first() else {
            return false;
        };
        chapter.exists
            && matches!(&chapter.state, QueuedState::Failed { message, can_retry: false, .. }
                if message.contains("draf"))
    };
    bench.wait(failed);
    bench.restart();
    bench.wait(failed);
}

/// Drafts of a series that is not on the website.
fn unknown_series(bench: &Bench) -> Snapshot {
    for n in [1, 2] {
        bench.chapter(&format!("Sousou/Ch {n}"), 1);
    }
    bench.add(&[&bench.path("Sousou")]);
    bench.wait(|s| s.drafts.len() == 2 && s.drafts.iter().all(|d| d.problems == [Problem::NoManga]))
}

fn new_title() -> Box<NewTitle> {
    Box::new(NewTitle {
        title: "Frieren".into(),
        group_id: Some(5),
        genres: vec!["Drama".into()],
        anilist_id: Some(7),
        ..Default::default()
    })
}

fn frieren() -> serde_json::Value {
    json!({
        "anilistId": 7, "malId": null, "title": "Frieren", "alternativeTitles": ["Sousou"],
        "synopsis": null, "genres": ["Drama"], "status": "ONGOING", "type": "Manga",
        "year": 2020, "authors": ["Yamada"], "siteUrl": "https://anilist.co/manga/7",
        "existing": null,
    })
}

#[test]
fn a_title_is_added_and_the_waiting_drafts_get_it() {
    let bench = Bench::started();
    bench.set(|w| w.anilist = vec![frieren()]);
    let s = unknown_series(&bench);
    bench.send(Command::OpenNewTitle(1, "Sousou".into()));
    let s2 = bench
        .wait(|s| s.adding_title.access != AccessState::Checking && !s.adding_title.lookup.busy);
    assert_eq!(
        s2.adding_title.access,
        AccessState::Groups(vec![GroupRef {
            id: 5,
            name: "Grup Lima".into()
        }])
    );
    let found = &s2.adding_title.lookup.results[0];
    assert_eq!(
        (found.title.as_str(), found.anilist_id),
        ("Frieren", Some(7))
    );
    assert_eq!(found.authors, ["Yamada"]);

    bench.send(Command::AddTitle(ids(&s), new_title()));
    let s = bench.wait(|s| s.adding_title.added && ready(2)(s));
    let manga = MangaRef {
        id: "new-1".into(),
        title: "Frieren".into(),
    };
    for draft in &s.drafts {
        assert_eq!(draft.targets[0].manga, MangaMatch::Found(manga.clone()));
    }
    assert!(s.unreviewed.contains("new-1"));
    assert_eq!(
        bench.world.lock().unwrap().added_titles,
        [json!({"title": "Frieren", "groupId": 5, "genres": ["Drama"], "anilistId": 7})]
    );
    // Another chapter of the series gets it too.
    let third = bench.chapter("Sousou/Ch 3", 1);
    bench.add(&[&third]);
    let s = bench.wait(ready(3));
    assert_eq!(
        s.drafts[2].targets[0].manga,
        MangaMatch::Found(manga.clone())
    );
    // Its group finds it, marked.
    bench.send(Command::SearchManga(KOMIKDEX, "frieren".into()));
    let s = bench.wait(|s| !s.search.busy && !s.search.results.is_empty());
    assert_eq!(s.search.results, [manga]);
    assert!(s.unreviewed.contains("new-1"));
}

#[test]
fn a_refused_title_shows_why_and_is_not_sent_again() {
    let bench = Bench::started();
    bench.set(|w| w.refuse_title = Some((409, "Judul ini sudah ada.")));
    let s = unknown_series(&bench);
    bench.send(Command::AddTitle(ids(&s), new_title()));
    let s = bench.wait(|s| s.adding_title.problem.is_some());
    let problem = s.adding_title.problem.unwrap();
    assert_eq!(
        (problem.message.as_str(), problem.unsure),
        ("Judul ini sudah ada.", false)
    );
    assert!(!s.adding_title.saving && !s.adding_title.added);
    assert_eq!(s.drafts[0].problems, [Problem::NoManga]);
    assert_eq!(bench.world.lock().unwrap().added_titles.len(), 1);
}

#[test]
fn a_title_whose_answer_is_lost_is_not_sent_again() {
    let bench = Bench::started();
    bench.set(|w| w.lose_title = true);
    let s = unknown_series(&bench);
    bench.send(Command::AddTitle(ids(&s), new_title()));
    let s = bench.wait(|s| s.adding_title.problem.is_some());
    assert!(s.adding_title.problem.unwrap().unsure);
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(bench.world.lock().unwrap().added_titles.len(), 1);
    // The search shows that it is there after all.
    bench.send(Command::SearchManga(KOMIKDEX, "frieren".into()));
    let s = bench.wait(|s| !s.search.busy && !s.search.results.is_empty());
    assert_eq!(s.search.results[0].id, "new-1");
}

#[test]
fn adding_titles_is_for_leaders_and_staff() {
    let bench = Bench::started();
    let ask = |round| {
        bench.send(Command::OpenNewTitle(round, String::new()));
        bench
            .wait(|s| {
                s.adding_title.round == round && s.adding_title.access != AccessState::Checking
            })
            .adding_title
            .access
    };
    bench.set(|w| w.leads.clear());
    assert_eq!(ask(1), AccessState::No);
    bench.set(|w| w.direct = true);
    assert_eq!(ask(2), AccessState::Direct);
    bench.set(|w| w.old_server = true);
    assert_eq!(ask(3), AccessState::No);
}

#[test]
fn an_older_server_is_searched_the_old_way() {
    let mut bench = Bench::new();
    bench.set(|w| w.old_server = true);
    bench.start();
    bench.wait(signed_in);
    bench.drafts(&[1]);
    let requests = bench.world.lock().unwrap().requests.clone();
    let at = |path: &str| requests.iter().position(|p| p == path).unwrap();
    assert!(at("/desktop/titles") < at("/manga"));
}

#[test]
fn a_failed_lookup_says_why() {
    let bench = Bench::started();
    bench.set(|w| w.anilist_down = true);
    bench.send(Command::OpenNewTitle(1, "frieren".into()));
    let s = bench.wait(|s| s.adding_title.lookup.error.is_some());
    assert_eq!(
        s.adding_title.lookup.error.as_deref(),
        Some("AniList sedang tidak bisa dihubungi.")
    );
    assert!(!s.adding_title.lookup.busy);
}

fn viewing(label: &str, seconds: i64) -> serde_json::Value {
    json!({"label": label, "expiresAt": schedule::iso(schedule::now() + seconds)})
}

fn view_of(s: &Snapshot) -> Option<&ViewAs> {
    s.komikdex().view_as.as_ref()
}

fn asked(bench: &Bench, path: &str) -> usize {
    let world = bench.world.lock().unwrap();
    world.requests.iter().filter(|p| *p == path).count()
}

/// The window came back, after the pause between two looks.
fn come_back(bench: &Bench) {
    std::thread::sleep(Duration::from_millis(40));
    bench.send(Command::CheckAccount);
}

#[test]
fn without_view_as_or_with_null_nothing_is_marked() {
    let bench = Bench::started();
    assert_eq!(view_of(&bench.wait(signed_in)), None);
    let groups = asked(&bench, "/groups/mine");
    bench.set(|w| w.view_as = Some(serde_json::Value::Null));
    let looks = asked(&bench, "/desktop/me");
    come_back(&bench);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(asked(&bench, "/desktop/me"), looks + 1);
    assert_eq!(asked(&bench, "/groups/mine"), groups);
}

#[test]
fn viewing_as_another_role_is_marked_and_the_rights_are_asked_again() {
    let bench = Bench::started();
    let s = bench.drafts(&[1]);
    bench.send(Command::Pause);
    bench.send(Command::Start(ids(&s)));
    bench.wait(|s| s.queue.len() == 1);
    bench.send(Command::OpenNewTitle(1, String::new()));
    bench.wait(|s| matches!(s.adding_title.access, AccessState::Groups(_)));

    bench.set(|w| {
        w.view_as = Some(viewing("Uploader", 3600));
        w.groups = vec![(9, "Grup Lain".into())];
        w.leads.clear();
    });
    come_back(&bench);
    let s = bench.wait(|s| {
        s.komikdex().groups.first().is_some_and(|g| g.id == 9)
            && s.adding_title.access == AccessState::No
    });
    let view = view_of(&s).unwrap();
    assert_eq!(view.label, "Uploader");
    assert!(view.until.unwrap() > schedule::now() + 3500);
    // The chapter of the group that is gone for now waits on.
    assert_eq!(state_of(&s), [&QueuedState::Waiting]);

    // Ended on the website.
    bench.set(|w| {
        w.view_as = None;
        w.groups = vec![(5, "Grup Lima".into())];
        w.leads = w.groups.clone();
    });
    come_back(&bench);
    let s = bench.wait(|s| view_of(s).is_none() && s.komikdex().groups[0].id == 5);
    assert_eq!(state_of(&s), [&QueuedState::Waiting]);
}

#[test]
fn a_view_that_has_passed_is_not_marked_and_one_ends_by_itself() {
    let mut bench = Bench::new();
    bench.set(|w| w.view_as = Some(viewing("Uploader", -10)));
    bench.start();
    assert_eq!(view_of(&bench.wait(signed_in)), None);

    bench.set(|w| w.view_as = Some(viewing("Uploader", 2)));
    come_back(&bench);
    bench.wait(|s| view_of(s).is_some());
    let groups = asked(&bench, "/groups/mine");
    // The server is not asked to say so.
    bench.wait(|s| view_of(s).is_none());
    std::thread::sleep(Duration::from_millis(100));
    assert!(asked(&bench, "/groups/mine") > groups);
}

#[test]
fn a_refusal_makes_the_account_be_looked_at_again() {
    let bench = Bench::started();
    let s = bench.drafts(&[1]);
    bench.set(|w| {
        w.view_as = Some(viewing("Uploader", 3600));
        w.forbid_presign = Some("Role ini tidak boleh mengunggah.");
    });
    std::thread::sleep(Duration::from_millis(40));
    bench.send(Command::Start(ids(&s)));
    let s = bench
        .wait(|s| view_of(s).is_some() && matches!(state_of(s)[..], [QueuedState::Failed { .. }]));
    let QueuedState::Failed { message, .. } = &s.queue[0].state else {
        unreachable!();
    };
    assert!(
        message.contains("Role ini tidak boleh mengunggah."),
        "{message}"
    );
}

fn picture(bench: &Bench, name: &str, width: u32) -> PathBuf {
    let path = bench.path(name);
    image::RgbImage::from_pixel(width, 400, image::Rgb([9, 200, 9]))
        .save(&path)
        .unwrap();
    path
}

/// Widths of the pages of the published chapters, in reading order.
fn widths(bench: &Bench) -> Vec<Vec<u32>> {
    let world = bench.world.lock().unwrap();
    let width = |key: &String| {
        image::load_from_memory(&world.objects[key])
            .unwrap()
            .width()
    };
    world
        .chapters
        .iter()
        .map(|c| c.2.iter().map(width).collect())
        .collect()
}

#[test]
fn a_project_chapter_is_prepared_and_gets_its_promotions() {
    let mut bench = Bench::started();
    bench.chapter("proyek/Judul Manga/Chapter 7/Raw", 1);
    bench.chapter("proyek/Judul Manga/Chapter 7/Hasil jadi", 6);
    std::fs::write(bench.path("proyek/Judul Manga/Chapter 7/TL.txt"), "Janji").unwrap();
    bench.send(Command::SetProjectFolder(bench.path("proyek")));
    let s = bench.wait(|s| s.project.search.total == 1);
    let title = &s.project.titles[0];
    assert_eq!(title.chapters[0].name, "Chapter 7");
    bench.send(Command::SearchTranslations {
        query: "lain".into(),
        title: None,
    });
    bench.wait(|s| !s.project.search.busy && s.project.search.total == 0);

    // The picture is copied, so the original may go.
    let (promo, credit) = (
        picture(&bench, "discord.png", 500),
        picture(&bench, "Kredit.png", 600),
    );
    let broken = bench.path("rusak.png");
    std::fs::write(&broken, "x").unwrap();
    bench.send(Command::AddPromos(vec![promo.clone(), credit, broken]));
    let s = bench.wait(|s| s.project.promos.len() == 2);
    assert!(s.notice.unwrap().contains("rusak.png"));
    assert!(!s.project.promos[0].promo.credit && s.project.promos[1].promo.credit);
    assert!(s.project.promos.iter().all(|p| p.thumb.is_some()));
    std::fs::remove_file(promo).unwrap();

    // The name of the folder itself says nothing about the chapter.
    bench.send(Command::PrepareChapters(vec![(
        title.folder.clone(),
        "7".into(),
    )]));
    let s = bench.wait(ready(1));
    let draft = &s.drafts[0];
    assert_eq!(
        (&*draft.number, &*draft.guessed_series),
        ("7", "Judul Manga")
    );
    assert_eq!((draft.pages, draft.extras), (6, 2));

    // Closed halfway, and changed after it was started: it stays as it was.
    bench.slow_uploads(60);
    bench.send(Command::Start(ids(&s)));
    bench.wait(uploading);
    let id = s.project.promos[1].promo.id;
    bench.send(Command::RemovePromo(id));
    bench.wait(|s| s.project.promos.len() == 1);
    bench.restart();
    let s = bench.wait(all_done);
    assert_eq!((s.project.promos.len(), s.queue[0].pages), (1, 8));
    let widths = widths(&bench);
    assert_eq!((widths.len(), widths[0].len()), (1, 8));
    assert_eq!(widths[0].iter().filter(|w| **w == 500).count(), 1);
    assert_eq!(widths[0].last(), Some(&600));
}

#[test]
fn a_promotion_that_is_over_or_for_another_title_is_left_out() {
    let bench = Bench::started();
    bench.send(Command::AddPromos(vec![picture(&bench, "a.png", 500)]));
    let promo = bench.wait(|s| s.project.promos.len() == 1).project.promos[0]
        .promo
        .clone();
    bench.drafts(&[1]);
    let extras = |wanted: usize| move |s: &Snapshot| s.drafts.iter().all(|d| d.extras == wanted);
    bench.wait(extras(1));
    let set = |promo| bench.send(Command::SetPromo(promo));
    set(komikdex_core::project::Promo {
        titles: Some(vec!["Lain".into()]),
        ..promo.clone()
    });
    bench.wait(extras(0));
    set(komikdex_core::project::Promo {
        until: Some(schedule::now() + 3600),
        ..promo
    });
    let s = bench.wait(extras(1));
    // It is over by the time the chapter appears.
    let plan = Plan::Schedule(Schedule {
        first: tomorrow(),
        gap: Gap::Together,
    });
    bench.send(Command::SetPlan(ids(&s), plan));
    bench.wait(extras(0));
}
