use super::*;

/// Berlin: the clock goes forward on 28 March 2027 at 01:00 UTC, and back on
/// 25 October 2026 and 31 October 2027 at 01:00 UTC.
fn berlin(unix: i64) -> i64 {
    let back = 1_792_890_000;
    let forward = 1_806_195_600;
    let back_again = 1_824_944_400;
    match unix {
        t if t < back => 2 * HOUR,
        t if t < forward => HOUR,
        t if t < back_again => 2 * HOUR,
        _ => HOUR,
    }
}

const BERLIN: Zone = Zone(berlin);
const JAKARTA: Zone = Zone(|_| 7 * HOUR);

fn wall(text: &str) -> WallTime {
    let mut parts = text
        .split(['-', ' ', '.'])
        .map(|p| p.parse::<i32>().unwrap());
    let mut next = || parts.next().unwrap();
    let (year, month, day, hour, minute) = (next(), next(), next(), next(), next());
    WallTime::new(year, month as u8, day as u8, hour as u8, minute as u8).unwrap()
}

fn schedule(first: &str, gap: Gap) -> Schedule {
    Schedule {
        first: wall(first),
        gap,
    }
}

fn shown(schedule: Schedule, count: usize, zone: Zone) -> Vec<WallTime> {
    (0..count)
        .map(|nth| zone.to_wall(schedule.at(nth, zone)))
        .collect()
}

#[test]
fn the_changes_of_the_pretend_zone_are_where_they_should_be() {
    assert_eq!(iso(1_792_890_000), "2026-10-25T01:00:00Z");
    assert_eq!(iso(1_806_195_600), "2027-03-28T01:00:00Z");
    assert_eq!(iso(1_824_944_400), "2027-10-31T01:00:00Z");
}

#[test]
fn every_day_keeps_the_time_of_day_when_the_clock_changes() {
    for (first, last) in [
        ("2027-03-26 19.00", "2027-03-30 19.00"),
        ("2026-10-23 19.00", "2026-10-27 19.00"),
    ] {
        let daily = schedule(first, Gap::Days(1));
        let times = shown(daily, 5, BERLIN);
        assert!(times.iter().all(|t| (t.hour, t.minute) == (19, 0)));
        assert_eq!(times[4], wall(last));
        // One of those days was 23 or 25 hours long.
        assert_eq!(
            (daily.at(4, BERLIN) - daily.at(0, BERLIN) - 4 * DAY).abs(),
            HOUR
        );
    }
}

#[test]
fn hours_are_real_hours() {
    let times = shown(schedule("2027-03-27 23.00", Gap::Hours(2)), 4, BERLIN);
    assert_eq!(
        times,
        [
            "2027-03-27 23.00",
            "2027-03-28 01.00",
            "2027-03-28 04.00",
            "2027-03-28 06.00"
        ]
        .map(wall)
    );
}

#[test]
fn a_skipped_time_moves_and_only_on_that_day() {
    let times = shown(schedule("2027-03-27 02.30", Gap::Days(1)), 3, BERLIN);
    assert_eq!(
        times,
        ["2027-03-27 02.30", "2027-03-28 03.30", "2027-03-29 02.30"].map(wall)
    );
}

#[test]
fn a_time_that_comes_twice_is_the_first_one() {
    let at = BERLIN.to_unix(wall("2026-10-25 02.30"));
    assert_eq!(iso(at), "2026-10-25T00:30:00Z");
    assert_eq!(BERLIN.to_wall(at), wall("2026-10-25 02.30"));
    assert_eq!(BERLIN.to_wall(at + HOUR), wall("2026-10-25 02.30"));
}

#[test]
fn days_run_over_the_end_of_a_month_and_a_year() {
    let times = shown(schedule("2026-12-30 07.15", Gap::Days(1)), 3, JAKARTA);
    assert_eq!(
        times,
        ["2026-12-30 07.15", "2026-12-31 07.15", "2027-01-01 07.15"].map(wall)
    );
    let weekly = shown(schedule("2028-02-22 07.15", Gap::Days(7)), 3, JAKARTA);
    assert_eq!(weekly[1], wall("2028-02-29 07.15"));
    assert_eq!(weekly[2], wall("2028-03-07 07.15"));
    assert_eq!(iso(JAKARTA.to_unix(times[2])), "2027-01-01T00:15:00Z");
}

#[test]
fn together_means_the_same_moment() {
    let times = shown(schedule("2027-01-31 19.00", Gap::Together), 3, JAKARTA);
    assert_eq!(times, [wall("2027-01-31 19.00"); 3]);
}

#[test]
fn what_is_left_of_a_schedule_goes_on_where_it_was() {
    for gap in [Gap::Together, Gap::Hours(5), Gap::Days(1), Gap::Days(7)] {
        let whole = schedule("2027-03-26 19.00", gap);
        let rest = whole.after(3, BERLIN);
        for nth in 0..4 {
            assert_eq!(rest.at(nth, BERLIN), whole.at(nth + 3, BERLIN), "{gap:?}");
        }
    }
}

#[test]
fn impossible_dates_are_refused() {
    for (year, month, day, hour, minute) in [
        (2027, 2, 29, 1, 0),
        (2027, 4, 31, 1, 0),
        (2027, 13, 1, 1, 0),
        (2027, 0, 1, 1, 0),
        (2027, 1, 0, 1, 0),
        (2027, 1, 1, 24, 0),
        (2027, 1, 1, 1, 60),
    ] {
        assert_eq!(WallTime::new(year, month, day, hour, minute), None);
    }
    assert!(WallTime::new(2028, 2, 29, 23, 59).is_some());
    assert_eq!(wall("2026-12-25 00.00").weekday(), 5);
    assert_eq!(wall("2026-12-27 00.00").weekday(), 0);
}

#[test]
fn a_time_too_close_or_past_is_published_at_once() {
    let now = 1_800_000_000;
    for (at, wanted) in [
        (now - 10, Publish::Now),
        (now + MIN_AHEAD, Publish::Now),
        (
            now + MIN_AHEAD + MARGIN,
            Publish::At(now + MIN_AHEAD + MARGIN),
        ),
    ] {
        assert_eq!(Publish::At(at).due(now), wanted);
    }
    assert_eq!(Publish::Draft.due(now), Publish::Draft);
}

#[test]
fn the_computers_own_zone_is_usable() {
    let zone = Zone::default();
    let at = now() / 60 * 60;
    assert!((zone.0)(at).abs() <= 14 * HOUR);
    // Unless the clock goes back within this very hour.
    let back = zone.to_unix(zone.to_wall(at));
    assert!((back - at).abs() <= HOUR, "{back} {at}");
    assert!(zone.label(at).contains("UTC"));
}
