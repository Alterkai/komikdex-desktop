//! The backup network: one look at KomikDex at a time, after anything that may
//! have changed what is on record. Then, and every few minutes, it also asks
//! which lost images an admin wants from this computer.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use crate::api::{Api, Wanted};
use crate::engine::KOMIKDEX;
use crate::engine::actor::{Actor, Msg};
use crate::error::{Error, Result};
use crate::library;
use crate::library::network::{self, Consent, Network, Request, Sends, Synced};
use crate::library::repair::{Gap, Target};
use crate::library::store::LibraryStore;

/// Between two looks for requests.
const LOOK: Duration = Duration::from_secs(5 * 60);
/// Before a chapter that did not get through is sent again.
const AGAIN: Duration = Duration::from_secs(60 * 60);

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
    /// Counts looks for requests; only the newest answer is used.
    look: u64,
    looked: Option<Instant>,
    requests: Vec<Request>,
    /// Chapters the person said yes to.
    accepted: HashSet<String>,
    /// When a chapter was last sent.
    tried: HashMap<String, Instant>,
    /// The job that sends them.
    job: Option<u64>,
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
                self.look_for_requests(None);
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
            view.sends = consent.sends;
            let ask = consent.sends == Some(Sends::Ask);
            let open = self.network.requests.iter().filter(|_| ask);
            let open = open.filter(|r| !self.network.accepted.contains(&r.chapter));
            view.requests = open.cloned().collect();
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
        if join == Some(false) {
            self.drop_requests();
        }
        self.show_consent();
        if join.is_some() {
            self.sync_network();
        }
    }

    pub fn set_sends(&mut self, sends: Sends) {
        let Some((user, mut consent)) = self.consent() else {
            return;
        };
        consent.sends = Some(sends);
        if let Err(error) = self.library.store().set_network_consent(user, consent) {
            self.notice = Some(error.message());
            return;
        }
        if sends == Sends::Never {
            self.drop_requests();
        }
        self.show_consent();
        self.look_for_requests(None);
    }

    /// Nothing more is sent, not even what is under way.
    fn drop_requests(&mut self) {
        self.network.requests.clear();
        self.network.accepted.clear();
        // An answer on its way is dropped as well.
        self.network.look += 1;
        if let Some(job) = self.network.job.take() {
            self.stop_job(job);
        }
    }

    pub fn look_for_requests_now_and_then(&mut self) {
        if self.network.looked.is_none_or(|at| at.elapsed() >= LOOK) {
            self.look_for_requests(None);
        }
        self.send_accepted();
    }

    /// Asks the website, after turning these chapters down.
    fn look_for_requests(&mut self, refuse: Option<Vec<String>>) {
        let Some((_, consent)) = self.consent() else {
            return;
        };
        let (Some(true), Some(sends)) = (consent.join, consent.sends) else {
            return;
        };
        let Some(site) = self.site(KOMIKDEX).filter(|site| site.can_copy()) else {
            return;
        };
        let (api, tx) = (site.api.clone(), self.tx.clone());
        self.network.look += 1;
        self.network.looked = Some(Instant::now());
        let look = self.network.look;
        tokio::spawn(async move {
            let ask = async |api: &Api| {
                if let Some(chapters) = refuse {
                    api.refuse_images(&chapters, "DECLINED").await?;
                }
                api.wanted_images(sends.name()).await
            };
            let result = ask(&api).await;
            let _ = tx.send(Msg::Wanted(look, result));
        });
    }

    pub fn wanted_found(&mut self, look: u64, result: Result<Vec<Wanted>>) {
        if look != self.network.look {
            return;
        }
        match result {
            Ok(wanted) => {
                let requests = wanted.into_iter().map(|chapter| Request {
                    name: library::label(&chapter.manga_title, chapter.number),
                    chapter: chapter.id,
                    images: chapter.images,
                });
                self.network.requests = requests.collect();
                let asked: HashSet<&String> =
                    self.network.requests.iter().map(|r| &r.chapter).collect();
                self.network.accepted.retain(|id| asked.contains(id));
                self.show_consent();
                self.send_accepted();
            }
            Err(Error::SignedOut) => {
                self.end_session(KOMIKDEX, Some(Error::SignedOut.message()));
            }
            // An older website, or no connection: the next look will tell.
            Err(_) => {}
        }
    }

    pub fn answer_requests(&mut self, chapters: &[String], send: bool) {
        if send {
            self.network.accepted.extend(chapters.iter().cloned());
            for id in chapters {
                self.network.tried.remove(id);
            }
            self.show_consent();
            self.send_accepted();
            return;
        }
        self.network
            .requests
            .retain(|request| !chapters.contains(&request.chapter));
        self.show_consent();
        self.look_for_requests(Some(chapters.to_vec()));
    }

    /// Starts sending what may be sent, unless other work goes first; then a
    /// later look does.
    fn send_accepted(&mut self) {
        let Some((_, consent)) = self.consent() else {
            return;
        };
        if self.stopping || self.library_busy() || consent.join != Some(true) {
            return;
        }
        let state = &self.network;
        let due = |id: &String| state.tried.get(id).is_none_or(|at| at.elapsed() >= AGAIN);
        let may = |id: &String| match consent.sends {
            Some(Sends::Auto) => true,
            Some(Sends::Ask) => state.accepted.contains(id),
            Some(Sends::Never) | None => false,
        };
        let requests = state.requests.iter();
        let gaps: Vec<Gap> = requests
            .filter(|request| may(&request.chapter) && due(&request.chapter))
            .map(|request| Gap {
                target: Target {
                    id: request.chapter.clone(),
                    name: request.name.clone(),
                },
                images: request.images,
                usable: request.images,
            })
            .collect();
        if gaps.is_empty() {
            return;
        }
        let ids: Vec<String> = gaps.iter().map(|gap| gap.target.id.clone()).collect();
        if let Some(job) = self.send_requested(gaps) {
            let now = Instant::now();
            self.network
                .tried
                .extend(ids.into_iter().map(|id| (id, now)));
            self.network.job = Some(job);
        }
    }

    /// The account left.
    pub fn forget_network(&mut self) {
        self.network = NetworkState {
            round: self.network.round + 1,
            look: self.network.look + 1,
            ..NetworkState::default()
        };
    }
}
