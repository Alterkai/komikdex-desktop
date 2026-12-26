//! Backups of the account's own groups, or of all it can reach.

use komikdex_core::background::Ran;
use komikdex_core::engine::{BackupPlan, BackupScope, Every};

use super::*;

/// Two groups in one manga; this account is in the first only, and sees the
/// second because it is staff.
fn two_groups(world: &mut World) {
    two_chapters(world);
    world.library.chapters[1].group = 6;
    world.groups = vec![(5, "Grup Lima".into()), (6, "Grup Enam".into())];
    world.not_member = vec![6];
}

const OF_ANOTHER: &str = "Judul Manga/Chapter 2.5 [Grup Enam]";

#[test]
fn a_backup_of_ones_own_groups_goes_chapter_by_chapter() {
    let bench = Bench::new(two_groups);
    let s = bench.wait(settled);
    let mine: Vec<bool> = s.library.chapters.iter().map(|c| c.mine).collect();
    assert_eq!(mine, [true, false]);

    let done = bench.run(Command::StartBackupOf(BackupScope::Mine));
    assert_eq!(done.state, LibraryJobState::Finished, "{done:?}");
    assert_eq!(done.chapters_total, 1);
    assert!(bench.path(FIRST).is_dir() && !bench.path(OF_ANOTHER).exists());

    // What is new in the group comes along without being chosen.
    bench.set(|w| {
        w.add_chapter("m1-3", 3.0, vec![("a.png", png(303, 320, 7))]);
    });
    let done = bench.run(Command::StartBackupOf(BackupScope::Mine));
    assert_eq!(done.chapters_total, 1);

    let done = bench.run(Command::StartBackupOf(BackupScope::All));
    assert_eq!(done.chapters_total, 1);
    assert!(bench.path(OF_ANOTHER).is_dir());
}

#[test]
fn a_website_that_sends_no_roles_lists_only_ones_own_groups() {
    let bench = Bench::new(two_chapters);
    let done = bench.run(Command::StartBackupOf(BackupScope::Mine));
    assert_eq!(done.chapters_total, 2);
}

#[test]
fn an_account_in_no_group_saves_nothing_of_its_own() {
    let bench = Bench::new(|w| {
        two_groups(w);
        w.not_member = vec![5, 6];
    });
    let done = bench.run(Command::StartBackupOf(BackupScope::Mine));
    assert_eq!(done.state, LibraryJobState::Finished, "{done:?}");
    assert_eq!(done.chapters_total, 0);
    assert!(entries(bench.backup.path()).is_empty());
}

#[test]
fn a_lost_connection_is_waited_out_while_asking_for_the_groups() {
    let bench = Bench::new(two_groups);
    bench.set(|w| w.offline = true);
    bench.send(Command::StartBackupOf(BackupScope::Mine));
    bench.wait(|s| waiting(s).is_some());
    bench.set(|w| w.offline = false);
    bench.wait(over);
    assert!(bench.path(FIRST).is_dir() && !bench.path(OF_ANOTHER).exists());
}

#[test]
fn a_scheduled_backup_of_ones_own_groups_stays_one() {
    let mut bench = Bench::new(two_groups);
    bench.backup();
    bench.set(|w| {
        w.add_chapter("m1-3", 3.0, vec![("a.png", png(303, 320, 7))]);
        w.library.chapters[2].group = 6;
        w.add_chapter("m1-4", 4.0, vec![("a.png", png(304, 320, 8))]);
    });
    bench.close_with(&BackupPlan {
        every: Every::Day,
        hour: 0,
        mine: true,
        ..BackupPlan::default()
    });
    assert!(matches!(bench.without_window(), Ran::Done));
    assert!(bench.path("Judul Manga/Chapter 4 [Grup Lima]").is_dir());
    assert!(!bench.path("Judul Manga/Chapter 3 [Grup Enam]").exists());
}
