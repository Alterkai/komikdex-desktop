//! The actor's side of backups that start by themselves (see
//! [`crate::library::auto`]). Without a window [`crate::background`] does this.

use std::time::Duration;

use crate::engine::actor::{Actor, Msg as ActorMsg};
use crate::engine::library::Msg;
use crate::engine::model::{ItemState, QueueItem};
use crate::engine::{AutoBackup, BackupPlan, LibraryFailure};
use crate::error::{Error, Result};
use crate::library::auto::{Due, Log, Outcome, outcome};
use crate::library::store::LibraryStore;
use crate::schedule::{self, Zone};

/// Between two looks at the clock. Short, as the clock may be set and the
/// computer may have slept.
const LOOK: Duration = Duration::from_secs(30);

pub(super) struct Auto {
    plan: BackupPlan,
    log: Log,
    /// What the running backup is for.
    running: Option<Due>,
    /// The person stopped it.
    stopped: bool,
}

impl Auto {
    pub fn open(store: &LibraryStore) -> Result<Self> {
        Ok(Self {
            plan: store.backup_plan()?,
            log: store.backup_log()?,
            running: None,
            stopped: false,
        })
    }

    pub fn view(&self, zone: Zone) -> AutoBackup {
        AutoBackup {
            plan: self.plan.clone(),
            last_ok: self.log.last_ok,
            next: self.plan.next(schedule::now(), zone),
            trouble: self.log.trouble.clone(),
        }
    }

    pub fn keep_days(&self) -> Option<u32> {
        self.plan.keep_days
    }

    pub fn try_again(&mut self) {
        self.log.try_again();
    }

    pub fn stopped_by_person(&mut self) {
        self.stopped = true;
    }
}

impl Actor {
    pub fn look_for_backup_later(&self) {
        self.after(LOOK, ActorMsg::Library(Msg::BackupCheck));
    }

    /// Starts the backup whose time has come, unless something goes first; then
    /// a later look does.
    pub fn start_due_backup(&mut self) {
        let waiting = |q: &QueueItem| matches!(q.state, ItemState::Waiting);
        let uploads = self.running.is_some() || (!self.paused && self.queue.iter().any(waiting));
        let ready = self.komikdex().signed_in()
            && !self.stopping
            && self.komikdex().outdated.is_none()
            && !uploads
            && !self.library_busy();
        let auto = &self.library.auto;
        let due = auto.log.due(&auto.plan, schedule::now(), self.zone);
        let Some(due) = due.filter(|_| ready) else {
            return;
        };
        let mangas = auto.plan.mangas.clone();
        if self.run_backup(mangas, Some(self.uploading.subscribe())) {
            self.library.auto.running = Some(due);
            self.library.auto.stopped = false;
        }
    }

    pub fn set_backup_plan(&mut self, plan: BackupPlan) {
        let auto = &mut self.library.auto;
        if !plan.is_valid() || plan == auto.plan {
            return;
        }
        let mut log = auto.log.clone();
        log.plan_changed(&auto.plan, &plan, schedule::now());
        let store = self.library.store();
        let saved = store.set_backup_log(&log);
        if let Err(error) = saved.and_then(|()| store.set_backup_plan(&plan)) {
            self.notice = Some(error.message());
            return;
        }
        let auto = &mut self.library.auto;
        (auto.plan, auto.log) = (plan, log);
    }

    /// To be told of every backup, whoever started it.
    pub(super) fn backup_ended(&mut self, result: &Result<()>, failures: &[LibraryFailure]) {
        let auto = &mut self.library.auto;
        let due = auto.running.take();
        let stopped = std::mem::take(&mut auto.stopped);
        let failures: Vec<_> = failures
            .iter()
            .map(|f| (f.chapter.clone(), f.message.clone()))
            .collect();
        let outcome = match result {
            Err(Error::Cancelled) if stopped => Outcome::Stopped,
            result => outcome(result, &failures),
        };
        auto.log.ended(due, outcome, schedule::now());
        let log = auto.log.clone();
        if let Err(error) = self.library.store().set_backup_log(&log) {
            self.notice = Some(error.message());
        }
    }
}
