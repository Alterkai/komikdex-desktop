//! Backups that start by themselves: when, and what became of the last ones.
//! Kept as two small JSON texts among the library's settings.

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::library::store::LibraryStore;
use crate::library::{self, is_disk_full};
use crate::schedule::{WallTime, Zone};

const PLAN: &str = "backup_plan";
const LOG: &str = "backup_log";

/// After a failure the next try waits this long. A little less than the hour
/// between two runs of the Windows task, so that each of them is a try.
const RETRY: i64 = 50 * 60;
/// Tries for chapters that keep failing; after these the next time is awaited.
const TRIES: u8 = 3;
/// More days than any [`Every`] has between two times.
const DAYS: i64 = 8;

pub const DEFAULT_KEEP_DAYS: u32 = 30;
pub const MAX_KEEP_DAYS: u32 = 3650;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Every {
    #[default]
    Never,
    Day,
    /// 0 is Sunday.
    Week(u8),
}

/// When backups start by themselves, and how long old versions stay after any.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BackupPlan {
    pub every: Every,
    /// By the clock on the wall.
    pub hour: u8,
    pub minute: u8,
    /// Manga ids; `None` is all of them, also those that come later.
    pub mangas: Option<Vec<String>>,
    /// `None` is for good.
    pub keep_days: Option<u32>,
}

impl Default for BackupPlan {
    fn default() -> Self {
        Self {
            every: Every::Never,
            hour: 20,
            minute: 0,
            mangas: None,
            keep_days: Some(DEFAULT_KEEP_DAYS),
        }
    }
}

impl BackupPlan {
    pub fn is_valid(&self) -> bool {
        let day = !matches!(self.every, Every::Week(7..));
        let keep = self.keep_days;
        day && self.hour < 24
            && self.minute < 60
            && keep.is_none_or(|days| (1..=MAX_KEEP_DAYS).contains(&days))
    }

    /// The time on the day of `wall`, if that is one of its days.
    fn on(&self, wall: WallTime) -> Option<WallTime> {
        let its_day = match self.every {
            Every::Never => false,
            Every::Day => true,
            Every::Week(day) => wall.weekday() == usize::from(day),
        };
        its_day.then_some(WallTime {
            hour: self.hour,
            minute: self.minute,
            ..wall
        })
    }

    /// The newest time that has come.
    pub(crate) fn last(&self, now: i64, zone: Zone) -> Option<i64> {
        let today = zone.to_wall(now);
        (0..=DAYS)
            .filter_map(|back| self.on(today.plus_days(-back)))
            .map(|wall| zone.to_unix(wall))
            .find(|at| *at <= now)
    }

    /// The first time that is still to come.
    pub fn next(&self, now: i64, zone: Zone) -> Option<i64> {
        let today = zone.to_wall(now);
        (0..=DAYS)
            .filter_map(|ahead| self.on(today.plus_days(ahead)))
            .map(|wall| zone.to_unix(wall))
            .find(|at| *at > now)
    }

    fn same_times(&self, other: &Self) -> bool {
        (self.every, self.hour, self.minute) == (other.every, other.hour, other.minute)
    }
}

/// A backup that started by itself and failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupTrouble {
    /// Unix seconds.
    pub at: i64,
    /// With what to do about it.
    pub message: String,
}

/// What the window shows of all this.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AutoBackup {
    pub plan: BackupPlan,
    /// When a backup last saved everything it was asked to, also by hand.
    pub last_ok: Option<i64>,
    pub next: Option<i64>,
    /// Gone after the next backup that succeeds.
    pub trouble: Option<BackupTrouble>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Log {
    /// The newest time of the plan that needs nothing more.
    settled: Option<i64>,
    /// When the last try that failed started.
    tried: Option<i64>,
    tries: u8,
    pub last_ok: Option<i64>,
    pub trouble: Option<BackupTrouble>,
}

/// How a backup ended.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Outcome {
    Done,
    /// It went through, but not every chapter was saved.
    Partly(String),
    Failed(String),
    /// By the person, who does not want it to start again at once.
    Stopped,
    /// Something else goes first, such as closing the app.
    Interrupted,
}

/// A time of the plan that a backup is for, and when that backup started.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Due {
    pub time: i64,
    pub started: i64,
}

impl Log {
    /// The time of the plan that a backup has to start for now. Only the newest
    /// one counts, however many were missed.
    pub fn due(&self, plan: &BackupPlan, now: i64, zone: Zone) -> Option<Due> {
        let time = plan.last(now, zone)?;
        // What lies ahead was written while the clock was wrong.
        let known = |at: Option<i64>| at.filter(|at| *at <= now);
        let settled = known(self.settled).is_some_and(|settled| settled >= time);
        let waits = known(self.tried).is_some_and(|at| at >= time && now - at < RETRY);
        (!settled && !waits).then_some(Due { time, started: now })
    }

    /// Times that came before the plan was made are not caught up on.
    pub fn plan_changed(&mut self, old: &BackupPlan, new: &BackupPlan, now: i64) {
        if !old.same_times(new) {
            self.settle(now);
            self.trouble = None;
        }
    }

    /// Something is different, so a failed backup may be tried again at once.
    pub fn try_again(&mut self) {
        self.tried = None;
    }

    fn settle(&mut self, time: i64) {
        self.settled = Some(time);
        self.tried = None;
        self.tries = 0;
    }

    /// `due` is what the backup started for, unless a person started it.
    pub fn ended(&mut self, due: Option<Due>, outcome: Outcome, now: i64) {
        if outcome == Outcome::Done {
            self.last_ok = Some(now);
            self.trouble = None;
        }
        let Some(due) = due else { return };
        match outcome {
            Outcome::Done | Outcome::Stopped => self.settle(due.time),
            Outcome::Interrupted => {}
            Outcome::Partly(message) => {
                self.trouble = Some(BackupTrouble { at: now, message });
                self.tried = Some(due.started);
                self.tries += 1;
                if self.tries >= TRIES {
                    self.settle(due.time);
                }
            }
            Outcome::Failed(message) => {
                self.trouble = Some(BackupTrouble { at: now, message });
                self.tried = Some(due.started);
            }
        }
    }
}

/// The outcome of a backup that ran to its end or failed, but was not stopped.
pub(crate) fn outcome(result: &Result<()>, failures: &[(String, String)]) -> Outcome {
    match (result, failures) {
        (Ok(()), []) => Outcome::Done,
        (Ok(()), [(chapter, message), more @ ..]) => Outcome::Partly(match more.len() {
            0 => format!("{chapter} belum tersimpan. {message}"),
            more => format!("{chapter} dan {more} chapter lain belum tersimpan. {message}"),
        }),
        (Err(Error::Cancelled), _) => Outcome::Interrupted,
        (Err(error), _) => Outcome::Failed(message(error)),
    }
}

/// For someone who reads it later, when nothing needs to be started by hand.
fn message(error: &Error) -> String {
    match error {
        Error::SignedOut | Error::NotSignedIn => {
            "Kamu perlu masuk lagi. Setelah itu cadangannya dilanjutkan sendiri.".into()
        }
        Error::Network(_) => "Tidak ada internet. Dicoba lagi otomatis.".into(),
        Error::Outdated { .. } => {
            "Versi aplikasi ini sudah tidak didukung. Pasang versi terbaru dulu, ya.".into()
        }
        _ if is_disk_full(error) => {
            "Disk penuh. Kosongkan ruang di drive itu. Setelah itu dicoba lagi otomatis.".into()
        }
        _ => library::job_message(error),
    }
}

impl LibraryStore {
    pub fn backup_plan(&self) -> Result<BackupPlan> {
        let Some(text) = self.setting(PLAN)? else {
            return Ok(BackupPlan::default());
        };
        let plan = serde_json::from_str(&text).ok();
        // Unreadable, so nobody knows what may be deleted.
        Ok(plan.filter(BackupPlan::is_valid).unwrap_or(BackupPlan {
            keep_days: None,
            ..BackupPlan::default()
        }))
    }

    pub fn set_backup_plan(&self, plan: &BackupPlan) -> Result<()> {
        self.set_setting(PLAN, &serde_json::to_string(plan).unwrap_or_default())
    }

    pub fn backup_log(&self) -> Result<Log> {
        let text = self.setting(LOG)?.unwrap_or_default();
        Ok(serde_json::from_str(&text).unwrap_or_default())
    }

    pub fn set_backup_log(&self, log: &Log) -> Result<()> {
        self.set_setting(LOG, &serde_json::to_string(log).unwrap_or_default())
    }
}

#[cfg(test)]
mod tests;
