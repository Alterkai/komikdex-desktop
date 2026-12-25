//! When chapters appear on the website: the plan for a whole series, and the
//! moments that follow from it on this computer's clock.

use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

const MINUTE: i64 = 60;
const HOUR: i64 = 60 * MINUTE;
const DAY: i64 = 24 * HOUR;

/// The website takes a time from this many seconds ahead.
pub const MIN_AHEAD: i64 = 5 * MINUTE;
/// Until this many seconds ahead.
pub const MAX_AHEAD: i64 = 90 * DAY;
/// On top of [`MIN_AHEAD`], for the way to the website and a clock that is a little off.
const MARGIN: i64 = 30;

/// Unix seconds.
pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// What happens to a chapter once its pages are on the website.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Publish {
    #[default]
    Now,
    /// Nobody sees it until it is published on the website.
    Draft,
    /// Unix seconds.
    At(i64),
}

impl Publish {
    /// What to ask of the website at `now`: a time that has passed, or that is
    /// too close to be accepted, becomes "now".
    pub fn due(self, now: i64) -> Self {
        match self {
            Self::At(at) if at < now + MIN_AHEAD + MARGIN => Self::Now,
            other => other,
        }
    }
}

/// The choice for all chapters of a series.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Plan {
    #[default]
    Now,
    Draft,
    Schedule(Schedule),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Schedule {
    /// For the chapter with the lowest number.
    pub first: WallTime,
    pub gap: Gap,
}

/// Between one chapter and the next.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Gap {
    Together,
    /// Real hours, whatever the clock is set to in between.
    Hours(u16),
    /// The same time of day, also after the clock changes.
    Days(u16),
}

impl Schedule {
    /// When the chapter `nth` in order (from 0) appears.
    pub fn at(&self, nth: usize, zone: Zone) -> i64 {
        // Far beyond what the website takes, and nowhere near an overflow.
        let nth = nth.min(100_000) as i64;
        match self.gap {
            Gap::Together => zone.to_unix(self.first),
            Gap::Hours(hours) => zone.to_unix(self.first) + nth * i64::from(hours) * HOUR,
            Gap::Days(days) => zone.to_unix(self.first.plus_days(nth * i64::from(days))),
        }
    }

    /// The same schedule without its first `count` chapters.
    pub fn after(self, count: usize, zone: Zone) -> Self {
        let first = match self.gap {
            Gap::Days(days) => self
                .first
                .plus_days(count.min(100_000) as i64 * i64::from(days)),
            Gap::Together | Gap::Hours(_) => zone.to_wall(self.at(count, zone)),
        };
        Self { first, ..self }
    }
}

/// A date and time as the clock on the wall shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct WallTime {
    pub year: i32,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
}

impl WallTime {
    /// `None` for a date or time that does not exist, such as 30 February.
    pub fn new(year: i32, month: u8, day: u8, hour: u8, minute: u8) -> Option<Self> {
        let real = (1970..=9999).contains(&year)
            && (1..=12).contains(&month)
            && hour < 24
            && minute < 60
            && civil(days_since_epoch(year, month, day)) == (year, month, day);
        real.then_some(Self {
            year,
            month,
            day,
            hour,
            minute,
        })
    }

    pub fn plus_days(self, days: i64) -> Self {
        let (year, month, day) =
            civil(days_since_epoch(self.year, self.month, self.day).saturating_add(days));
        Self {
            year,
            month,
            day,
            ..self
        }
    }

    /// 0 is Sunday.
    pub fn weekday(self) -> usize {
        // The epoch was a Thursday.
        (days_since_epoch(self.year, self.month, self.day) + 4).rem_euclid(7) as usize
    }

    /// Seconds since the epoch, had the clock always shown UTC.
    fn as_utc(self) -> i64 {
        days_since_epoch(self.year, self.month, self.day) * DAY
            + i64::from(self.hour) * HOUR
            + i64::from(self.minute) * MINUTE
    }

    fn from_utc(seconds: i64) -> Self {
        let (year, month, day) = civil(seconds.div_euclid(DAY));
        let rest = seconds.rem_euclid(DAY);
        Self {
            year,
            month,
            day,
            hour: (rest / HOUR) as u8,
            minute: (rest % HOUR / MINUTE) as u8,
        }
    }
}

/// After Howard Hinnant's `days_from_civil`.
pub(crate) fn days_since_epoch(year: i32, month: u8, day: u8) -> i64 {
    let (month, day) = (i64::from(month), i64::from(day));
    let year = i64::from(year) - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let of_era = year - era * 400;
    let of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468
}

/// Year, month and day, after his `civil_from_days`.
fn civil(days: i64) -> (i32, u8, u8) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year as i32, month as u8, day as u8)
}

/// `2026-12-31T23:59:59Z`
pub fn iso(unix: i64) -> String {
    let (year, month, day) = civil(unix.div_euclid(DAY));
    let rest = unix.rem_euclid(DAY);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / HOUR,
        rest % HOUR / MINUTE,
        rest % MINUTE
    )
}

/// How far the clock on the wall is from UTC, as a function of the moment.
/// Tests bring their own; everything else uses that of the computer.
#[derive(Clone, Copy)]
pub struct Zone(pub fn(i64) -> i64);

impl Default for Zone {
    fn default() -> Self {
        Self(system::offset)
    }
}

impl std::fmt::Debug for Zone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Zone")
    }
}

impl Zone {
    pub fn to_wall(self, unix: i64) -> WallTime {
        WallTime::from_utc(unix + (self.0)(unix))
    }

    /// A time that comes twice when the clock goes back is the first of the two;
    /// one that is skipped when it goes forward is as much later as was skipped.
    pub fn to_unix(self, wall: WallTime) -> i64 {
        let shown = wall.as_utc();
        // No zone is a whole day from UTC, so these are on either side of a change.
        let before = (self.0)(shown - DAY);
        let after = (self.0)(shown + DAY);
        for offset in [before, after] {
            if (self.0)(shown - offset) == offset {
                return shown - offset;
            }
        }
        shown - before
    }

    /// Such as "WIB (UTC+7)", at that moment.
    pub fn label(self, unix: i64) -> String {
        let offset = (self.0)(unix);
        let (hours, minutes) = (offset.abs() / HOUR, offset.abs() % HOUR / MINUTE);
        let sign = if offset < 0 { '-' } else { '+' };
        let utc = match minutes {
            0 => format!("UTC{sign}{hours}"),
            _ => format!("UTC{sign}{hours}:{minutes:02}"),
        };
        match system::name(unix) {
            Some(name) => format!("{name} ({utc})"),
            None => utc,
        }
    }
}

#[cfg(windows)]
mod system {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::Globalization::{GEOCLASS_NATION, GetUserGeoID};
    use windows_sys::Win32::System::Time::{
        GetTimeZoneInformation, SystemTimeToTzSpecificLocalTimeEx, TIME_ZONE_INFORMATION,
    };

    use super::{DAY, HOUR, MINUTE, civil, days_since_epoch};

    /// Windows' number for Indonesia.
    const INDONESIA: i32 = 111;

    fn seconds(t: &SYSTEMTIME) -> i64 {
        days_since_epoch(i32::from(t.wYear), t.wMonth as u8, t.wDay as u8) * DAY
            + i64::from(t.wHour) * HOUR
            + i64::from(t.wMinute) * MINUTE
            + i64::from(t.wSecond)
    }

    pub fn offset(unix: i64) -> i64 {
        let (year, month, day) = civil(unix.div_euclid(DAY));
        let rest = unix.rem_euclid(DAY);
        let utc = SYSTEMTIME {
            wYear: year as u16,
            wMonth: u16::from(month),
            wDayOfWeek: 0,
            wDay: u16::from(day),
            wHour: (rest / HOUR) as u16,
            wMinute: (rest % HOUR / MINUTE) as u16,
            wSecond: (rest % MINUTE) as u16,
            wMilliseconds: 0,
        };
        let mut local = utc;
        // SAFETY: both point to valid SYSTEMTIMEs; null stands for the zone in use.
        let known =
            unsafe { SystemTimeToTzSpecificLocalTimeEx(std::ptr::null(), &utc, &mut local) };
        match known {
            0 => 0,
            _ => seconds(&local) - unix,
        }
    }

    pub fn name(unix: i64) -> Option<String> {
        // SAFETY: takes no pointers.
        let indonesia = unsafe { GetUserGeoID(GEOCLASS_NATION) } == INDONESIA;
        match offset(unix) / HOUR {
            7 if indonesia => return Some("WIB".into()),
            8 if indonesia => return Some("WITA".into()),
            9 if indonesia => return Some("WIT".into()),
            _ => {}
        }
        // SAFETY: the struct is plain data.
        let mut info: TIME_ZONE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: `info` is a valid, writable TIME_ZONE_INFORMATION.
        unsafe { GetTimeZoneInformation(&mut info) };
        let end = info.StandardName.iter().position(|&c| c == 0);
        let name = String::from_utf16_lossy(&info.StandardName[..end.unwrap_or(32)]);
        Some(name).filter(|name| !name.trim().is_empty())
    }
}

#[cfg(unix)]
mod system {
    fn local(unix: i64) -> Option<libc::tm> {
        // SAFETY: the struct is plain data, and both pointers are valid.
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        let found = unsafe { libc::localtime_r(&unix, &mut tm) };
        (!found.is_null()).then_some(tm)
    }

    pub fn offset(unix: i64) -> i64 {
        local(unix).map_or(0, |tm| tm.tm_gmtoff)
    }

    pub fn name(unix: i64) -> Option<String> {
        let zone = local(unix)?.tm_zone;
        // SAFETY: when set, it points to a zero-terminated name the C library keeps.
        let name = (!zone.is_null()).then(|| unsafe { std::ffi::CStr::from_ptr(zone) })?;
        Some(name.to_string_lossy().into_owned())
    }
}

#[cfg(test)]
mod tests;
