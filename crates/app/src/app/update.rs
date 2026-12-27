//! A newer version: what is shown, and when the installer may close the app.

use komikdex_core::engine::{Command, Sends, Snapshot, UpdateState};

use super::{Confirm, Controller, Local};
use crate::{State, library, view};

/// What closing the app for the installer would interrupt.
fn at_work(snapshot: &Snapshot) -> (bool, Option<&'static str>) {
    let uploading = view::running(snapshot);
    (uploading, library::at_work(&snapshot.library))
}

fn question(uploading: bool, job: Option<&str>) -> Option<String> {
    Some(match (uploading, job) {
        (false, None) => return None,
        (true, None) => {
            "Upload sedang berjalan. Aplikasi akan ditutup sebentar, lalu upload dilanjutkan."
                .to_string()
        }
        (false, Some(job)) => format!(
            "Masih ada {job}. Aplikasi akan ditutup sebentar dan pekerjaan itu berhenti. \
             Yang sudah selesai tetap aman."
        ),
        (true, Some(job)) => format!(
            "Upload sedang berjalan, dan masih ada {job}. Aplikasi akan ditutup sebentar. \
             Upload dilanjutkan, tetapi pekerjaan lainnya berhenti."
        ),
    })
}

pub(super) fn show(state: &State<'_>, local: &Local) {
    let update = local.snapshot.update.as_ref();
    let shown = update
        .map(|u| view::update(u, local.update_after))
        .unwrap_or_default();
    // The banner of an outdated app has the button itself.
    let outdated = local.snapshot.sites.iter().any(|s| s.outdated.is_some());
    state.set_update_bar(update.is_some() && !outdated && !local.update_hidden);
    let note = match update {
        Some(u) if u.state != UpdateState::Available => shown.text.as_str(),
        _ => "",
    };
    state.set_update_note(note.into());
    state.set_update_text(shown.text.as_str().into());
    state.set_update_action(shown.action.into());
    state.set_update_failed(shown.failed);
    state.set_update_downloading(shown.progress.is_some());
    state.set_update_progress(shown.progress.unwrap_or_default());
    state.set_update_can_wait(shown.can_wait);
    state.set_update_news(
        update.is_some_and(|u| !matches!(u.state, UpdateState::Installing | UpdateState::Launched)),
    );
}

impl Controller {
    pub(super) fn update_state(&self) -> Option<UpdateState> {
        let local = self.local.borrow();
        local.snapshot.update.as_ref().map(|u| u.state.clone())
    }

    /// Acts on a new snapshot; `was_ready` is about the one before.
    pub(super) fn follow_update(&self, was_ready: bool) {
        match self.update_state() {
            Some(UpdateState::Ready) if !was_ready => self.install_when_idle(),
            Some(UpdateState::Ready) => self.install_if_waiting(),
            Some(UpdateState::Launched) => self.quit(),
            _ => self.local.borrow_mut().update_after = false,
        }
    }

    fn install_if_waiting(&self) {
        let due = {
            let local = self.local.borrow();
            local.update_after && at_work(&local.snapshot) == (false, None)
        };
        if due {
            self.install();
        }
    }

    /// Installs at once, or asks first when that would interrupt something.
    fn install_when_idle(&self) {
        let (uploading, job) = at_work(&self.local.borrow().snapshot);
        let Some(body) = question(uploading, job) else {
            self.install();
            return;
        };
        // Another question is open: that one is not replaced.
        if self.local.borrow().confirm.is_some() {
            self.local.borrow_mut().update_after = true;
            self.refresh();
            return;
        }
        self.ask(
            Confirm::Update,
            "Perbarui aplikasi?",
            &body,
            "Perbarui sekarang",
            "Setelah selesai",
        );
    }

    pub(super) fn install(&self) {
        self.local.borrow_mut().update_after = false;
        self.send(Command::InstallUpdate);
    }

    pub(super) fn confirm_closed(&self, declined: bool) {
        let kind = self.local.borrow_mut().confirm.take();
        if declined && matches!(kind, Some(Confirm::Network)) {
            self.send(Command::AnswerNetwork(false));
        }
        match &kind {
            Some(Confirm::Sends) => self.send(Command::SetSends(Sends::Ask)),
            Some(Confirm::Requests(ids)) if declined => {
                self.send(Command::AnswerRequests(ids.clone(), false));
            }
            _ => {}
        }
        if declined && matches!(kind, Some(Confirm::Update)) {
            self.local.borrow_mut().update_after = true;
            self.refresh();
            // The work may have ended while the question was open.
            self.install_if_waiting();
        }
        let listed = matches!(
            kind,
            Some(Confirm::SignOut(_, true) | Confirm::RemoveSite(_))
        );
        self.back_to_sites(listed);
    }

    /// The main button of the bar and of the banner.
    pub(super) fn update_clicked(&self) {
        let (update, after) = {
            let local = self.local.borrow();
            (local.snapshot.update.clone(), local.update_after)
        };
        let Some(update) = update else { return };
        match update.state {
            UpdateState::Available | UpdateState::Failed(_) if update.installable => {
                self.send(Command::DownloadUpdate);
            }
            UpdateState::Available | UpdateState::Failed(_) => self.browse(update.page),
            // "Perbarui sekarang": the question was answered already.
            UpdateState::Ready if after => self.install(),
            UpdateState::Ready => self.install_when_idle(),
            _ => {}
        }
    }

    pub(super) fn later_update(&self) {
        {
            let mut local = self.local.borrow_mut();
            local.update_hidden = true;
            local.update_after = false;
        }
        self.refresh();
    }

    pub(super) fn open_release(&self) {
        let page = self
            .local
            .borrow()
            .snapshot
            .update
            .as_ref()
            .map(|u| u.page.clone());
        if let Some(page) = page {
            self.browse(page);
        }
    }
}
