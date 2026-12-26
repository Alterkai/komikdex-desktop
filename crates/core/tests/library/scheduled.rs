//! Old versions and backups that start by themselves.

use komikdex_core::background::{self, Ran};
use komikdex_core::engine::{BackupPlan, Every};

use super::*;

const DAY: i64 = 24 * 60 * 60;
const OLD: &str = "Versi lama/Judul Manga";

/// Midnight has always passed today.
fn midnight() -> BackupPlan {
    BackupPlan {
        every: Every::Day,
        hour: 0,
        ..BackupPlan::default()
    }
}

impl Bench {
    /// Another first page for chapter `index`.
    fn change(&self, index: usize, seed: u64) {
        self.set(|w| {
            let entry = format!("uploads/changed/{seed}.png");
            w.objects.insert(entry.clone(), png(300, 320, seed));
            w.library.chapters[index].pages[0] = entry;
        });
    }

    fn old_versions(&self) -> Vec<String> {
        match self.path(OLD).is_dir() {
            true => entries(&self.path(OLD)),
            false => Vec::new(),
        }
    }

    /// Makes every old version look as if it was replaced so long ago.
    fn age(&self, days: i64) {
        for name in self.old_versions() {
            let path = format!("{OLD}/{name}/chapter.json");
            let mut chapter = self.json(&path);
            chapter["replacedAt"] = json!(komikdex_core::schedule::now() - days * DAY);
            std::fs::write(self.path(&path), chapter.to_string()).unwrap();
        }
    }

    fn db(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(self.data.path().join("uploads.db")).unwrap()
    }

    /// Closes the app and leaves this plan, whose time has come.
    pub(crate) fn close_with(&mut self, plan: &BackupPlan) {
        self.engine = None;
        self.seen = Seen::default();
        let plan = serde_json::to_string(plan).unwrap();
        let sql = "INSERT OR REPLACE INTO library_settings VALUES (?1, ?2)";
        let db = self.db();
        db.execute(sql, ["backup_plan", &plan]).unwrap();
        db.execute(sql, ["backup_log", "{}"]).unwrap();
    }

    fn log(&self) -> Value {
        let sql = "SELECT value FROM library_settings WHERE key = 'backup_log'";
        let text: String = self.db().query_row(sql, [], |r| r.get(0)).unwrap();
        let logs: Value = serde_json::from_str(&text).unwrap();
        logs["sites"]["0"].clone()
    }

    fn trouble(&self) -> String {
        self.log()["trouble"]["message"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    }

    pub(crate) fn without_window(&self) -> Ran {
        background::run(self.config(), || false).unwrap()
    }
}

#[test]
fn a_changed_chapter_keeps_its_old_version_for_a_while() {
    let bench = Bench::new(two_chapters);
    bench.backup();
    let before = bench.set(|w| w.page_bytes("m1-1"));
    bench.change(0, 50);
    assert_eq!(bench.backup().chapters_total, 1);
    let old = bench.old_versions();
    assert_eq!(old.len(), 1);
    assert!(
        old[0].starts_with("Chapter 1 [Grup Lima] (diganti 20"),
        "{old:?}"
    );
    let folder = bench.path(OLD).join(&old[0]);
    assert_eq!(std::fs::read(folder.join("001.jpg")).unwrap(), before[0]);
    assert_eq!(std::fs::read(folder.join("002.webp")).unwrap(), before[1]);

    // It is no backup of anything the website has.
    let s = bench.after(Command::LoadLibrary, settled);
    assert_eq!(s.library.mangas[0].backed_up, 2);
    assert_eq!(bench.backup().chapters_total, 0);

    bench.age(29);
    bench.backup();
    assert_eq!(bench.old_versions(), old, "not thirty days yet");
    bench.age(31);
    bench.backup();
    assert!(bench.old_versions().is_empty());
    assert_eq!(entries(&bench.path(FIRST)).len(), 3);
}

#[test]
fn old_versions_stay_for_good_if_wanted() {
    let bench = Bench::new(two_chapters);
    let plan = BackupPlan {
        keep_days: None,
        ..BackupPlan::default()
    };
    bench.after(Command::SetBackupPlan(plan.clone()), |s| {
        s.library.auto.plan == plan
    });
    bench.backup();
    bench.change(0, 50);
    bench.backup();
    bench.age(3000);
    bench.backup();
    assert_eq!(bench.old_versions().len(), 1);
}

#[test]
fn whatever_the_website_says_the_newest_copy_stays() {
    let bench = Bench::new(two_chapters);
    bench.backup();
    bench.change(0, 50);
    bench.backup();
    bench.age(9000);
    let kept = |bench: &Bench, why: &str| {
        for folder in [FIRST, SECOND] {
            assert!(bench.path(folder).join("chapter.json").is_file(), "{why}");
        }
        assert!(bench.path(FIRST).join("001.png").is_file(), "{why}");
        assert!(bench.path(SECOND).join("001.png").is_file(), "{why}");
    };

    // Nothing is removed at all unless the backup went through.
    bench.set(|w| w.library.unsupported = true);
    assert_eq!(bench.backup().state, LibraryJobState::Stopped);
    kept(&bench, "the request failed");
    assert_eq!(bench.old_versions().len(), 1);
    bench.set(|w| {
        w.library.unsupported = false;
        w.library.no_url.insert("uploads/m1-3/a.webp".into());
        w.add_chapter("m1-3", 3.0, vec![("a.webp", webp(300, 320, 4))]);
    });
    assert_eq!(bench.backup().failures.len(), 1);
    kept(&bench, "a chapter failed");
    assert!(
        bench.old_versions().is_empty(),
        "not of the one that failed"
    );

    // Pages gone, then chapters, then the group.
    bench.set(|w| {
        w.library.chapters.truncate(2);
        w.library.chapters[1].pages.clear();
    });
    assert_eq!(bench.backup().failures.len(), 1);
    kept(&bench, "a chapter without pages");
    bench.set(|w| w.library.chapters.clear());
    assert!(bench.backup().failures.is_empty());
    kept(&bench, "an empty list");
    bench.set(|w| w.groups.clear());
    bench.backup();
    kept(&bench, "left the group");
}

#[test]
fn an_old_version_without_a_newer_copy_stays() {
    let bench = Bench::new(two_chapters);
    bench.backup();
    bench.change(0, 50);
    bench.backup();
    bench.age(9000);
    std::fs::remove_dir_all(bench.path(FIRST)).unwrap();
    bench.set(|w| w.library.chapters.remove(0));
    bench.backup();
    assert_eq!(bench.old_versions().len(), 1);
}

#[test]
fn old_versions_are_restored_only_when_chosen() {
    let bench = Bench::new(two_chapters);
    bench.backup();
    bench.change(0, 50);
    bench.backup();
    bench.set(|w| w.library.chapters.clear());
    std::fs::remove_dir_all(bench.path(FIRST)).unwrap();
    let restore = |path: PathBuf, chapters: usize| {
        let s = bench.after(Command::RestoreBackup(path), |s| {
            !s.scanning && s.drafts.len() == chapters
        });
        let numbers: Vec<_> = s.drafts.iter().map(|d| d.number.clone()).collect();
        let ids = s.drafts.iter().map(|d| d.id).collect();
        bench.after(Command::Remove(ids), |s| s.drafts.is_empty());
        numbers
    };
    assert_eq!(restore(bench.backup.path().into(), 1), ["2.5"]);
    assert_eq!(restore(bench.path("Versi lama"), 1), ["1"]);
    let one = bench.path(OLD).join(&bench.old_versions()[0]);
    assert_eq!(restore(one, 1), ["1"]);

    let s = bench.after(Command::SetBackupFolder(bench.path(OLD)), |s| {
        s.library.error.is_some()
    });
    assert!(s.library.error.unwrap().contains("versi lama"));
    assert_eq!(s.library.backup_folder, Some(bench.backup.path().into()));
}

#[test]
fn the_open_app_does_what_is_due_once() {
    let mut bench = Bench::new(two_chapters);
    bench.close_with(&midnight());
    bench.start();
    let s = bench.wait(|s| over(s) && settled(s));
    assert_eq!(job(&s).chapters_done, 2, "without opening the library page");
    let site = &s.library.auto.sites[0];
    assert!(site.last_ok.is_some() && site.trouble.is_none());
    assert!(s.library.auto.next.is_some());

    // The task of the system finds the app at work.
    assert!(matches!(bench.without_window(), Ran::Elsewhere));
    bench.engine = None;
    assert!(matches!(bench.without_window(), Ran::NotDue));
    bench.seen = Seen::default();
    bench.start();
    bench.send(Command::LoadLibrary);
    let s = bench.wait(settled);
    assert!(s.library.job.is_none());
    assert_eq!(s.library.auto.plan, midnight());
}

#[test]
fn a_backup_that_starts_by_itself_lets_uploads_go_first() {
    let mut bench = Bench::new(two_chapters);
    let folder = bench.data.path().join("baru/Judul Manga/Ch 9");
    std::fs::create_dir_all(&folder).unwrap();
    noise(300, 320, 1).save(folder.join("1.png")).unwrap();
    let s = bench.after(Command::AddPaths(vec![folder]), |s| {
        s.drafts.first().is_some_and(|d| d.problems.is_empty())
    });
    bench.set(|w| w.put_delay = Duration::from_millis(1500));
    bench.after(Command::Start(vec![s.drafts[0].id]), |s| {
        !s.queue.is_empty()
    });
    // Closed in the middle of it, with a backup due at the next start.
    bench.close_with(&midnight());
    bench.start();
    let s = bench.wait(|s| s.library.job.is_some());
    assert_eq!(s.queue[0].state, QueuedState::Done);
    assert_eq!(job(&bench.wait(over)).chapters_done, 2);
}

#[test]
fn a_backup_without_a_window_saves_what_was_chosen() {
    let mut bench = Bench::new(two_chapters);
    bench.set(|w| w.manga.push(("m2".into(), "Lain".into(), json!({}))));
    bench.set(|w| w.library.chapters[1].manga = "m2".into());
    let chosen = BackupPlan {
        mangas: Some(vec![komikdex("m2")]),
        ..midnight()
    };
    bench.close_with(&chosen);
    bench.awake.lock().unwrap().clear();
    assert!(matches!(bench.without_window(), Ran::Done));
    assert_eq!(*bench.awake.lock().unwrap(), [true, false]);
    assert_eq!(entries(bench.backup.path()), ["Lain"]);
    assert!(bench.log()["last_ok"].is_i64());
    assert!(matches!(bench.without_window(), Ran::NotDue));

    // All of them, also one that is new.
    bench.close_with(&midnight());
    assert!(matches!(bench.without_window(), Ran::Done));
    assert_eq!(entries(bench.backup.path()), ["Judul Manga", "Lain"]);
}

#[test]
fn without_a_schedule_nothing_runs() {
    let mut bench = Bench::new(two_chapters);
    bench.close_with(&BackupPlan::default());
    assert!(matches!(bench.without_window(), Ran::Off));
    assert!(entries(bench.backup.path()).is_empty());

    let empty = tempfile::tempdir().unwrap();
    let config = Config {
        data_dir: empty.path().into(),
        ..bench.config()
    };
    assert!(matches!(
        background::run(config, || false).unwrap(),
        Ran::Off
    ));
    assert!(entries(empty.path()).is_empty(), "leaves no trace");
}

#[test]
fn a_drive_that_is_unplugged_is_said_and_not_made_up_for() {
    let mut bench = Bench::new(two_chapters);
    let drive = bench.path("drive");
    std::fs::create_dir(&drive).unwrap();
    bench.after(Command::SetBackupFolder(drive.clone()), |s| {
        settled(s) && s.library.backup_folder.as_ref() == Some(&drive)
    });
    bench.close_with(&midnight());
    std::fs::remove_dir(&drive).unwrap();
    assert!(matches!(bench.without_window(), Ran::Failed(_)));
    assert!(bench.trouble().contains("Sambungkan drivenya"));
    assert!(!drive.exists());
    // Not at once again, and the window shows it.
    assert!(matches!(bench.without_window(), Ran::NotDue));
    bench.start();
    bench.send(Command::LoadLibrary);
    let s = bench.wait(|s| settled(s) && over(s));
    assert!(s.library.auto.sites[0].trouble.is_some());
    assert!(!drive.exists());
}

#[test]
fn without_internet_the_backup_without_a_window_gives_up() {
    let mut bench = Bench::new(two_chapters);
    bench.close_with(&midnight());
    bench.set(|w| w.offline = true);
    let start = Instant::now();
    assert!(matches!(bench.without_window(), Ran::Failed(_)));
    assert!(start.elapsed() < Duration::from_secs(20));
    assert!(bench.trouble().contains("internet"), "{}", bench.trouble());
}

#[test]
fn a_session_that_ended_is_said() {
    let mut bench = Bench::new(two_chapters);
    bench.close_with(&midnight());
    bench.set(|w| w.revoked = true);
    assert!(matches!(bench.without_window(), Ran::Failed(_)));
    assert!(bench.trouble().contains("masuk lagi"));

    bench.close_with(&midnight());
    bench.token.delete().unwrap();
    assert!(matches!(bench.without_window(), Ran::Failed(_)));
    assert!(bench.trouble().contains("masuk lagi"));

    // Signing in is all it takes.
    bench.set(|w| (w.revoked, w.approved) = (false, true));
    bench.start();
    bench.send(Command::SignIn(KOMIKDEX));
    let s = bench.wait(|s| over(s) && settled(s));
    assert_eq!(job(&s).chapters_done, 2);
    assert!(s.library.auto.sites[0].trouble.is_none());
}

#[test]
fn two_at_once_make_one_backup() {
    let mut bench = Bench::new(two_chapters);
    bench.set(|w| w.library.download_delay = Duration::from_millis(100));
    bench.close_with(&midnight());
    let ran: Vec<Ran> = std::thread::scope(|scope| {
        let bench = &bench;
        let all: Vec<_> = (0..4)
            .map(|_| {
                let config = bench.config();
                scope.spawn(move || background::run(config, || false).unwrap())
            })
            .collect();
        all.into_iter().map(|t| t.join().unwrap()).collect()
    });
    let done = ran.iter().filter(|r| matches!(r, Ran::Done)).count();
    assert_eq!(done, 1, "{ran:?}");
    assert_eq!(bench.downloads(), 3, "each page once");
}

#[test]
fn an_app_that_opens_goes_on_with_the_backup() {
    let mut bench = Bench::new(two_chapters);
    bench.set(|w| w.library.download_delay = Duration::from_millis(400));
    bench.close_with(&midnight());
    let config = bench.config();
    let hidden = std::thread::spawn(move || background::run(config, || false).unwrap());
    while bench.set(|w| w.library.downloads.is_empty()) {
        std::thread::sleep(Duration::from_millis(5));
    }
    bench.start();
    let ran = hidden.join().unwrap();
    assert!(matches!(ran, Ran::GaveWay), "{ran:?}");
    let s = bench.wait(|s| over(s) && settled(s));
    assert_eq!(job(&s).state, LibraryJobState::Finished);
    assert!(s.library.auto.sites[0].last_ok.is_some());
    assert_eq!(entries(&bench.path(FIRST)).len(), 3);
    assert!(!bench.data.path().join("background.leave").exists());
}

#[test]
fn an_installer_ends_the_backup_without_a_window() {
    let mut bench = Bench::new(two_chapters);
    bench.close_with(&midnight());
    bench.set(|w| w.library.download_delay = Duration::from_secs(30));
    let start = Instant::now();
    let ran = background::run(bench.config(), move || start.elapsed().as_millis() > 300);
    assert!(matches!(ran.unwrap(), Ran::GaveWay));
    assert!(start.elapsed() < Duration::from_secs(10));
    // It is still due.
    bench.set(|w| w.library.download_delay = Duration::ZERO);
    assert!(matches!(bench.without_window(), Ran::Done));
}
