//! The backup network: one look at KomikDex at a time, after anything that may
//! have changed what is on record.

use crate::engine::KOMIKDEX;
use crate::engine::actor::{Actor, Msg};
use crate::error::{Error, Result};
use crate::library::network::{self, Consent, Network, Synced};
use crate::library::store::LibraryStore;

#[derive(Default)]
pub(crate) struct NetworkState {
    /// `None` while unknown, and for a website without the network.
    pub view: Option<Network>,
    user: Option<i64>,
    running: bool,
    /// Something changed while a look was under way.
    again: bool,
    /// Counts sign-outs, so that answers for an earlier account are dropped.
    round: u64,
}

impl Actor {
    pub fn sync_network(&mut self) {
        if self.network.running {
            self.network.again = true;
            return;
        }
        let Some(site) = self.site(KOMIKDEX).filter(|site| site.can_copy()) else {
            return;
        };
        let (api, tx) = (site.api.clone(), self.tx.clone());
        let (data_dir, folder) = (self.data_dir.clone(), self.library.backup_folder());
        self.network.running = true;
        let round = self.network.round;
        tokio::spawn(async move {
            let result = match LibraryStore::open(&data_dir) {
                Ok(store) => network::sync(&api, &store, folder.as_deref()).await,
                Err(error) => Err(error),
            };
            let _ = tx.send(Msg::Network(round, result));
        });
    }

    pub fn network_synced(&mut self, round: u64, result: Result<Option<Synced>>) {
        if round != self.network.round {
            return;
        }
        self.network.running = false;
        match result {
            Ok(Some(synced)) => {
                self.network.user = Some(synced.user);
                self.network.view = Some(synced.network);
                // An answer given while it was looking is newer.
                self.show_consent();
            }
            Ok(None) => self.network.view = None,
            Err(Error::SignedOut) => {
                self.end_session(KOMIKDEX, Some(Error::SignedOut.message()));
                return;
            }
            // The next backup or visit makes up for it, without a word.
            Err(_) => {}
        }
        if std::mem::take(&mut self.network.again) {
            self.sync_network();
        }
    }

    fn consent(&self) -> Option<(i64, Consent)> {
        let user = self.network.user?;
        let consent = self.library.store().network_consent(user);
        Some((user, consent.unwrap_or_default()))
    }

    fn show_consent(&mut self) {
        if let Some((_, consent)) = self.consent()
            && let Some(view) = &mut self.network.view
        {
            (view.joined, view.asked) = (consent.join, consent.asked);
        }
    }

    /// `None` notes that the question was shown; an answer is what was said.
    pub fn answer_network(&mut self, join: Option<bool>) {
        let Some((user, mut consent)) = self.consent() else {
            return;
        };
        consent.asked = true;
        consent.join = join.or(consent.join);
        if let Err(error) = self.library.store().set_network_consent(user, consent) {
            self.notice = Some(error.message());
            return;
        }
        self.show_consent();
        if join.is_some() {
            self.sync_network();
        }
    }

    /// The account left.
    pub fn forget_network(&mut self) {
        self.network = NetworkState {
            round: self.network.round + 1,
            ..NetworkState::default()
        };
    }
}
