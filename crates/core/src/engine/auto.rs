//! The actor's side of backups that start by themselves (see
//! [`crate::library::auto`]). Without a window [`crate::background`] does this.

use std::collections::HashMap;
use std::time::Duration;

use crate::engine::actor::{Actor, Msg as ActorMsg};
use crate::engine::library::Msg;
use crate::engine::model::{ItemState, QueueItem};
use crate::engine::sites::Site;
use crate::engine::{Account, AutoBackup, BackupPlan, SiteBackup, SiteId};
use crate::error::{Error, Result};
use crate::library::auto::{Due, Logs, Outcome, outcome};
use crate::library::backup::Missed;
use crate::library::store::LibraryStore;
use crate::schedule;

/// Between two looks at the clock. Short, as the clock may be set and the
/// computer may have slept.
const LOOK: Duration = Duration::from_secs(30);

pub(super) struct Auto {
    plan: BackupPlan,
    logs: Logs,
    /// What the running backup is for, without the sites it is through with.
    running: HashMap<SiteId, Due>,
    /// It started by itself.
    by_itself: bool,
    /// The person stopped it.
    stopped: bool,
}

impl Auto {
    pub fn open(store: &LibraryStore) -> Result<Self> {
        Ok(Self {
            plan: store.backup_plan()?,
            logs: store.backup_log()?,
            running: HashMap::new(),
            by_itself: false,
            stopped: false,
        })
    }

    pub fn keep_days(&self) -> Option<u32> {
        self.plan.keep_days
    }

    pub fn lacking(&self, site: SiteId) -> HashMap<String, String> {
        let log = self.logs.sites.get(&site);
        log.map(|log| log.lacking.clone()).unwrap_or_default()
    }

    pub fn by_itself(&self) -> bool {
        self.by_itself
    }

    pub fn try_again(&mut self) {
        self.logs.try_again();
    }

    pub fn stopped_by_person(&mut self) {
        self.stopped = true;
    }
}

impl Actor {
    pub fn auto_view(&self) -> AutoBackup {
        let auto = &self.library.auto;
        let view = |site: &Site| {
            let log = auto.logs.sites.get(&site.id).cloned().unwrap_or_default();
            let ended = matches!(site.account, Account::SignedOut { .. });
            let shown = match site.signed_in() {
                true => auto.plan.wants(site.id) || log.last_ok.is_some(),
                false => log.is_used(),
            };
            shown.then(|| SiteBackup {
                site: site.id,
                name: site.title().to_string(),
                last_ok: log.last_ok,
                trouble: log.trouble,
                lacking: log.lacking.len(),
                signed_out: ended,
            })
        };
        AutoBackup {
            plan: auto.plan.clone(),
            next: auto.plan.next(schedule::now(), self.zone),
            sites: self.sites.iter().filter_map(view).collect(),
        }
    }

    pub fn look_for_backup_later(&self) {
        self.after(LOOK, ActorMsg::Library(Msg::BackupCheck));
    }

    /// Starts the backup whose time has come, unless something goes first; then
    /// a later look does.
    pub fn start_due_backup(&mut self) {
        let waiting = |q: &QueueItem| matches!(q.state, ItemState::Waiting);
        let uploads = self.running.is_some() || (!self.paused && self.queue.iter().any(waiting));
        if self.stopping || uploads || self.library_busy() {
            return;
        }
        let (auto, now) = (&self.library.auto, schedule::now());
        let ready = self.sites.iter().filter(|site| site.can_copy());
        let due: HashMap<SiteId, Due> = ready
            .filter_map(|site| {
                let due = auto.logs.due(site.id, &auto.plan, now, self.zone)?;
                Some((site.id, due))
            })
            .collect();
        if due.is_empty() {
            return;
        }
        let ids = self.sites.iter().map(|site| site.id);
        let sites = ids.filter(|id| due.contains_key(id));
        let sites = sites.map(|id| (id, auto.plan.mangas_of(id))).collect();
        let (only_mine, uploading) = (auto.plan.mine, self.uploading.subscribe());
        if self.run_backup(sites, only_mine, Some(uploading)) {
            let auto = &mut self.library.auto;
            auto.running = due;
            auto.by_itself = true;
        }
    }

    /// To be told of every backup, whoever starts it.
    pub(super) fn backup_starts(&mut self) {
        let auto = &mut self.library.auto;
        auto.running.clear();
        auto.by_itself = false;
        auto.stopped = false;
    }

    pub fn set_backup_plan(&mut self, plan: BackupPlan) {
        let auto = &mut self.library.auto;
        if !plan.is_valid() || plan == auto.plan {
            return;
        }
        let mut logs = auto.logs.clone();
        logs.plan_changed(&auto.plan, &plan, schedule::now());
        let store = self.library.store();
        let saved = store.set_backup_log(&logs);
        if let Err(error) = saved.and_then(|()| store.set_backup_plan(&plan)) {
            self.notice = Some(error.message());
            return;
        }
        let auto = &mut self.library.auto;
        (auto.plan, auto.logs) = (plan, logs);
    }

    fn save_backup_log(&mut self) {
        let logs = self.library.auto.logs.clone();
        if let Err(error) = self.library.store().set_backup_log(&logs) {
            self.notice = Some(error.message());
        }
    }

    /// A backup is through with this site.
    pub(super) fn site_backed_up(&mut self, id: SiteId, result: &Result<()>, missed: &Missed) {
        let auto = &mut self.library.auto;
        let due = auto.running.remove(&id);
        if !self.sites.iter().any(|site| site.id == id) {
            return;
        }
        let log = auto.logs.site(id);
        if result.is_ok() {
            log.went_through(due, missed);
        }
        log.ended(due, outcome(result, missed), schedule::now());
        self.save_backup_log();
    }

    /// `result` is that of the sites the backup did not get through.
    pub(super) fn backup_ended(&mut self, result: &Result<()>) {
        let auto = &mut self.library.auto;
        let stopped = std::mem::take(&mut auto.stopped);
        let outcome = match result {
            Err(Error::Cancelled) if stopped => Outcome::Stopped,
            // Only a site that is gone is left out of a backup that went on.
            Ok(()) => Outcome::Interrupted,
            result => outcome(result, &Missed::default()),
        };
        for (site, due) in std::mem::take(&mut auto.running) {
            let log = auto.logs.site(site);
            log.ended(Some(due), outcome.clone(), schedule::now());
        }
        self.save_backup_log();
    }

    /// Its first backup is at the next time of the plan.
    pub fn backup_site_added(&mut self, id: SiteId) {
        self.library.auto.logs.site(id).settle(schedule::now());
        self.save_backup_log();
    }

    pub fn backup_site_entered(&mut self, id: SiteId) {
        if let Some(log) = self.library.auto.logs.sites.get_mut(&id) {
            log.left = false;
            log.try_again();
        }
    }

    /// The person signed out.
    pub fn backup_site_left(&mut self, id: SiteId) {
        self.library.auto.logs.site(id).left = true;
        self.save_backup_log();
    }

    /// The copies stay where they are.
    pub fn backup_site_removed(&mut self, id: SiteId) {
        self.library.auto.logs.sites.remove(&id);
        self.save_backup_log();
        let mut plan = self.library.auto.plan.clone();
        if let Some(mangas) = &mut plan.mangas {
            mangas.retain(|manga| manga.site != id);
        }
        self.set_backup_plan(plan);
    }
}
