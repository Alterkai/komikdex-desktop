use super::*;
use crate::library::backup::Miss;

const HOUR: i64 = 60 * 60;
const DAY: i64 = 24 * HOUR;
const WIB: Zone = Zone(|_| 7 * HOUR);
const WIT: Zone = Zone(|_| 9 * HOUR);
const UTC: Zone = Zone(|_| 0);
/// An hour ahead from 28 March to 31 October 2027, 01.00 UTC.
const EUROPE: Zone = Zone(|unix| match unix {
    1_806_195_600..1_824_944_400 => 2 * HOUR,
    _ => HOUR,
});

fn at(day: u8, hour: u8, minute: u8, zone: Zone) -> i64 {
    month(1, day, hour, minute, zone)
}

fn month(month: u8, day: u8, hour: u8, minute: u8, zone: Zone) -> i64 {
    zone.to_unix(WallTime::new(2027, month, day, hour, minute).unwrap())
}

fn daily() -> BackupPlan {
    BackupPlan {
        every: Every::Day,
        ..BackupPlan::default()
    }
}

fn settled(time: i64) -> Log {
    Log {
        settled: Some(time),
        ..Log::default()
    }
}

/// Runs what is due at `now`, successfully, and says which time it was for.
fn run(log: &mut Log, plan: &BackupPlan, now: i64, zone: Zone) -> Option<i64> {
    let due = log.due(plan, now, zone)?;
    log.ended(Some(due), Outcome::Done, now + 60);
    Some(due.time)
}

#[test]
fn it_is_off_and_keeps_a_month_until_someone_decides() {
    let plan = BackupPlan::default();
    assert_eq!((plan.every, plan.keep_days), (Every::Never, Some(30)));
    let now = at(4, 21, 0, WIB);
    assert_eq!(plan.next(now, WIB), None);
    assert_eq!(Log::default().due(&plan, now, WIB), None);
}

#[test]
fn a_day_and_a_week_have_their_times() {
    let plan = daily();
    let before = at(4, 19, 59, WIB);
    assert_eq!(plan.last(before, WIB), Some(at(3, 20, 0, WIB)));
    assert_eq!(plan.next(before, WIB), Some(at(4, 20, 0, WIB)));
    let on_time = at(4, 20, 0, WIB);
    assert_eq!(plan.last(on_time, WIB), Some(on_time));
    assert_eq!(plan.next(on_time, WIB), Some(at(5, 20, 0, WIB)));

    // 4 January 2027 is a Monday.
    let weekly = |day| BackupPlan {
        every: Every::Week(day),
        ..daily()
    };
    for (day, last, next) in [(1, 28 - 31, 4), (0, 3, 10), (2, 29 - 31, 5)] {
        let january = |day: i64| at(1, 20, 0, WIB) + (day - 1) * DAY;
        assert_eq!(weekly(day).last(before, WIB), Some(january(last)), "{day}");
        assert_eq!(weekly(day).next(before, WIB), Some(january(next)), "{day}");
    }
}

#[test]
fn each_time_is_done_once() {
    let (plan, mut log) = (daily(), settled(at(4, 12, 0, WIB)));
    assert_eq!(run(&mut log, &plan, at(4, 19, 59, WIB), WIB), None);
    let time = at(4, 20, 0, WIB);
    assert_eq!(run(&mut log, &plan, time + 5, WIB), Some(time));
    assert_eq!(log.last_ok, Some(time + 65));
    for later in [time + 5, time + HOUR, time + DAY - 1] {
        assert_eq!(run(&mut log, &plan, later, WIB), None);
    }
    assert_eq!(run(&mut log, &plan, time + DAY, WIB), Some(time + DAY));
}

#[test]
fn a_computer_that_was_off_catches_up_once() {
    let (plan, mut log) = (daily(), settled(at(4, 20, 0, WIB)));
    let back = at(20, 9, 0, WIB);
    assert_eq!(run(&mut log, &plan, back, WIB), Some(at(19, 20, 0, WIB)));
    assert_eq!(run(&mut log, &plan, back + 60, WIB), None);

    // A week that passed with the computer off on its day.
    let plan = BackupPlan {
        every: Every::Week(1),
        ..plan
    };
    let mut log = settled(at(4, 20, 0, WIB));
    let friday = at(15, 9, 0, WIB);
    assert_eq!(run(&mut log, &plan, friday, WIB), Some(at(11, 20, 0, WIB)));
    assert_eq!(run(&mut log, &plan, friday + DAY, WIB), None);
}

#[test]
fn a_backup_that_runs_past_the_next_time_does_not_swallow_it() {
    let (plan, mut log) = (daily(), settled(at(3, 20, 0, WIB)));
    let time = at(4, 20, 0, WIB);
    let due = log.due(&plan, time, WIB).unwrap();
    log.ended(Some(due), Outcome::Done, time + DAY + HOUR);
    let next = log.due(&plan, time + DAY + HOUR, WIB).unwrap();
    assert_eq!(next.time, time + DAY);
}

#[test]
fn another_time_zone_moves_the_time_but_repeats_nothing() {
    let (plan, mut log) = (daily(), settled(at(3, 20, 0, WIB)));
    let time = at(4, 20, 0, WIB);
    assert_eq!(run(&mut log, &plan, time, WIB), Some(time));
    // East: today's time there had already passed before that backup.
    assert_eq!(run(&mut log, &plan, time + 2 * HOUR, WIT), None);
    let there = at(5, 20, 0, WIT);
    assert_eq!(plan.next(time + 2 * HOUR, WIT), Some(there));
    assert_eq!(run(&mut log, &plan, there, WIT), Some(there));
    // West: the time by that clock is still to come.
    let west = at(5, 20, 0, UTC);
    assert_eq!(run(&mut log, &plan, west - 1, UTC), None);
    assert_eq!(run(&mut log, &plan, west, UTC), Some(west));
}

#[test]
fn a_clock_that_changes_with_the_season_gives_one_backup_a_day() {
    // 02.30 does not exist on 28 March and comes twice on 31 October.
    let plan = BackupPlan {
        hour: 2,
        minute: 30,
        ..daily()
    };
    for (which, day) in [(3, 28), (10, 31)] {
        let start = month(which, day - 1, 12, 0, EUROPE);
        let mut log = settled(start);
        let mut ran = 0;
        for quarter in 0..4 * 24 * 3 {
            ran += usize::from(run(&mut log, &plan, start + quarter * 900, EUROPE).is_some());
        }
        assert_eq!(ran, 3, "month {which}");
    }
}

#[test]
fn a_clock_that_was_wrong_does_not_stop_backups() {
    let (plan, mut log) = (daily(), settled(at(3, 20, 0, WIB)));
    // Years ahead, and then set right.
    let wrong = at(4, 21, 0, WIB) + 4000 * DAY;
    assert!(run(&mut log, &plan, wrong, WIB).is_some());
    let right = at(5, 21, 0, WIB);
    assert_eq!(run(&mut log, &plan, right, WIB), Some(at(5, 20, 0, WIB)));
    assert_eq!(run(&mut log, &plan, right + 60, WIB), None);
    // Back to the start of time: at most once per day it shows.
    assert!(run(&mut log, &plan, 9 * DAY, WIB).is_some());
    assert_eq!(run(&mut log, &plan, 9 * DAY + 60, WIB), None);
}

#[test]
fn a_failure_is_tried_again_later_and_forgotten_after_a_success() {
    let (plan, mut log) = (daily(), settled(at(3, 20, 0, WIB)));
    let time = at(4, 20, 0, WIB);
    let due = log.due(&plan, time, WIB).unwrap();
    log.ended(Some(due), Outcome::Failed("x".into()), time + 600);
    assert_eq!(log.trouble.as_ref().unwrap().at, time + 600);
    assert_eq!(log.last_ok, None);
    assert_eq!(log.due(&plan, time + 1800, WIB), None);
    // The next run of the Windows task, an hour after this one started.
    assert!(log.due(&plan, time + HOUR, WIB).is_some());
    // Signing in again or choosing a folder is reason enough.
    let mut sooner = log.clone();
    sooner.try_again();
    assert!(sooner.due(&plan, time + 1800, WIB).is_some());

    assert_eq!(run(&mut log, &plan, time + HOUR, WIB), Some(time));
    assert_eq!(log.trouble, None);
}

#[test]
fn chapters_that_keep_failing_do_not_start_backups_all_day() {
    let (plan, mut log) = (daily(), settled(at(3, 20, 0, WIB)));
    let time = at(4, 20, 0, WIB);
    let mut tries = 0;
    for hour in 0..24 {
        let now = time + hour * HOUR;
        if let Some(due) = log.due(&plan, now, WIB) {
            tries += 1;
            log.ended(Some(due), Outcome::Partly("x".into()), now);
        }
    }
    assert_eq!(tries, usize::from(TRIES));
    assert!(log.trouble.is_some() && log.last_ok.is_none());
    assert!(log.due(&plan, time + DAY, WIB).is_some());
}

#[test]
fn stopping_skips_this_time_and_closing_does_not() {
    let (plan, before) = (daily(), settled(at(3, 20, 0, WIB)));
    let time = at(4, 20, 0, WIB);
    let due = before.due(&plan, time, WIB);
    let mut log = before.clone();
    log.ended(due, Outcome::Stopped, time);
    assert_eq!(log.due(&plan, time + HOUR, WIB), None);
    let mut log = before.clone();
    log.ended(due, Outcome::Interrupted, time);
    assert_eq!(log, before);
}

#[test]
fn a_backup_by_hand_says_nothing_about_the_plan() {
    let (plan, mut log) = (daily(), settled(at(3, 20, 0, WIB)));
    let now = at(4, 20, 0, WIB);
    for outcome in [Outcome::Failed("x".into()), Outcome::Partly("x".into())] {
        log.ended(None, outcome, now);
        assert_eq!(log, settled(at(3, 20, 0, WIB)));
    }
    log.ended(None, Outcome::Done, now);
    assert_eq!(log.last_ok, Some(now));
    assert!(log.due(&plan, now, WIB).is_some());
}

fn key(site: SiteId) -> MangaKey {
    MangaKey {
        site,
        id: "a".into(),
    }
}

#[test]
fn a_new_time_starts_with_the_next_one() {
    let (old, mut logs) = (BackupPlan::default(), Logs::default());
    let now = at(4, 21, 0, WIB);
    logs.site(1).last_ok = Some(now);
    logs.plan_changed(&old, &daily(), now);
    // Whether the site was backed up before or not.
    for site in [0, 1] {
        assert_eq!(logs.due(site, &daily(), now, WIB), None);
        assert!(logs.due(site, &daily(), now + DAY, WIB).is_some());
    }
    // Only the mangas or the days to keep: what was due still is.
    let other = BackupPlan {
        mangas: Some(vec![key(0)]),
        keep_days: None,
        ..daily()
    };
    logs.plan_changed(&daily(), &other, now + DAY);
    assert!(logs.due(0, &other, now + DAY, WIB).is_some());
    assert_eq!(logs.due(1, &other, now + DAY, WIB), None, "none of its own");
    assert_eq!(other.mangas_of(0), Some(vec!["a".to_string()]));
}

#[test]
fn one_site_that_fails_does_not_repeat_the_others() {
    let (plan, mut logs) = (daily(), Logs::default());
    let time = at(4, 20, 0, WIB);
    let due = logs.due(0, &plan, time, WIB);
    logs.site(0).ended(due, Outcome::Done, time);
    logs.site(1).ended(due, Outcome::Failed("x".into()), time);
    assert_eq!(logs.due(0, &plan, time + HOUR, WIB), None);
    assert!(logs.due(1, &plan, time + HOUR, WIB).is_some());
}

#[test]
fn pages_that_stay_gone_are_a_failure_only_once() {
    let missed = |known, chapter: &str| Missed {
        chapters: vec![Miss {
            chapter: chapter.into(),
            name: "A chapter 1".into(),
            message: "x".into(),
            lacks_page: Some((format!("{chapter}@v1"), "p".into())),
            known,
        }],
        tried: [chapter.to_string()].into(),
    };
    let news = outcome(&Ok(()), &missed(false, "a"));
    assert!(matches!(news, Outcome::Partly(_)));
    assert_eq!(outcome(&Ok(()), &missed(true, "a")), Outcome::Done);

    let due = Some(Due {
        time: 5,
        started: 5,
    });
    let mut log = Log::default();
    log.went_through(due, &missed(false, "a"));
    // By hand, of another manga.
    log.went_through(None, &missed(false, "b"));
    assert_eq!(log.lacking.len(), 2);
    let whole = Missed {
        chapters: Vec::new(),
        tried: ["a".to_string()].into(),
    };
    log.went_through(None, &whole);
    assert!(log.lacking.keys().eq(["b@v1"]));
    log.went_through(due, &Missed::default());
    assert!(log.lacking.is_empty());
}

#[test]
fn what_is_kept_on_disk_comes_back_and_damage_deletes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let store = LibraryStore::open(dir.path()).unwrap();
    assert_eq!(store.backup_plan().unwrap(), BackupPlan::default());
    let plan = BackupPlan {
        every: Every::Week(6),
        hour: 3,
        minute: 15,
        mangas: Some(vec![MangaKey {
            site: 0,
            id: "a".into(),
        }]),
        mine: false,
        keep_days: None,
    };
    store.set_backup_plan(&plan).unwrap();
    assert_eq!(store.backup_plan().unwrap(), plan);
    let mut log = Logs::default();
    *log.site(3) = settled(5);
    store.set_backup_log(&log).unwrap();
    assert_eq!(store.backup_log().unwrap(), log);

    for damaged in ["", "{", r#"{"keep_days":0}"#, r#"{"every":{"Week":9}}"#] {
        store.set_setting(PLAN, damaged).unwrap();
        let plan = store.backup_plan().unwrap();
        assert_eq!((plan.every, plan.keep_days), (Every::Never, None));
    }
}

#[test]
fn plans_of_older_versions_keep_their_meaning() {
    let old = r#"{"every":"Day","hour":20,"minute":0,"mangas":null,"keep_days":30}"#;
    let plan: BackupPlan = serde_json::from_str(old).unwrap();
    assert_eq!((plan.mine, plan.scope()), (false, BackupScope::All));
    let chosen = old.replace("null", r#"[{"site":1,"id":"a"}]"#);
    let plan: BackupPlan = serde_json::from_str(&chosen).unwrap();
    assert_eq!(plan.scope(), BackupScope::Chosen);
    assert!(plan.wants(1) && !plan.wants(0));
}

#[test]
fn only_komikdex_has_groups_of_ones_own() {
    let plan = BackupPlan {
        mine: true,
        ..daily()
    };
    assert_eq!(plan.scope(), BackupScope::Mine);
    assert!(plan.wants(0) && !plan.wants(1));
    assert_eq!(plan.mangas_of(0), None);
}
