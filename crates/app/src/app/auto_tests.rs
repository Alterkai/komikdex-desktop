//! The settings of backups that start by themselves, in the real window.

use komikdex_core::engine::{BackupPlan, Every, Library, LibraryManga, MangaKey};

use super::*;
use crate::Auto;
use crate::task::{Registered, Wanted};

fn with(plan: BackupPlan) -> Snapshot {
    let mut library = Library {
        loaded: true,
        backup_folder: Some("/cadangan".into()),
        mangas: ["Apel", "Belimbing", "Ceri"]
            .map(|title| LibraryManga {
                site: KOMIKDEX,
                id: title.to_lowercase(),
                title: title.into(),
                chapters: 3,
                pages: 60,
                backed_up: 1,
                heavy_pages: 0,
            })
            .into(),
        ..Default::default()
    };
    library.auto.plan = plan;
    Snapshot {
        library,
        ..signed_in(Vec::new())
    }
}

fn daily() -> BackupPlan {
    BackupPlan {
        every: Every::Day,
        ..BackupPlan::default()
    }
}

fn auto(harness: &Harness) -> Auto<'_> {
    harness.controller.window().global::<Auto>()
}

#[test]
fn a_schedule_is_chosen_and_kept() {
    let harness = Harness::new(with(BackupPlan::default()));
    harness.controller.shortcut(1);
    harness.draw();
    harness.take();
    let auto = auto(&harness);
    assert_eq!(auto.get_title(), "Cadangan otomatis mati");
    auto.invoke_open();
    harness.draw();
    assert!(auto.get_ready());

    auto.set_every(2);
    auto.set_time("7".into());
    auto.set_which(2);
    auto.invoke_edited();
    assert!(!auto.get_ready() && auto.get_warning(), "no manga yet");
    auto.invoke_save();
    assert_eq!(harness.take(), []);
    auto.invoke_tick("0/ceri".into());
    auto.invoke_tick("0/apel".into());
    auto.invoke_tick("0/apel".into());
    auto.set_search("BEL".into());
    auto.invoke_edited();
    assert_eq!(auto.get_mangas().row_count(), 1);
    auto.set_days("90".into());
    auto.invoke_edited();
    assert!(auto.get_note().starts_with("Berikutnya Senin"));
    harness.draw();
    auto.invoke_save();
    let plan = BackupPlan {
        every: Every::Week(1),
        hour: 7,
        minute: 0,
        mangas: Some(vec![MangaKey {
            site: KOMIKDEX,
            id: "ceri".into(),
        }]),
        mine: false,
        keep_days: Some(90),
    };
    assert_eq!(harness.take(), [Command::SetBackupPlan(plan.clone())]);

    // Opened again, it shows what is kept and not what was typed.
    harness.apply(with(plan));
    auto.set_time("salah".into());
    auto.invoke_open();
    assert_eq!((auto.get_time(), auto.get_which()), ("07.00".into(), 2));
    assert!(auto.get_mangas().row_data(2).unwrap().ticked);
}

#[test]
fn the_task_follows_the_plan() {
    let harness = Harness::new(with(BackupPlan::default()));
    let asked: Arc<Mutex<Vec<Wanted>>> = Arc::default();
    let seen = asked.clone();
    // Before the engine knows the plan, no task may be removed.
    harness.apply(Snapshot::default());
    harness.controller.follow_task(move |wanted| {
        seen.lock().unwrap().push(wanted);
        match wanted {
            Some(_) => Registered::Failed,
            None => Registered::Unknown,
        }
    });
    let wait_for = |count: usize| {
        let start = Instant::now();
        while asked.lock().unwrap().len() < count {
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(2));
        }
        // The answer comes right after.
        std::thread::sleep(Duration::from_millis(20));
        asked.lock().unwrap().clone()
    };
    assert_eq!(wait_for(0), []);
    harness.apply(with(daily()));
    assert_eq!(wait_for(1), [Some((20, 0))]);
    // The same time once more changes nothing.
    harness.apply(with(BackupPlan {
        keep_days: None,
        ..daily()
    }));
    assert!(auto(&harness).get_closed_warning(), "said in the window");
    harness.apply(with(BackupPlan::default()));
    assert_eq!(wait_for(2), [Some((20, 0)), None]);
    harness.apply(with(BackupPlan::default()));
    assert!(!auto(&harness).get_closed_warning());
}

#[test]
fn a_schedule_of_ones_own_groups_names_no_manga() {
    let harness = Harness::new(with(BackupPlan::default()));
    harness.controller.shortcut(1);
    harness.draw();
    harness.take();
    let auto = auto(&harness);
    auto.invoke_open();
    auto.set_every(1);
    auto.set_which(0);
    auto.invoke_edited();
    assert!(auto.get_ready());
    auto.invoke_save();
    let [Command::SetBackupPlan(plan)] = &harness.take()[..] else {
        panic!("no plan");
    };
    assert_eq!((plan.mine, &plan.mangas), (true, &None));
}
