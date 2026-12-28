//! The words for dates and times, and the form in which a schedule is filled in.

use komikdex_core::schedule::{self, Gap, Publish, Schedule, WallTime, Zone};

pub const DAYS: [&str; 7] = [
    "Minggu", "Senin", "Selasa", "Rabu", "Kamis", "Jumat", "Sabtu",
];
const MONTHS: [&str; 12] = [
    "Januari",
    "Februari",
    "Maret",
    "April",
    "Mei",
    "Juni",
    "Juli",
    "Agustus",
    "September",
    "Oktober",
    "November",
    "Desember",
];

/// The moment, and how the clock on the wall shows it.
#[derive(Debug, Clone, Copy)]
pub struct Clock {
    pub now: i64,
    pub zone: Zone,
}

impl Default for Clock {
    fn default() -> Self {
        Self {
            now: schedule::now(),
            zone: Zone::default(),
        }
    }
}

fn month(wall: WallTime) -> &'static str {
    MONTHS[usize::from(wall.month) - 1]
}

/// `Sabtu 26 Des 19.00`; no year, as nothing is planned that far ahead.
pub fn words(at: i64, zone: Zone) -> String {
    let wall = zone.to_wall(at);
    format!(
        "{} {} {} {}",
        DAYS[wall.weekday()],
        wall.day,
        &month(wall)[..3],
        time_text(wall)
    )
}

/// `Sabtu 26 Desember 2026, 19.00`
fn full_words(at: i64, zone: Zone) -> String {
    let wall = zone.to_wall(at);
    format!(
        "{} {} {} {}, {}",
        DAYS[wall.weekday()],
        wall.day,
        month(wall),
        wall.year,
        time_text(wall)
    )
}

/// `31 Jan`
pub fn short_day(wall: WallTime) -> String {
    format!("{} {}", wall.day, &month(wall)[..3])
}

/// The end of the day that is written there.
pub fn day_after(text: &str, clock: Clock) -> Option<i64> {
    let day = parse_date(text, clock.zone.to_wall(clock.now))?;
    Some(clock.zone.to_unix(day.plus_days(1)))
}

pub fn date_text(wall: WallTime) -> String {
    format!("{:02}/{:02}/{}", wall.day, wall.month, wall.year)
}

pub fn time_text(wall: WallTime) -> String {
    format!("{:02}.{:02}", wall.hour, wall.minute)
}

/// Midnight of `26/12/2026`, `26-12`, `26 des 2026` and the like. Without a year
/// it is the next such day.
fn parse_date(text: &str, today: WallTime) -> Option<WallTime> {
    let parts: Vec<&str> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect();
    let (day, name, year) = match parts[..] {
        [day, month] => (day, month, None),
        [day, month, year] => (day, month, Some(year)),
        _ => return None,
    };
    let day = day.parse().ok()?;
    let month = name.parse().ok().or_else(|| {
        let name = name.to_lowercase();
        let is_it = |full: &&str| name.len() >= 3 && full.to_lowercase().starts_with(&name);
        MONTHS.iter().position(is_it).map(|at| at as u8 + 1)
    })?;
    let midnight = |year| WallTime::new(year, month, day, 0, 0);
    match year {
        Some(year) => {
            let short = year.len() == 2;
            let year: i32 = year.parse().ok()?;
            midnight(if short { 2000 + year } else { year })
        }
        // 29 February may be up to eight years away; nobody plans that here.
        None => midnight(today.year)
            .filter(|&date| (date.month, date.day) >= (today.month, today.day))
            .or_else(|| midnight(today.year + 1)),
    }
}

/// `19.00`, `19:00`, `1900` or `19`.
pub fn parse_time(text: &str) -> Option<(u8, u8)> {
    let text = text.trim();
    let (hour, minute) = match text.split_once(['.', ':']) {
        Some((hour, minute)) if minute.len() == 2 => (hour, minute),
        Some(_) => return None,
        None if text.is_ascii() && text.len() > 2 => text.split_at(text.len() - 2),
        None => (text, "0"),
    };
    let (hour, minute) = (hour.parse().ok()?, minute.parse().ok()?);
    (hour < 24 && minute < 60).then_some((hour, minute))
}

/// What the dialog holds, as typed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Form {
    pub date: String,
    pub time: String,
    /// Position in "sekaligus, jam, hari, minggu".
    pub gap: i32,
    pub every: String,
}

const TOGETHER: i32 = 0;
const HOURS: i32 = 1;
const DAILY: i32 = 2;
const WEEKLY: i32 = 3;

impl Form {
    pub fn new(schedule: Schedule) -> Self {
        let (gap, every) = match schedule.gap {
            Gap::Together => (TOGETHER, 1),
            Gap::Hours(hours) => (HOURS, hours),
            Gap::Days(7) => (WEEKLY, 1),
            Gap::Days(days) => (DAILY, days),
        };
        Self {
            date: date_text(schedule.first),
            time: time_text(schedule.first),
            gap,
            every: every.to_string(),
        }
    }

    /// Tomorrow evening, a chapter a day.
    pub fn suggested(clock: Clock) -> Self {
        let tomorrow = clock.zone.to_wall(clock.now).plus_days(1);
        Self::new(Schedule {
            first: WallTime {
                hour: 19,
                minute: 0,
                ..tomorrow
            },
            gap: Gap::Days(1),
        })
    }

    /// For one chapter, at the time it has now.
    pub fn at(at: i64, zone: Zone) -> Self {
        Self::new(Schedule {
            first: zone.to_wall(at),
            gap: Gap::Together,
        })
    }

    /// Some days later or earlier; from today when the date makes no sense.
    pub fn step(&mut self, days: i64, clock: Clock) {
        let today = clock.zone.to_wall(clock.now);
        let date = match parse_date(&self.date, today) {
            Some(date) => date.plus_days(days),
            None => today,
        };
        self.date = date_text(date);
    }

    pub fn schedule(&self, clock: Clock) -> Result<Schedule, &'static str> {
        let today = clock.zone.to_wall(clock.now);
        let date =
            parse_date(&self.date, today).ok_or("Tanggalnya belum benar. Contoh: 26/12/2026.")?;
        let (hour, minute) = parse_time(&self.time).ok_or("Jamnya belum benar. Contoh: 19.00.")?;
        let every = |most: u16, error| {
            let number = self.every.trim().parse().ok();
            number.filter(|n| (1..=most).contains(n)).ok_or(error)
        };
        Ok(Schedule {
            first: WallTime {
                hour,
                minute,
                ..date
            },
            gap: match self.gap {
                HOURS => Gap::Hours(every(2160, "Isi jarak jam dengan angka 1 sampai 2160.")?),
                DAILY => Gap::Days(every(90, "Isi jarak hari dengan angka 1 sampai 90.")?),
                WEEKLY => Gap::Days(7),
                _ => Gap::Together,
            },
        })
    }
}

/// What the dialog says about its form.
#[derive(Debug, Default, PartialEq)]
pub struct Reading {
    /// The first moment in full; empty while it cannot be read.
    pub first: String,
    pub zone: String,
    pub note: String,
    pub warning: bool,
    /// It can be kept.
    pub ready: bool,
}

/// `numbers` are those of the chapters that take a place in the schedule, in order.
pub fn read(form: &Form, clock: Clock, numbers: &[&str]) -> Reading {
    let mut reading = Reading {
        zone: clock.zone.label(clock.now),
        ..Default::default()
    };
    let stop = |reading: Reading, note: &str| Reading {
        note: note.into(),
        warning: true,
        ..reading
    };
    let schedule = match form.schedule(clock) {
        Ok(schedule) => schedule,
        Err(error) => return stop(reading, error),
    };
    let first = schedule.at(0, clock.zone);
    let limit = clock.now + schedule::MAX_AHEAD;
    reading.first = full_words(first, clock.zone);
    // It may differ then, as in summer.
    reading.zone = clock.zone.label(first);
    if first <= clock.now {
        return stop(reading, "Waktu itu sudah lewat. Pilih yang lebih nanti.");
    }
    if first > limit {
        return stop(reading, "Paling jauh 90 hari dari sekarang.");
    }
    reading.ready = true;
    let far = (0..numbers.len())
        .filter(|&nth| schedule.at(nth, clock.zone) > limit)
        .count();
    if far > 0 {
        let note = format!(
            "{far} chapter terakhir jadi lebih dari 90 hari lagi, jadi belum bisa diunggah. Rapatkan jaraknya, atau ubah waktunya satu-satu."
        );
        return stop(reading, &note);
    }
    if Publish::At(first).due(clock.now) == Publish::Now {
        return stop(
            reading,
            "Kurang dari 5 menit lagi, jadi langsung tayang begitu selesai diunggah.",
        );
    }
    if let [_, .., last] = numbers {
        let at = words(schedule.at(numbers.len() - 1, clock.zone), clock.zone);
        reading.note = format!("Urut dari nomor terkecil. Chapter {last} terbit terakhir, {at}.");
    }
    reading
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIB: Zone = Zone(|_| 7 * 3600);

    /// Thursday 24 December 2026, 10.00.
    fn clock() -> Clock {
        let now = WIB.to_unix(WallTime::new(2026, 12, 24, 10, 0).unwrap());
        Clock { now, zone: WIB }
    }

    fn form(date: &str, time: &str) -> Form {
        Form {
            date: date.into(),
            time: time.into(),
            gap: DAILY,
            every: "1".into(),
        }
    }

    #[test]
    fn dates_are_read_the_way_people_write_them() {
        let today = WIB.to_wall(clock().now);
        let read = |text| parse_date(text, today).map(date_text);
        for text in [
            "26/12/2026",
            "26-12-26",
            " 26.12.2026 ",
            "26 des",
            "26 Desember 2026",
        ] {
            assert_eq!(read(text).as_deref(), Some("26/12/2026"), "{text}");
        }
        // The next one, which is today at the earliest.
        assert_eq!(read("24/12").as_deref(), Some("24/12/2026"));
        assert_eq!(read("5 mei").as_deref(), Some("05/05/2027"));
        for text in [
            "",
            "26",
            "31/2/2027",
            "26/13/2026",
            "x/12/2026",
            "26 de 2026",
            "1/2/3/4",
        ] {
            assert_eq!(read(text), None, "{text}");
        }
    }

    #[test]
    fn times_are_read_the_way_people_write_them() {
        for text in ["19.05", "19:05", " 1905 "] {
            assert_eq!(parse_time(text), Some((19, 5)), "{text}");
        }
        assert_eq!(parse_time("7"), Some((7, 0)));
        assert_eq!(parse_time("730"), Some((7, 30)));
        for text in [
            "", "24.00", "19.60", "19.5", "jam 7", "-1", "é9", "19.00.00",
        ] {
            assert_eq!(parse_time(text), None, "{text}");
        }
    }

    #[test]
    fn a_form_gives_back_the_schedule_it_was_made_from() {
        let first = WallTime::new(2027, 1, 2, 7, 5).unwrap();
        for gap in [Gap::Together, Gap::Hours(6), Gap::Days(3), Gap::Days(7)] {
            let schedule = Schedule { first, gap };
            assert_eq!(Form::new(schedule).schedule(clock()), Ok(schedule));
        }
    }

    #[test]
    fn stepping_a_day_crosses_the_year() {
        let mut form = form("31/12/2026", "19.00");
        form.step(1, clock());
        assert_eq!(form.date, "01/01/2027");
        form.step(-2, clock());
        assert_eq!(form.date, "30/12/2026");
        form.date = "besok".into();
        form.step(1, clock());
        assert_eq!(form.date, "24/12/2026");
    }

    #[test]
    fn the_dialog_reads_the_schedule_back() {
        let form = Form::suggested(clock());
        let reading = read(&form, clock(), &["1", "2", "2.5"]);
        assert_eq!(reading.first, "Jumat 25 Desember 2026, 19.00");
        assert!(reading.zone.ends_with("(UTC+7)"), "{}", reading.zone);
        assert_eq!(
            reading.note,
            "Urut dari nomor terkecil. Chapter 2.5 terbit terakhir, Minggu 27 Des 19.00."
        );
        assert!(reading.ready && !reading.warning);
        assert_eq!(read(&form, clock(), &["1"]).note, "");
    }

    #[test]
    fn what_cannot_be_is_said_before_it_is_kept() {
        let check = |form: Form, ready, words: &str| {
            let reading = read(&form, clock(), &["1", "2"]);
            assert!(reading.warning, "{form:?}");
            assert_eq!(reading.ready, ready, "{form:?}");
            assert!(reading.note.contains(words), "{}", reading.note);
        };
        check(form("besok", "19.00"), false, "Tanggalnya");
        check(form("26/12/2026", "25"), false, "Jamnya");
        check(form("24/12/2026", "10.00"), false, "sudah lewat");
        check(form("24/12/2026", "10.04"), true, "langsung tayang");
        check(form("25/03/2027", "19.00"), false, "Paling jauh");
        // The first fits, the second does not.
        check(form("24/03/2027", "10.00"), true, "1 chapter terakhir");
        let every = |every: &str| Form {
            every: every.into(),
            ..form("26/12/2026", "19.00")
        };
        check(every("0"), false, "1 sampai 90");
        check(every("setiap"), false, "1 sampai 90");
    }
}
