//! The actor's side of new versions (see [`crate::update`]).

use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use crate::engine::actor::{Actor, Msg as ActorMsg};
use crate::engine::{Update, UpdateState};
use crate::update::{self, Asset, Package, Release, UpdateConfig, UpdateError};

pub(super) enum Msg {
    CheckDue,
    Checked(Result<Option<Release>, UpdateError>),
    Progress(u64, u8),
    Downloaded(u64, Result<Package, UpdateError>),
    Launched(Result<(), UpdateError>),
}

#[derive(Default)]
pub(super) struct Updates {
    /// `None` never looks for one.
    config: Option<Arc<UpdateConfig>>,
    pub update: Option<Update>,
    asset: Option<Asset>,
    package: Option<Package>,
    checking: bool,
    /// Messages of an earlier download are ignored.
    attempt: u64,
    cancel: Option<CancellationToken>,
}

impl Updates {
    pub fn new(config: Option<UpdateConfig>) -> Self {
        Self {
            config: config.map(Arc::new),
            ..Self::default()
        }
    }

    pub fn cancel(&mut self) {
        self.attempt += 1;
        if let Some(cancel) = self.cancel.take() {
            cancel.cancel();
        }
    }

    fn state(&mut self, state: UpdateState) {
        if let Some(update) = &mut self.update {
            update.state = state;
        }
    }

    /// Being fetched or installed, so a new answer must not replace it.
    fn in_hand(&self) -> bool {
        self.update
            .as_ref()
            .is_some_and(|u| !matches!(u.state, UpdateState::Available | UpdateState::Failed(_)))
    }
}

impl Actor {
    pub fn plan_update_checks(&self) {
        if let Some(config) = &self.updates.config {
            self.after(config.first_check, ActorMsg::Update(Msg::CheckDue));
        }
    }

    pub fn check_update(&mut self) {
        let Some(config) = self.updates.config.clone() else {
            return;
        };
        if std::mem::replace(&mut self.updates.checking, true) {
            return;
        }
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let found = update::check(&config).await;
            let _ = tx.send(ActorMsg::Update(Msg::Checked(found)));
        });
    }

    pub fn download_update(&mut self) {
        let (Some(config), Some(asset)) = (self.updates.config.clone(), self.updates.asset.clone())
        else {
            return;
        };
        let installable = self.updates.update.as_ref().is_some_and(|u| u.installable);
        if !installable || self.updates.in_hand() {
            return;
        }
        self.updates.cancel();
        let attempt = self.updates.attempt;
        let cancel = CancellationToken::new();
        self.updates.cancel = Some(cancel.clone());
        self.updates.state(UpdateState::Downloading { percent: 0 });
        let (data_dir, tx) = (self.data_dir.clone(), self.tx.clone());
        tokio::spawn(async move {
            let progress = |percent| {
                let _ = tx.send(ActorMsg::Update(Msg::Progress(attempt, percent)));
            };
            let result = update::download(&config, &asset, &data_dir, &cancel, progress).await;
            let _ = tx.send(ActorMsg::Update(Msg::Downloaded(attempt, result)));
        });
    }

    pub fn cancel_update(&mut self) {
        if matches!(
            self.updates.update,
            Some(Update {
                state: UpdateState::Downloading { .. },
                ..
            })
        ) {
            self.updates.cancel();
            self.updates.state(UpdateState::Available);
        }
    }

    /// Starts the downloaded installer; the window closes the app once it runs.
    pub fn install_update(&mut self) {
        let ready = matches!(
            self.updates.update,
            Some(Update {
                state: UpdateState::Ready,
                ..
            })
        );
        let Some(package) = self.updates.package.clone().filter(|_| ready) else {
            return;
        };
        self.updates.state(UpdateState::Installing);
        let tx = self.tx.clone();
        tokio::task::spawn_blocking(move || {
            let _ = tx.send(ActorMsg::Update(Msg::Launched(package.launch())));
        });
    }

    pub fn update_message(&mut self, message: Msg) {
        match message {
            Msg::CheckDue => {
                self.check_update();
                if let Some(config) = &self.updates.config {
                    self.after(config.every, ActorMsg::Update(Msg::CheckDue));
                }
            }
            Msg::Checked(found) => self.checked_update(found),
            Msg::Progress(attempt, percent) if attempt == self.updates.attempt => {
                self.updates.state(UpdateState::Downloading { percent });
            }
            Msg::Downloaded(attempt, result) if attempt == self.updates.attempt => match result {
                Ok(package) => {
                    self.updates.package = Some(package);
                    self.updates.state(UpdateState::Ready);
                }
                Err(error) => {
                    self.updates
                        .state(UpdateState::Failed(error.message().into()));
                }
            },
            Msg::Progress(..) | Msg::Downloaded(..) => {}
            Msg::Launched(result) => self.updates.state(match result {
                Ok(()) => UpdateState::Launched,
                Err(error) => UpdateState::Failed(error.message().into()),
            }),
        }
    }

    fn checked_update(&mut self, found: Result<Option<Release>, UpdateError>) {
        let updates = &mut self.updates;
        updates.checking = false;
        // Not knowing is not the same as there being nothing.
        let Ok(found) = found else { return };
        if updates.in_hand() {
            return;
        }
        let installed = updates.config.as_ref().is_some_and(|c| c.installed);
        let before = updates.update.take();
        updates.asset = found.as_ref().and_then(|release| release.asset.clone());
        updates.update = found.map(|release| {
            // A failure stays on screen until something newer comes.
            let state = before
                .filter(|u| u.version == release.version)
                .map_or(UpdateState::Available, |u| u.state);
            Update {
                installable: installed && release.asset.is_some(),
                version: release.version,
                page: release.page,
                state,
            }
        });
    }
}
