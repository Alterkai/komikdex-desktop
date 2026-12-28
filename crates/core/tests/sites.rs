//! KomikDex and a WordPress site together.

#[path = "sites/backup.rs"]
mod backup;
mod common;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use common::{Finalize, Shared};
use komikdex_core::api::Timing;
use komikdex_core::auth::TokenStore;
use komikdex_core::engine::{
    Account, BackupScope, Command, Config, Delays, Engine, KOMIKDEX, MangaMatch, Problem, Queued,
    QueuedState, RealEngine, SiteId, Snapshot,
};
use komikdex_core::process::ProcessOptions;
use komikdex_core::schedule::{Plan, Publish, Zone};
use komikdex_core::{Result, Secret};

/// The tokens of every site, by the address of its API.
type Tokens = Arc<Mutex<HashMap<String, String>>>;

struct Store(Tokens, String);

impl TokenStore for Store {
    fn load(&self) -> Result<Option<Secret>> {
        let tokens = self.0.lock().unwrap();
        Ok(tokens.get(&self.1).map(|token| Secret::new(token.clone())))
    }

    fn save(&self, token: &Secret) -> Result<()> {
        let token = token.expose().to_string();
        self.0.lock().unwrap().insert(self.1.clone(), token);
        Ok(())
    }

    fn delete(&self) -> Result<()> {
        self.0.lock().unwrap().remove(&self.1);
        Ok(())
    }
}

type Seen = Arc<(Mutex<Vec<Snapshot>>, Condvar)>;

struct Bench {
    komikdex: Shared,
    wordpress: Shared,
    bases: [String; 2],
    _server: tokio::runtime::Runtime,
    data: tempfile::TempDir,
    files: tempfile::TempDir,
    tokens: Tokens,
    seen: Seen,
    engine: Option<RealEngine>,
}

/// The first site that is added.
const WP: SiteId = 1;

impl Bench {
    /// Only KomikDex is listed, as after an update.
    fn new() -> Self {
        let server = tokio::runtime::Runtime::new().unwrap();
        let (komikdex, base) = server.block_on(common::serve());
        let (wordpress, other) = server.block_on(common::serve_wordpress());
        let mut bench = Self {
            komikdex,
            wordpress,
            bases: [base, other],
            _server: server,
            data: tempfile::tempdir().unwrap(),
            files: tempfile::tempdir().unwrap(),
            tokens: Tokens::default(),
            seen: Seen::default(),
            engine: None,
        };
        let store = bench.komikdex_store();
        store.save(&Secret::new("kdxd_test")).unwrap();
        bench.start();
        bench.wait(|s| ready(s, KOMIKDEX));
        bench
    }

    /// Signed in on both.
    fn both() -> Self {
        let bench = Self::new();
        bench.set_wp(|w| w.approved = true);
        bench.send(Command::AddSite(bench.bases[1].clone()));
        bench.wait(|s| ready(s, WP));
        bench.send(Command::CloseAddSite);
        bench
    }

    fn komikdex_store(&self) -> Store {
        Store(self.tokens.clone(), "komikdex".into())
    }

    fn config(&self) -> Config {
        let tokens = self.tokens.clone();
        Config {
            api_base: self.bases[0].clone(),
            data_dir: self.data.path().to_path_buf(),
            token_store: Box::new(self.komikdex_store()),
            site_tokens: Arc::new(move |api| {
                Box::new(Store(tokens.clone(), api.as_str().to_string()))
            }),
            process: ProcessOptions::default(),
            open_browser: Arc::new(|_| {}),
            keep_awake: Arc::new(|_| {}),
            zone: Zone(|_| 7 * 3600),
            update: None,
            delays: Delays {
                api: Timing::fast(),
                search_debounce: Duration::from_millis(1),
                reconnect_min: Duration::from_millis(20),
                reconnect_max: Duration::from_millis(80),
                notify: Duration::from_millis(2),
                // As good as never: what ends it earlier is what matters here.
                undo: Duration::from_secs(60),
                recheck: Duration::from_secs(30),
            },
        }
    }

    fn start(&mut self) {
        let seen = self.seen.clone();
        let on_change = Arc::new(move |snapshot| {
            seen.0.lock().unwrap().push(snapshot);
            seen.1.notify_all();
        });
        self.engine = Some(RealEngine::start(self.config(), on_change).unwrap());
    }

    fn restart(&mut self) {
        self.engine = None;
        self.seen = Seen::default();
        self.start();
    }

    fn send(&self, command: Command) {
        self.engine.as_ref().unwrap().send(command);
    }

    #[track_caller]
    fn wait(&self, wanted: impl Fn(&Snapshot) -> bool) -> Snapshot {
        // Windows runners are at times five times slower than usual.
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut seen = self.seen.0.lock().unwrap();
        let mut next = seen.len().saturating_sub(1);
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

    fn set_kdx(&self, change: impl FnOnce(&mut common::World)) {
        change(&mut self.komikdex.lock().unwrap());
    }

    fn set_wp(&self, change: impl FnOnce(&mut common::World)) {
        change(&mut self.wordpress.lock().unwrap());
    }

    fn chapter(&self, path: &str, pages: usize) -> PathBuf {
        let folder = self.files.path().join(path);
        std::fs::create_dir_all(&folder).unwrap();
        for i in 0..pages {
            let color = image::Rgb([i as u8, 9, 9]);
            let image = image::RgbImage::from_pixel(300 + i as u32, 320, color);
            image.save(folder.join(format!("{}.png", i + 1))).unwrap();
        }
        folder
    }

    /// Adds chapters of "Judul Manga" and waits until they are settled.
    fn drafts(&self, numbers: &[u32]) -> Snapshot {
        for n in numbers {
            self.chapter(&format!("Judul Manga/Ch {n}"), 6);
        }
        self.add("Judul Manga");
        self.wait(|s| s.drafts.len() == numbers.len() && s.drafts.iter().all(startable))
    }

    fn add(&self, path: &str) {
        self.send(Command::AddPaths(vec![self.files.path().join(path)]));
    }

    fn start_all(&self, numbers: &[u32]) {
        let s = self.drafts(numbers);
        self.send(Command::Start(s.drafts.iter().map(|d| d.id).collect()));
    }

    /// What readers find on [KomikDex, the WordPress site].
    fn published(&self) -> [Vec<f64>; 2] {
        [&self.komikdex, &self.wordpress].map(|world| {
            let world = world.lock().unwrap();
            assert!(!world.token_leaked);
            assert_eq!(world.strange_tokens, 0);
            world.chapters.iter().map(|c| c.1).collect()
        })
    }

    fn work_dirs(&self) -> usize {
        std::fs::read_dir(self.data.path().join("work")).map_or(0, |d| d.count())
    }
}

fn ready(s: &Snapshot, site: SiteId) -> bool {
    s.site(site)
        .is_some_and(|site| site.signed_in() && !site.groups.is_empty())
}

fn startable(draft: &komikdex_core::engine::Draft) -> bool {
    draft.problems.is_empty()
}

fn on(s: &Snapshot, site: SiteId) -> Vec<&Queued> {
    s.queue.iter().filter(|q| q.site == site).collect()
}

fn done(s: &Snapshot, site: SiteId) -> bool {
    let items = on(s, site);
    !items.is_empty() && items.iter().all(|q| q.state == QueuedState::Done)
}

fn all_done(s: &Snapshot) -> bool {
    done(s, KOMIKDEX) && done(s, WP)
}

fn failed(item: &Queued) -> bool {
    matches!(item.state, QueuedState::Failed { .. })
}

fn sites_of(s: &Snapshot, draft: usize) -> Vec<SiteId> {
    s.drafts[draft].targets.iter().map(|to| to.site).collect()
}

#[test]
fn one_upload_reaches_both_sites() {
    let bench = Bench::new();
    assert_eq!(
        bench.engine.as_ref().unwrap().snapshot().sites.len(),
        1,
        "nothing changes until a site is added"
    );
    bench.send(Command::AddSite(format!("{}/manga/judul", bench.bases[1])));
    let s = bench.wait(|s| {
        s.site(WP).is_some_and(
            |site| matches!(&site.account, Account::SigningIn { code, .. } if !code.is_empty()),
        )
    });
    assert_eq!((s.adding.added, s.adding.busy), (Some(WP), false));
    let site = s.site(WP).unwrap();
    assert!(site.wordpress && site.name == "Situs Dua");
    bench.set_wp(|w| w.approved = true);
    bench.wait(|s| ready(s, WP));

    let s = bench.drafts(&[1, 2]);
    assert_eq!(sites_of(&s, 0), [KOMIKDEX, WP]);
    let ids = |site| match &s.drafts[0].target(site).unwrap().manga {
        MangaMatch::Found(manga) => manga.id.clone(),
        other => panic!("{other:?}"),
    };
    assert_eq!([ids(KOMIKDEX), ids(WP)], ["m1", "77"]);

    bench.send(Command::Start(s.drafts.iter().map(|d| d.id).collect()));
    let s = bench.wait(|s| s.queue.len() == 4 && all_done(s));
    let order: Vec<_> = s
        .queue
        .iter()
        .map(|q| (q.number.as_str(), q.site))
        .collect();
    assert_eq!(
        order,
        [("1", KOMIKDEX), ("1", WP), ("2", KOMIKDEX), ("2", WP)]
    );
    assert_eq!(s.queue[0].chapter, s.queue[1].chapter);
    assert_ne!(s.queue[0].id, s.queue[1].id);
    assert_ne!(s.queue[1].chapter, s.queue[2].chapter);
    assert_eq!([&s.queue[0].group, &s.queue[1].group], ["Grup Lima", ""]);
    assert_eq!(bench.published(), [[1.0, 2.0], [1.0, 2.0]]);
    assert_eq!(bench.work_dirs(), 0);
    // The very same pages.
    let pages = |world: &Shared| {
        let world = world.lock().unwrap();
        let keys = &world.chapters[1].2;
        keys.iter()
            .map(|k| world.objects[k].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(pages(&bench.komikdex), pages(&bench.wordpress));
}

#[test]
fn pages_are_prepared_once_for_sites_that_agree() {
    for (quality, dirs) in [(None, 1), (Some(40.0), 2)] {
        let bench = Bench::both();
        bench.set_wp(|w| {
            w.put_delay = Duration::from_millis(100);
            w.quality = quality;
        });
        bench.start_all(&[1]);
        let sending = |q: &&Queued| matches!(q.state, QueuedState::Uploading { done: 1.., .. });
        bench.wait(|s| on(s, WP).iter().any(sending));
        assert_eq!(bench.work_dirs(), dirs, "quality {quality:?}");
        bench.wait(all_done);
        assert_eq!(bench.work_dirs(), 0);
        assert_eq!(bench.published(), [[1.0], [1.0]]);
    }
}

#[test]
fn only_what_failed_is_repeated() {
    let bench = Bench::both();
    bench.set_wp(|w| w.finalize_plan.push_back(Finalize::Reject(vec![1])));
    bench.start_all(&[1, 2]);
    let s = bench.wait(|s| {
        done(s, KOMIKDEX)
            && on(s, WP).iter().any(|q| failed(q))
            && on(s, WP)[1].state == QueuedState::Done
    });
    assert_eq!(bench.published(), [vec![1.0, 2.0], vec![2.0]]);
    // Kept for trying again, as on a single site.
    assert_eq!(bench.work_dirs(), 1);
    // The chapter stays together until all of it is there.
    bench.send(Command::ClearFinished);
    let s2 = bench.wait(|s| s.queue.len() == 2);
    assert!(s2.queue.iter().all(|q| q.number == "1"));

    let ids: Vec<_> = s.queue.iter().map(|q| q.id).collect();
    bench.send(Command::Retry(ids));
    bench.wait(all_done);
    assert_eq!(bench.published(), [vec![1.0, 2.0], vec![2.0, 1.0]]);
    assert_eq!(bench.komikdex.lock().unwrap().finalize_count, 2);
    assert_eq!(bench.work_dirs(), 0);
}

#[test]
fn a_site_that_signs_out_holds_only_itself() {
    let mut bench = Bench::both();
    let s = bench.drafts(&[1, 2, 3]);
    bench.set_wp(|w| {
        w.revoked = true;
        w.approved = false;
    });
    bench.send(Command::Start(s.drafts.iter().map(|d| d.id).collect()));
    let s = bench.wait(|s| done(s, KOMIKDEX) && !ready(s, WP));
    let reason = &s.site(WP).unwrap().account;
    assert!(matches!(reason, Account::SignedOut { reason: Some(_) }));
    assert!(s.komikdex().signed_in());
    assert!(on(&s, WP).iter().all(|q| q.state == QueuedState::Waiting));
    // Only the chapter it needs first is kept ready, not the whole queue.
    assert_eq!(bench.work_dirs(), 1);
    assert_eq!(bench.published(), [vec![1.0, 2.0, 3.0], vec![]]);

    bench.restart();
    bench.set_wp(|w| w.approved = true);
    bench.wait(|s| s.queue.len() == 6 && s.komikdex().signed_in());
    bench.send(Command::SignIn(WP));
    bench.wait(all_done);
    assert_eq!(bench.published()[1], [1.0, 2.0, 3.0]);
    assert_eq!(bench.komikdex.lock().unwrap().finalize_count, 3);
    assert_eq!(bench.work_dirs(), 0);
}

#[test]
fn a_site_out_of_reach_holds_only_itself() {
    for (gone, other) in [(WP, KOMIKDEX), (KOMIKDEX, WP)] {
        let bench = Bench::both();
        let set = |change: fn(&mut common::World)| match gone {
            WP => bench.set_wp(change),
            _ => bench.set_kdx(change),
        };
        let s = bench.drafts(&[1, 2, 3]);
        set(|w| w.offline = true);
        bench.send(Command::Start(s.drafts.iter().map(|d| d.id).collect()));
        let s = bench.wait(|s| done(s, other) && s.site(gone).unwrap().offline);
        assert!(on(&s, gone).iter().all(|q| q.state != QueuedState::Done));
        assert!(!s.site(other).unwrap().offline);
        let name = &s.site(gone).unwrap().name;
        assert!(s.notice.as_ref().unwrap().contains(name), "{:?}", s.notice);
        // As above, or that of the chapter which was just being sent.
        assert!(bench.work_dirs() <= 2, "{}", bench.work_dirs());
        set(|w| w.offline = false);
        // By itself.
        bench.wait(all_done);
        assert_eq!(bench.published(), [[1.0, 2.0, 3.0], [1.0, 2.0, 3.0]]);
        assert_eq!(bench.work_dirs(), 0);
    }
}

#[test]
fn a_site_that_wants_a_newer_version_holds_only_itself() {
    let bench = Bench::both();
    let s = bench.drafts(&[1, 2]);
    bench.set_kdx(|w| w.outdated = true);
    bench.send(Command::Start(s.drafts.iter().map(|d| d.id).collect()));
    let s = bench.wait(|s| done(s, WP) && s.komikdex().outdated.is_some());
    assert!(s.site(WP).unwrap().outdated.is_none());
    assert!(
        on(&s, KOMIKDEX)
            .iter()
            .all(|q| q.state == QueuedState::Waiting)
    );
    bench.set_kdx(|w| w.outdated = false);
    bench.send(Command::CheckVersion);
    bench.wait(all_done);
    assert_eq!(bench.published(), [[1.0, 2.0], [1.0, 2.0]]);
}

#[test]
fn closing_the_app_between_two_sites_repeats_nothing() {
    let mut bench = Bench::both();
    bench.set_wp(|w| w.put_delay = Duration::from_millis(100));
    bench.start_all(&[1, 2]);
    let sending = |q: &&Queued| matches!(q.state, QueuedState::Uploading { done: 1.., .. });
    bench.wait(|s| on(s, WP).iter().any(sending));
    let before = bench.komikdex.lock().unwrap().put_count;
    bench.restart();
    let s = bench.wait(|s| s.queue.len() == 4);
    assert_eq!(s.sites.len(), 2);
    assert_eq!(s.queue[0].chapter, s.queue[1].chapter);
    bench.set_wp(|w| w.put_delay = Duration::ZERO);
    bench.wait(all_done);
    assert_eq!(bench.published(), [[1.0, 2.0], [1.0, 2.0]]);
    // Chapter 2 only.
    assert_eq!(bench.komikdex.lock().unwrap().put_count, before + 6);
    assert_eq!(bench.work_dirs(), 0);
}

#[test]
fn a_site_that_has_the_chapter_already_is_left_out() {
    let bench = Bench::both();
    bench.set_kdx(|w| w.chapters.push((5, 1.0, Vec::new())));
    bench.chapter("Judul Manga/Ch 1", 2);
    bench.add("Judul Manga");
    let there = |s: &Snapshot, site| {
        let to = s.drafts.first().and_then(|d| d.target(site));
        to.is_some_and(|to| to.problems == [Problem::AlreadyExists])
    };
    let s = bench.wait(|s| there(s, KOMIKDEX) && s.drafts.iter().all(startable));
    bench.send(Command::Start(vec![s.drafts[0].id]));
    let s = bench.wait(|s| done(s, WP));
    assert_eq!(s.queue.len(), 1);
    assert_eq!(bench.published(), [[1.0], [1.0]]);

    // On both it is a problem again.
    bench.send(Command::ClearFinished);
    bench.add("Judul Manga");
    let s = bench.wait(|s| there(s, KOMIKDEX) && there(s, WP));
    assert_eq!(s.drafts[0].problems, [Problem::AlreadyExists]);
}

#[test]
fn the_choice_of_sites_and_titles_is_remembered() {
    let mut bench = Bench::both();
    bench.set_wp(|w| w.manga = vec![("8".into(), "Judul Lain".into(), serde_json::json!(null))]);
    bench.chapter("Judul Manga/Ch 1", 1);
    bench.add("Judul Manga");
    let unsure = |s: &Snapshot| {
        let to = s.drafts.first().and_then(|d| d.target(WP));
        to.is_some_and(|to| matches!(&to.manga, MangaMatch::Unsure(list) if list.len() == 1))
    };
    let settled = |s: &Snapshot| s.drafts[0].target(KOMIKDEX).unwrap().problems.is_empty();
    let s = bench.wait(|s| unsure(s) && settled(s));
    assert_eq!(s.drafts[0].problems, [Problem::NoManga]);
    let id = s.drafts[0].id;
    bench.send(Command::SearchManga(WP, "lain".into()));
    let s = bench.wait(|s| s.search.site == WP && !s.search.busy && !s.search.results.is_empty());
    let chosen = s.search.results[0].clone();
    bench.send(Command::SetManga(vec![id], WP, chosen));
    bench.wait(|s| s.drafts.iter().all(startable));

    // One site less, but never none.
    bench.send(Command::SetSite(vec![id], KOMIKDEX, false));
    bench.send(Command::SetSite(vec![id], WP, false));
    bench.wait(|s| sites_of(s, 0) == [WP]);
    bench.send(Command::Remove(vec![id]));
    bench.wait(|s| s.drafts.is_empty());
    bench.restart();
    bench.wait(|s| ready(s, WP));
    bench.add("Judul Manga");
    let s = bench.wait(|s| s.drafts.first().is_some_and(startable));
    assert_eq!(sites_of(&s, 0), [WP]);
    assert_eq!(
        s.drafts[0].targets[0].manga,
        MangaMatch::Found(komikdex_core::engine::MangaRef {
            id: "8".into(),
            title: "Judul Lain".into()
        })
    );
    bench.send(Command::SetSite(vec![s.drafts[0].id], KOMIKDEX, true));
    // In the order of the list; its own title was found again.
    let s = bench.wait(|s| sites_of(s, 0).len() == 2 && startable(&s.drafts[0]));
    assert_eq!(sites_of(&s, 0), [KOMIKDEX, WP]);
}

#[test]
fn a_plan_is_for_every_site() {
    let bench = Bench::both();
    let s = bench.drafts(&[1]);
    bench.send(Command::SetPlan(vec![s.drafts[0].id], Plan::Draft));
    bench.send(Command::Start(vec![s.drafts[0].id]));
    let s = bench.wait(all_done);
    assert!(s.queue.iter().all(|q| q.publish == Publish::Draft));
    for world in [&bench.komikdex, &bench.wordpress] {
        assert_eq!(world.lock().unwrap().unpublished[0].3, "draft");
    }
}

#[test]
fn one_site_of_a_chapter_goes_back_beside_the_other() {
    let bench = Bench::both();
    bench.send(Command::Pause);
    bench.start_all(&[1, 2]);
    let s = bench.wait(|s| s.queue.len() == 4);
    let of = |s: &Snapshot| {
        s.queue
            .iter()
            .map(|q| (q.chapter, q.site))
            .collect::<Vec<_>>()
    };
    let before = of(&s);
    for at in 0..4 {
        bench.send(Command::Remove(vec![s.queue[at].id]));
        let gone = bench.wait(|s| s.queue.len() == 3);
        assert_eq!(gone.removed.unwrap().site, Some(before[at].1));
        bench.send(Command::UndoRemove);
        let back = bench.wait(|s| s.queue.len() == 4);
        assert_eq!(of(&back), before);
    }
}

#[test]
fn a_removed_site_takes_only_its_own_things_along() {
    let mut bench = Bench::both();
    bench.set_wp(|w| w.put_delay = Duration::from_millis(500));
    bench.start_all(&[1, 2]);
    let sending = |q: &&Queued| matches!(q.state, QueuedState::Uploading { done: 1.., .. });
    bench.wait(|s| on(s, WP).iter().any(sending));
    bench.chapter("Judul Manga/Ch 3", 1);
    bench.add("Judul Manga");
    bench.wait(|s| s.drafts.first().is_some_and(startable));
    // KomikDex cannot be removed.
    bench.send(Command::RemoveSite(KOMIKDEX));
    bench.send(Command::RemoveSite(WP));
    let s = bench.wait(|s| s.sites.len() == 1 && s.queue.len() == 2 && done(s, KOMIKDEX));
    assert_eq!(sites_of(&s, 0), [KOMIKDEX]);
    assert_eq!(bench.published(), [vec![1.0, 2.0], vec![]]);
    assert_eq!(bench.tokens.lock().unwrap().len(), 1);
    assert_eq!(bench.work_dirs(), 0);
    let deadline = Instant::now() + Duration::from_secs(5);
    while bench.wordpress.lock().unwrap().logouts == 0 {
        assert!(Instant::now() < deadline, "still signed in there");
        std::thread::sleep(Duration::from_millis(5));
    }

    bench.restart();
    let s = bench.wait(|s| ready(s, KOMIKDEX));
    assert_eq!((s.sites.len(), s.drafts.len()), (1, 1));
    // Added again it is another site, and has to be signed in to again.
    bench.send(Command::AddSite(bench.bases[1].clone()));
    bench.wait(|s| ready(s, WP + 1));
}

#[test]
fn a_site_that_cannot_be_used_is_not_listed() {
    let bench = Bench::both();
    let refused = |words: &str| {
        let s = bench.wait(|s| s.adding.error.is_some());
        assert!(
            s.adding.error.as_ref().unwrap().contains(words),
            "{:?}",
            s.adding
        );
        assert_eq!(s.sites.len(), 2);
        bench.send(Command::CloseAddSite);
        bench.wait(|s| s.adding == Default::default());
    };
    bench.send(Command::AddSite(bench.bases[1].clone()));
    refused("sudah ada di daftar");
    bench.send(Command::AddSite(bench.bases[0].clone()));
    refused("Plugin KomikDex Uploader belum ada");
    bench.set_wp(|w| w.unsupported = true);
    bench.send(Command::AddSite(bench.bases[1].clone()));
    refused("Tema");
}

#[test]
fn only_a_wordpress_site_is_enough() {
    let bench = Bench::both();
    bench.send(Command::SignOut(KOMIKDEX));
    bench.wait(|s| !s.komikdex().signed_in());
    bench.start_all(&[1]);
    let s = bench.wait(|s| done(s, WP));
    assert_eq!(s.queue.len(), 1);
    assert_eq!(bench.published(), [vec![], vec![1.0]]);
}

#[test]
fn a_backup_of_ones_own_groups_leaves_wordpress_out() {
    let bench = Bench::both();
    let folder = bench.files.path().join("cadangan");
    std::fs::create_dir_all(&folder).unwrap();
    bench.send(Command::SetBackupFolder(folder.clone()));
    bench.wait(|s| s.library.backup_folder.as_deref() == Some(folder.as_path()));
    bench.send(Command::StartBackupOf(BackupScope::Mine));
    let s = bench.wait(|s| s.library.job.is_some());
    assert_eq!(s.library.job.unwrap().sites, [KOMIKDEX]);
}
