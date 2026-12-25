//! Backups of both sites, whose mangas and chapters have the same ids.

use std::path::Path;

use komikdex_core::background::{self, Ran};
use komikdex_core::engine::{BackupPlan, Every, LibraryJob, LibraryJobState, MangaKey, SiteBackup};
use serde_json::{Value, json};

use super::*;

const KDX_FIRST: &str = "Judul Manga/Chapter 1 [Grup Lima]";
const WP_FIRST: &str = "Situs Dua/Judul Manga/Chapter 1 [Situs Dua]";
const WP_OLD: &str = "Situs Dua/Versi lama/Judul Manga";

fn page(seed: u8) -> Vec<u8> {
    let image = image::RgbImage::from_pixel(300, 320, image::Rgb([seed, 1, 1]));
    let mut out = std::io::Cursor::new(Vec::new());
    image.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

fn key(site: SiteId) -> MangaKey {
    MangaKey {
        site,
        id: "m1".into(),
    }
}

fn midnight() -> BackupPlan {
    BackupPlan {
        every: Every::Day,
        hour: 0,
        ..BackupPlan::default()
    }
}

fn loaded(s: &Snapshot) -> bool {
    s.library.mangas.len() == 2 && !s.library.busy
}

fn names(dir: &Path) -> Vec<String> {
    let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
    let mut names: Vec<_> = entries
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn of(s: &Snapshot, site: SiteId) -> SiteBackup {
    let mut sites = s.library.auto.sites.iter();
    sites.find(|of| of.site == site).unwrap().clone()
}

/// Two chapters on KomikDex and one on the other site.
fn bench() -> Bench {
    let bench = Bench::both();
    bench.set_kdx(|w| {
        w.add_chapter("c1", 1.0, vec![("a.png", page(1)), ("b.png", page(2))]);
        w.add_chapter("c2", 2.0, vec![("a.png", page(3))]);
    });
    bench.set_wp(|w| {
        w.manga = vec![("m1".into(), "Judul Manga".into(), Value::Null)];
        w.add_chapter("c1", 1.0, vec![("a.png", page(11)), ("b.png", page(12))]);
        w.library.chapters[0].group = 1;
    });
    bench.send(Command::SetBackupFolder(bench.files.path().into()));
    bench.send(Command::LoadLibrary);
    bench.wait(|s| loaded(s) && s.library.backup_folder.is_some());
    bench
}

impl Bench {
    fn path(&self, path: &str) -> PathBuf {
        self.files.path().join(path)
    }

    fn backup(&self, sites: &[SiteId]) -> LibraryJob {
        // Anything on its way still shows the job before this one.
        std::thread::sleep(Duration::from_millis(40));
        let from = self.seen.0.lock().unwrap().len();
        self.send(Command::StartBackup(
            sites.iter().map(|id| key(*id)).collect(),
        ));
        let over = |s: &Snapshot| {
            let job = s.library.job.as_ref();
            !s.library.busy
                && job.is_some_and(|j| {
                    matches!(
                        j.state,
                        LibraryJobState::Finished | LibraryJobState::Stopped
                    )
                })
        };
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let seen = self.seen.0.lock().unwrap();
            if let Some(s) = seen[from..].iter().find(|s| over(s)) {
                return s.library.job.clone().unwrap();
            }
            drop(seen);
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn change_wp(&self, seed: u8) {
        self.set_wp(|w| {
            let entry = format!("uploads/new/{seed}.png");
            w.objects.insert(entry.clone(), page(seed));
            w.library.chapters[0].pages[0] = entry;
        });
    }

    /// Makes the old versions there look as if they were replaced long ago.
    fn age(&self, dir: &str) {
        for name in names(&self.path(dir)) {
            let path = self.path(dir).join(name).join("chapter.json");
            let mut chapter: Value =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            chapter["replacedAt"] = json!(komikdex_core::schedule::now() - 90 * 86_400);
            std::fs::write(path, chapter.to_string()).unwrap();
        }
    }

    fn close_with(&mut self, plan: &BackupPlan) {
        self.engine = None;
        self.seen = Seen::default();
        let db = rusqlite::Connection::open(self.data.path().join("uploads.db")).unwrap();
        let plan = serde_json::to_string(plan).unwrap();
        for (key, value) in [("backup_plan", plan.as_str()), ("backup_log", "{}")] {
            let sql = "INSERT OR REPLACE INTO library_settings VALUES (?1, ?2)";
            db.execute(sql, [key, value]).unwrap();
        }
    }

    /// As if the last try was long enough ago.
    fn an_hour_later(&self) {
        let db = rusqlite::Connection::open(self.data.path().join("uploads.db")).unwrap();
        let sql = "SELECT value FROM library_settings WHERE key = 'backup_log'";
        let text: String = db.query_row(sql, [], |r| r.get(0)).unwrap();
        let mut logs: Value = serde_json::from_str(&text).unwrap();
        for log in logs["sites"].as_object_mut().unwrap().values_mut() {
            log["tried"] = Value::Null;
        }
        let sql = "UPDATE library_settings SET value = ?1 WHERE key = 'backup_log'";
        db.execute(sql, [logs.to_string()]).unwrap();
    }

    fn without_window(&self) -> Ran {
        background::run(self.config(), || false).unwrap()
    }

    /// How often each site was asked for its list since the last time.
    fn asked(&self) -> [usize; 2] {
        [&self.komikdex, &self.wordpress].map(|world| {
            let requests = std::mem::take(&mut world.lock().unwrap().requests);
            requests.iter().filter(|p| *p == "/desktop/library").count()
        })
    }

    fn opened(&mut self) -> Snapshot {
        self.start();
        self.send(Command::LoadLibrary);
        self.wait(|s| !s.library.busy && s.library.loaded && !s.library.auto.sites.is_empty())
    }
}

#[test]
fn equal_ids_on_two_sites_are_kept_apart() {
    let bench = bench();
    let job = bench.backup(&[KOMIKDEX, WP]);
    assert_eq!(job.state, LibraryJobState::Finished, "{job:?}");
    assert_eq!((job.chapters_total, job.failures.len()), (3, 0));
    assert_eq!(names(bench.files.path()), ["Judul Manga", "Situs Dua"]);
    assert_eq!(
        names(&bench.path("Situs Dua")),
        ["Judul Manga", "situs.json"]
    );
    let first = |path: &str| std::fs::read(bench.path(path).join("001.png")).unwrap();
    assert_eq!((first(KDX_FIRST), first(WP_FIRST)), (page(1), page(11)));
    let s = bench.wait(|s| loaded(s) && s.library.mangas.iter().all(|m| m.backed_up > 0));
    let counts = s.library.mangas.iter().map(|m| (m.site, m.backed_up));
    assert_eq!(counts.collect::<Vec<_>>(), [(KOMIKDEX, 2), (WP, 1)]);
    // Only KomikDex has pages that can be made smaller.
    assert_eq!(s.library.mangas[1].heavy_pages, 0);
    assert_eq!(bench.backup(&[KOMIKDEX, WP]).chapters_total, 0);

    // What the other site does with the same chapter changes nothing here.
    bench.change_wp(50);
    assert_eq!(bench.backup(&[KOMIKDEX]).chapters_total, 0);
    assert_eq!(bench.backup(&[WP]).chapters_total, 1);
    assert_eq!(first(KDX_FIRST), page(1));
    assert_eq!(names(&bench.path(WP_OLD)).len(), 1);
    assert_eq!(names(bench.files.path()), ["Judul Manga", "Situs Dua"]);

    bench.age(WP_OLD);
    bench.backup(&[KOMIKDEX]);
    assert_eq!(names(&bench.path(WP_OLD)).len(), 1, "not of KomikDex");
    bench.backup(&[WP]);
    assert!(names(&bench.path(WP_OLD)).is_empty());
    assert_eq!((first(KDX_FIRST), first(WP_FIRST)), (page(1), page(50)));
}

#[test]
fn an_old_version_needs_a_copy_of_its_own_site() {
    let bench = bench();
    bench.backup(&[KOMIKDEX, WP]);
    bench.change_wp(50);
    bench.backup(&[WP]);
    bench.age(WP_OLD);
    // KomikDex still has a chapter with this id.
    std::fs::remove_dir_all(bench.path(WP_FIRST)).unwrap();
    bench.set_wp(|w| w.library.chapters.clear());
    bench.backup(&[KOMIKDEX, WP]);
    assert_eq!(names(&bench.path(WP_OLD)).len(), 1);
}

#[test]
fn a_site_that_fails_does_not_stop_the_other() {
    let bench = bench();
    bench.set_wp(|w| w.offline = true);
    let job = bench.backup(&[WP, KOMIKDEX]);
    assert_eq!(job.state, LibraryJobState::Finished);
    assert_eq!((job.chapters_done, job.failures.len()), (2, 1));
    assert_eq!(job.failures[0].chapter, "Situs Dua");

    // Neither does one where the session ended.
    bench.set_wp(|w| (w.offline, w.revoked) = (false, true));
    bench.set_kdx(|w| w.add_chapter("c3", 3.0, vec![("a.png", page(4))]));
    let job = bench.backup(&[KOMIKDEX, WP]);
    assert_eq!(job.chapters_done, 1, "{job:?}");
    let s = bench.wait(|s| !s.site(WP).unwrap().signed_in());
    assert!(s.komikdex().signed_in() && s.library.job.is_some());
    assert_eq!(s.library.mangas.len(), 1);
}

#[test]
fn signing_out_of_one_site_stops_only_its_part() {
    let bench = bench();
    bench.set_wp(|w| w.library.download_delay = Duration::from_secs(30));
    bench.send(Command::StartBackup(vec![key(KOMIKDEX), key(WP)]));
    bench.wait(|s| {
        let job = s.library.job.as_ref();
        job.is_some_and(|j| j.current.ends_with("(Situs Dua)"))
    });
    bench.send(Command::SignOut(WP));
    let s = bench.wait(|s| {
        let job = s.library.job.as_ref();
        job.is_some_and(|j| j.state == LibraryJobState::Finished)
    });
    let job = s.library.job.unwrap();
    assert_eq!((job.chapters_done, job.failures.len()), (2, 0));
    assert!(!s.library.auto.sites.iter().any(|of| of.site == WP));
}

#[test]
fn without_a_window_only_the_site_that_failed_is_tried_again() {
    let mut bench = bench();
    bench.close_with(&midnight());
    bench.set_wp(|w| w.offline = true);
    assert!(matches!(bench.without_window(), Ran::Failed(_)));
    assert!(bench.path(KDX_FIRST).is_dir() && !bench.path("Situs Dua").exists());
    assert!(matches!(bench.without_window(), Ran::NotDue));

    bench.set_wp(|w| w.offline = false);
    bench.an_hour_later();
    bench.asked();
    assert!(matches!(bench.without_window(), Ran::Done));
    assert_eq!(bench.asked(), [0, 1]);
    assert!(bench.path(WP_FIRST).is_dir());
    let s = bench.opened();
    for site in [KOMIKDEX, WP] {
        let of = of(&s, site);
        assert!(of.last_ok.is_some() && of.trouble.is_none(), "{of:?}");
    }
    assert_eq!(bench.published(), [Vec::<f64>::new(), Vec::new()]);
}

#[test]
fn a_site_that_was_used_and_lost_its_session_is_said() {
    let mut bench = bench();
    bench.backup(&[KOMIKDEX, WP]);
    bench.set_wp(|w| w.revoked = true);
    bench.send(Command::LoadLibrary);
    bench.wait(|s| !s.site(WP).unwrap().signed_in());
    bench.send(Command::SetBackupPlan(midnight()));
    let s = bench.wait(|s| s.library.auto.plan == midnight());
    assert!(of(&s, WP).signed_out && !of(&s, KOMIKDEX).signed_out);
    // Leaving on purpose is no trouble.
    bench.send(Command::SignOut(WP));
    bench.wait(|s| s.library.auto.sites.len() == 1);
    bench.close_with(&midnight());
    assert!(matches!(bench.without_window(), Ran::Done));
}

#[test]
fn pages_that_stay_gone_are_said_once_and_do_not_pile_up() {
    let mut bench = bench();
    bench.set_wp(|w| drop(w.objects.remove("uploads/c1/b.png")));
    bench.close_with(&midnight());
    assert!(matches!(bench.without_window(), Ran::Partly));
    let written = |bench: &Bench| {
        let file = bench.path(WP_FIRST).join("chapter.json");
        std::fs::metadata(file).unwrap().modified().unwrap()
    };
    let before = written(&bench);
    bench.an_hour_later();
    assert!(matches!(bench.without_window(), Ran::Done));
    assert_eq!(written(&bench), before, "the same copy");
    assert!(!bench.path("Situs Dua/Versi lama").exists());
    let s = bench.opened();
    let of = of(&s, WP);
    assert_eq!((of.lacking, of.trouble.is_none()), (1, true));
}

#[test]
fn an_advertisement_in_place_of_a_page_counts_as_a_page_that_is_gone() {
    let mut bench = bench();
    let html = b"<html>domain ini dijual</html>".to_vec();
    bench.set_wp(|w| drop(w.objects.insert("uploads/c1/b.png".into(), html)));
    bench.close_with(&midnight());
    assert!(matches!(bench.without_window(), Ran::Partly));
    assert_eq!(names(&bench.path(WP_FIRST)), ["001.png", "chapter.json"]);
    bench.an_hour_later();
    assert!(matches!(bench.without_window(), Ran::Done));
}

#[test]
fn an_advertisement_does_not_make_the_other_pages_load_again() {
    let bench = bench();
    assert!(bench.backup(&[WP]).failures.is_empty());
    bench.set_wp(|w| {
        w.objects.insert("uploads/new/1.png".into(), page(60));
        w.objects
            .insert("uploads/new/iklan.png".into(), b"<html></html>".to_vec());
        w.library.chapters[0].pages = ["uploads/new/1.png", "uploads/new/iklan.png"]
            .map(String::from)
            .into();
    });
    assert_eq!(bench.backup(&[WP]).failures.len(), 1);
    bench.set_wp(|w| w.library.downloads.clear());
    assert_eq!(bench.backup(&[WP]).failures.len(), 1);
    let asked = bench.wordpress.lock().unwrap().library.downloads.clone();
    assert_eq!(asked, ["uploads/new/iklan.png"]);
}

#[test]
fn a_page_that_stays_gone_holds_only_its_own_chapter() {
    let bench = bench();
    bench.set_wp(|w| {
        w.add_chapter("c2", 2.0, vec![("a.png", page(21))]);
        w.library.chapters[1].group = 1;
    });
    let both = |bench: &Bench| {
        assert!(bench.backup(&[WP]).failures.is_empty());
    };
    both(&bench);
    let change = |bench: &Bench, chapter: usize, entry: &'static str, seed: u8| {
        bench.set_wp(|w| {
            w.objects.insert(entry.into(), page(seed));
            w.library.chapters[chapter].pages[0] = entry.into();
        });
    };
    change(&bench, 0, "uploads/new/1.png", 50);
    change(&bench, 1, "uploads/new/2.png", 51);
    both(&bench);
    assert_eq!(names(&bench.path(WP_OLD)).len(), 2);
    bench.age(WP_OLD);

    // Chapter 1 changes once more, but one of its new pages is gone.
    change(&bench, 0, "uploads/new/3.png", 52);
    bench.set_wp(|w| w.library.chapters[0].pages[1] = "uploads/new/gone.png".into());
    assert_eq!(bench.backup(&[WP]).failures.len(), 1);
    let left = names(&bench.path(WP_OLD));
    assert!(
        left.len() == 1 && left[0].starts_with("Chapter 1"),
        "{left:?}"
    );
    let first = || std::fs::read(bench.path(WP_FIRST).join("001.png")).unwrap();
    assert_eq!(first(), page(50), "the complete copy stays");

    // Only the page that was gone is asked for.
    bench.set_wp(|w| drop(std::mem::take(&mut w.library.downloads)));
    assert_eq!(bench.backup(&[WP]).failures.len(), 1);
    let asked =
        |bench: &Bench| std::mem::take(&mut bench.wordpress.lock().unwrap().library.downloads);
    assert_eq!(asked(&bench), ["uploads/new/gone.png"]);
    bench.set_wp(|w| drop(w.objects.insert("uploads/new/gone.png".into(), page(53))));
    both(&bench);
    assert_eq!(first(), page(52));
}

#[test]
fn a_backup_goes_back_to_the_site_it_was_made_of() {
    let bench = bench();
    bench.backup(&[KOMIKDEX, WP]);
    bench.set_wp(|w| w.library.chapters.clear());
    bench.send(Command::RestoreBackup(bench.files.path().into()));
    let s = bench.wait(|s| !s.scanning && !s.drafts.is_empty());
    assert_eq!(s.drafts.len(), 1, "KomikDex still has its own");
    let targets: Vec<_> = s.drafts[0].targets.iter().map(|to| to.site).collect();
    assert_eq!(targets, [WP]);
    assert!(matches!(&s.drafts[0].targets[0].manga, MangaMatch::Found(m) if m.id == "m1"));

    bench.send(Command::Remove(vec![s.drafts[0].id]));
    bench.send(Command::SignOut(WP));
    bench.wait(|s| s.drafts.is_empty() && !s.site(WP).unwrap().signed_in());
    bench.send(Command::RestoreBackup(bench.path("Situs Dua")));
    let s = bench.wait(|s| s.notice.is_some());
    assert!(s.notice.unwrap().contains("Masuk ke situs itu dulu"));
    assert!(s.drafts.is_empty());
}

#[test]
fn a_new_site_waits_for_the_next_time_and_a_removed_one_is_forgotten() {
    let bench = Bench::new();
    bench.send(Command::SetBackupFolder(bench.files.path().into()));
    bench.send(Command::SetBackupPlan(midnight()));
    bench.set_wp(|w| w.approved = true);
    bench.send(Command::AddSite(bench.bases[1].clone()));
    let s = bench.wait(|s| ready(s, WP) && s.library.auto.sites.len() == 2);
    assert!(s.library.job.is_none(), "nothing starts at once");

    let chosen = BackupPlan {
        mangas: Some(vec![key(KOMIKDEX), key(WP)]),
        ..midnight()
    };
    bench.send(Command::SetBackupPlan(chosen));
    bench.send(Command::RemoveSite(WP));
    let s = bench.wait(|s| s.sites.len() == 1);
    assert_eq!(s.library.auto.plan.mangas, Some(vec![key(KOMIKDEX)]));
}
