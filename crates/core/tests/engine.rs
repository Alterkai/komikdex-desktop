mod common;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use common::{Finalize, Shared};
use komikdex_core::api::Timing;
use komikdex_core::auth::TokenStore;
use komikdex_core::engine::{
    Account, Command, Config, Delays, Draft, Engine, MangaMatch, MangaRef, Problem, QueuedState,
    RealEngine, Snapshot, UpdateState,
};
use komikdex_core::process::ProcessOptions;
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
    update: Option<UpdateConfig>,
}

fn delays() -> Delays {
    Delays {
        api: Timing::fast(),
        search_debounce: Duration::from_millis(1),
        reconnect_min: Duration::from_millis(20),
        reconnect_max: Duration::from_millis(80),
        notify: Duration::from_millis(2),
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
            update: None,
        }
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
            process: ProcessOptions::default(),
            open_browser: Arc::new(|_| {}),
            update: self.update.clone(),
            delays: Delays {
                notify: self.notify,
                reconnect_min: self.reconnect,
                reconnect_max: self.reconnect * 4,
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
    matches!(s.account, Account::SignedIn { .. }) && !s.groups.is_empty()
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
        first.manga,
        MangaMatch::Found(MangaRef {
            id: "m1".into(),
            title: "Judul Manga".into()
        })
    );
    assert_eq!((first.group, first.pages), (Some(5), 2));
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
            .is_some_and(|d| d.manga == MangaMatch::Unsure(Vec::new()))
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
    let s = bench.wait(|s| matches!(s.account, Account::SignedOut { .. }));
    let Account::SignedOut { reason } = &s.account else {
        unreachable!()
    };
    assert!(
        reason.as_ref().unwrap().contains("Masuk lagi"),
        "{reason:?}"
    );
    assert_eq!(state_of(&s), [&QueuedState::Waiting, &QueuedState::Waiting]);
    assert!(bench.token.load().unwrap().is_none());

    bench.send(Command::SignIn);
    let s =
        bench.wait(|s| matches!(&s.account, Account::SigningIn { code, .. } if !code.is_empty()));
    let Account::SigningIn { code, url } = &s.account else {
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
    bench.send(Command::SignOut);
    bench.wait(|s| s.account == Account::SignedOut { reason: None } && s.groups.is_empty());
    assert!(bench.token.load().unwrap().is_none());
    bench.send(Command::SignIn);
    bench.wait(|s| matches!(&s.account, Account::SigningIn { code, .. } if !code.is_empty()));
    bench.send(Command::CancelSignIn);
    bench.wait(|s| s.account == Account::SignedOut { reason: None });
    assert_eq!(bench.world.lock().unwrap().logouts, 1);
}

#[test]
fn another_account_without_the_group_cannot_upload_the_queue() {
    let bench = Bench::started();
    let s = bench.drafts(&[1]);
    bench.send(Command::Pause);
    bench.send(Command::Start(ids(&s)));
    bench.send(Command::SignOut);
    bench.wait(|s| s.queue.len() == 1 && !signed_in(s));
    bench.set(|w| {
        w.groups = vec![(9, "Grup Lain".into())];
        w.approved = true;
    });
    bench.send(Command::SignIn);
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
            .is_some_and(|d| d.manga != MangaMatch::Searching)
    });
    let suggestion = MangaRef {
        id: "m7".into(),
        title: "Komik Aneh Sekali".into(),
    };
    assert_eq!(
        s.drafts[0].manga,
        MangaMatch::Unsure(vec![suggestion.clone()])
    );
    assert_eq!(s.drafts[0].problems, [Problem::NoManga]);

    bench.send(Command::SearchManga("aneh".into()));
    let s = bench.wait(|s| !s.search.busy && !s.search.results.is_empty());
    assert_eq!(s.search.query, "aneh");
    bench.send(Command::SetManga(ids(&s), s.search.results[0].clone()));
    bench.wait(ready(1));

    bench.restart();
    bench.wait(signed_in);
    let searches = bench.world.lock().unwrap().searches.len();
    let second = bench.chapter("Komik Aneh/Ch 2", 1);
    bench.add(&[&second]);
    let s = bench.wait(ready(2));
    assert_eq!(s.drafts[1].manga, MangaMatch::Found(suggestion));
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
    let MangaMatch::Found(manga) = &s.drafts[0].manga else {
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
        s.account,
        Account::SignedIn {
            name: "Budi".into()
        }
    );
    assert_eq!(s.groups.len(), 1);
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
            .is_some_and(|d| d.manga == MangaMatch::Unsure(Vec::new()))
    });

    bench.set(|w| w.offline = false);
    bench.send(Command::SearchManga("judul".into()));
    let s = bench.wait(|s| s.notice.is_none() && ready(1)(s));
    assert!(matches!(s.drafts[0].manga, MangaMatch::Found(_)));
}

#[test]
fn a_title_search_lost_with_the_connection_is_repeated() {
    let bench = Bench::started();
    bench.chapter("Judul Manga/Ch 1", 1);
    bench.wait(|s| s.groups_known);
    bench.set(|w| w.offline = true);
    bench.add(&[&bench.path("Judul Manga")]);
    bench.wait(|s| {
        s.drafts
            .first()
            .is_some_and(|d| d.manga == MangaMatch::Unsure(Vec::new()))
    });
    bench.set(|w| w.offline = false);
    bench.wait(ready(1));
}

#[test]
fn groups_are_known_only_once_the_website_or_the_cache_said_so() {
    let mut bench = Bench::started();
    bench.wait(|s| signed_in(s) && s.groups_known);
    bench.send(Command::SignOut);
    bench.wait(|s| s.account == Account::SignedOut { reason: None } && !s.groups_known);
    bench.set(|w| {
        w.groups = Vec::new();
        w.approved = true;
    });
    bench.send(Command::SignIn);
    let s = bench.wait(|s| s.groups_known);
    assert!(s.groups.is_empty());

    // An empty list is not kept for later, so offline nothing is known.
    bench.set(|w| w.offline = true);
    bench.restart();
    let s = bench.wait(|s| s.notice.is_some());
    assert!(!s.groups_known);
}

#[test]
fn drafts_lose_their_group_when_the_account_has_none() {
    let bench = Bench::started();
    bench.drafts(&[1]);
    bench.send(Command::SignOut);
    bench.wait(|s| s.account == Account::SignedOut { reason: None });
    bench.set(|w| {
        w.groups = Vec::new();
        w.approved = true;
    });
    bench.send(Command::SignIn);
    bench.wait(|s| {
        s.groups_known
            && s.drafts[0].group.is_none()
            && s.drafts[0].problems.contains(&Problem::NoGroup)
    });
}

#[test]
fn a_rejected_stored_token_signs_out_at_start() {
    let mut bench = Bench::new();
    bench.set(|w| w.revoked = true);
    bench.start();
    bench.wait(|s| matches!(&s.account, Account::SignedOut { reason: Some(_) }));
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
    s.outdated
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
    bench.wait(|s| s.account == Account::SignedOut { reason: None });
    bench.send(Command::SignIn);
    let s = bench.wait(|s| refused(s) && matches!(s.account, Account::SignedOut { .. }));
    // The banner says it; no second message is needed.
    assert_eq!(s.account, Account::SignedOut { reason: None });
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
    bench.wait(|s| s.outdated.is_none());
    bench.send(Command::SignIn);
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
    assert!(signed_in(&s), "{:?}", s.account);
    assert!(!s.paused);
    assert_silent(&bench);
    assert!(bench.work_dirs() > 0);
    let sent = bench.world.lock().unwrap().put_count;
    bench.send(Command::SignIn);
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
    bench.wait(|s| s.outdated.is_none() && all_done(s));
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
    bench.set(|w| w.outdated_from = Some(("/manga", 1)));
    bench.chapter("Judul Manga/Ch 1", 2);
    bench.add(&[&bench.path("Judul Manga")]);
    bench.wait(|s| refused(s) && s.drafts.len() == 1);
    bench.send(Command::SearchManga("judul".into()));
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
    bench.wait(|s| s.outdated.is_some() && s.update.is_some());
}
