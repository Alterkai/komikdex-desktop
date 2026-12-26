//! Backups that start by themselves: when, and what became of the last ones.
//! Kept as two small JSON texts among the library's settings.

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

use crate::engine::{KOMIKDEX, SiteId};
use crate::error::{Error, Result};
use crate::library::backup::Missed;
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

/// A manga of one site; another may have the same id.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct MangaKey {
    pub site: SiteId,
    pub id: String,
}

/// Which chapters a backup is of.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum BackupScope {
    /// Those of the groups the account is a member of.
    Mine,
    /// All it can reach.
    All,
    /// Mangas the person ticked.
    #[default]
    Chosen,
}

impl BackupScope {
    /// As the website names it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Mine => "GROUPS",
            Self::All => "ALL",
            Self::Chosen => "CHOSEN",
        }
    }
}

/// When backups start by themselves, for all sites at once, and how long old versions stay after any.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BackupPlan {
    pub every: Every,
    /// By the clock on the wall.
    pub hour: u8,
    pub minute: u8,
    /// `None` is all of them, also those and the sites that come later.
    pub mangas: Option<Vec<MangaKey>>,
    /// Only chapters of the groups the account is a member of; `mangas` is
    /// `None` then. Plans of older versions have no such field.
    pub mine: bool,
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
            mine: false,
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

    pub fn scope(&self) -> BackupScope {
        match (self.mine, &self.mangas) {
            (true, _) => BackupScope::Mine,
            (false, None) => BackupScope::All,
            (false, Some(_)) => BackupScope::Chosen,
        }
    }

    pub fn wants(&self, site: SiteId) -> bool {
        // Only KomikDex has groups.
        if self.mine {
            return site == KOMIKDEX;
        }
        let mangas = self.mangas.as_ref();
        mangas.is_none_or(|mangas| mangas.iter().any(|manga| manga.site == site))
    }

    pub(crate) fn mangas_of(&self, site: SiteId) -> Option<Vec<String>> {
        let of = |manga: &&MangaKey| manga.site == site;
        let mangas = self
            .mangas
            .as_ref()
            .filter(|_| !self.mine)?
            .iter()
            .filter(of);
        Some(mangas.map(|manga| manga.id.clone()).collect())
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
    pub next: Option<i64>,
    /// Those that are backed up, in the order of the sites.
    pub sites: Vec<SiteBackup>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SiteBackup {
    pub site: SiteId,
    pub name: String,
    /// When a backup last saved everything it was asked to, also by hand.
    pub last_ok: Option<i64>,
    /// Gone after the next backup that succeeds.
    pub trouble: Option<BackupTrouble>,
    /// Chapters that cannot be complete, as the website lacks some pages.
    pub lacking: usize,
    /// The session ended, so nothing is saved until the person signs in again.
    pub signed_out: bool,
}

/// What became of the backups of every site.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Logs {
    /// When the times of the plan were chosen; earlier ones do not count.
    since: Option<i64>,
    pub sites: BTreeMap<SiteId, Log>,
}

impl Logs {
    pub fn site(&mut self, site: SiteId) -> &mut Log {
        self.sites.entry(site).or_default()
    }

    /// The time of the plan that a site has to be backed up for now.
    pub fn due(&self, site: SiteId, plan: &BackupPlan, now: i64, zone: Zone) -> Option<Due> {
        let new = Log::default();
        let log = self.sites.get(&site).unwrap_or(&new);
        let due = log.due(plan, now, zone).filter(|_| plan.wants(site))?;
        // What lies ahead was written while the clock was wrong.
        let since = self.since.filter(|since| *since <= now);
        since.is_none_or(|since| due.time > since).then_some(due)
    }

    /// Times that came before the plan was made are not caught up on.
    pub fn plan_changed(&mut self, old: &BackupPlan, new: &BackupPlan, now: i64) {
        if !old.same_times(new) {
            self.since = Some(now);
            for log in self.sites.values_mut() {
                log.settle(now);
                log.trouble = None;
            }
        }
    }

    /// Something is different, so failed backups may be tried again at once.
    pub fn try_again(&mut self) {
        for log in self.sites.values_mut() {
            log.try_again();
        }
    }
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
    /// See [`crate::library::backup::Miss::lacks_page`].
    pub lacking: HashMap<String, String>,
    /// The person signed out, which is no trouble.
    pub left: bool,
}

/// How the backup of a site ended.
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

    /// The site was backed up before, or should have been.
    pub fn is_used(&self) -> bool {
        !self.left && (self.last_ok.is_some() || self.trouble.is_some())
    }

    pub fn try_again(&mut self) {
        self.tried = None;
    }

    pub fn settle(&mut self, time: i64) {
        self.settled = Some(time);
        self.tried = None;
        self.tries = 0;
    }

    /// Remembers which chapters lack pages, after a backup that went through.
    /// One of a schedule covers all that matter.
    pub fn went_through(&mut self, due: Option<Due>, missed: &Missed) {
        if due.is_some() {
            self.lacking.clear();
        }
        let id = |lacks: &str| lacks.rsplit_once('@').map_or("", |(id, _)| id).to_string();
        self.lacking.retain(|l, _| !missed.tried.contains(&id(l)));
        let lacks = missed.chapters.iter().filter_map(|m| m.lacks_page.clone());
        self.lacking.extend(lacks);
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
/// Pages that were gone the last time already are no news.
pub(crate) fn outcome(result: &Result<()>, missed: &Missed) -> Outcome {
    let mut news = missed.chapters.iter().filter(|miss| !miss.known);
    match (result, news.next()) {
        (Ok(()), None) => Outcome::Done,
        (Ok(()), Some(miss)) => Outcome::Partly(match news.count() {
            0 => format!("{} belum tersimpan. {}", miss.name, miss.message),
            more => format!(
                "{} dan {more} chapter lain belum tersimpan. {}",
                miss.name, miss.message
            ),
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

    pub fn backup_log(&self) -> Result<Logs> {
        let text = self.setting(LOG)?.unwrap_or_default();
        Ok(serde_json::from_str(&text).unwrap_or_default())
    }

    pub fn set_backup_log(&self, log: &Logs) -> Result<()> {
        self.set_setting(LOG, &serde_json::to_string(log).unwrap_or_default())
    }
}

#[cfg(test)]
mod tests;
