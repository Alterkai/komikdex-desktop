//! Running the queue: one chapter to one site at a time, so that preparing and
//! sending pages takes no more than it did for a single site.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use crate::api::Api;
use crate::engine::actor::{Actor, Msg};
use crate::engine::model::{ItemState, QueueItem};
use crate::engine::sites::{Site, SiteMsg};
use crate::engine::{ChapterId, Queued, SiteId};
use crate::error::{Error, Result};
use crate::events::{Event, Events};
use crate::schedule::Publish;
use crate::upload::{self, UploadRequest, Uploaded, Uploader};

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Stop {
    /// Stays in the queue to continue later.
    Keep,
    /// The person dropped it: clean up.
    Remove,
}

pub(super) struct Running {
    run: u64,
    id: ChapterId,
    pub site: SiteId,
    api: Arc<Api>,
    cancel: CancellationToken,
    stop: Option<Stop>,
    request: UploadRequest,
}

/// Failures of the connection rather than of this chapter.
pub(crate) fn is_offline(error: &Error) -> bool {
    match error {
        Error::Network(_) | Error::FinalizeUnknown(_) => true,
        Error::Server { status, .. } => matches!(status, 429 | 502..=504),
        Error::Storage(status) => matches!(status, 429 | 502..=504),
        _ => false,
    }
}

fn failure(error: &Error, wordpress: bool) -> ItemState {
    let (message, pages) = match error {
        // There are no groups there.
        Error::DuplicateChapter(number) if wordpress => (
            format!(
                "Chapter {number} sudah ada di situs ini, mungkin masih berupa draf atau terjadwal. Cek lagi nomor chapternya."
            ),
            Vec::new(),
        ),
        // The files are listed separately.
        Error::Pages(pages) => (
            "Ada halaman yang bermasalah. Perbaiki file ini, lalu coba lagi.".into(),
            pages.clone(),
        ),
        Error::JobFailed { message, pages } => (
            format!(
                "Situs gagal membuat chapternya: {message}\nPerbaiki kalau perlu, lalu coba lagi."
            ),
            pages.clone(),
        ),
        _ => (error.message(), Vec::new()),
    };
    ItemState::Failed {
        message,
        pages: pages.into_iter().map(|p| (p.file, p.reason)).collect(),
        can_retry: !matches!(
            error,
            Error::DuplicateChapter(_) | Error::BadNumber | Error::BadApiUrl
        ),
    }
}

fn not_a_member(group: &str) -> ItemState {
    ItemState::Failed {
        message: format!(
            "Akun ini bukan anggota grup {group}. Masuk dengan akun yang benar, lalu coba lagi."
        ),
        pages: Vec::new(),
        can_retry: true,
    }
}

impl Actor {
    fn item_mut(&mut self, id: ChapterId) -> Option<&mut QueueItem> {
        self.queue.iter_mut().find(|q| q.id == id)
    }

    /// The first one whose site can take it. The sites of a chapter follow each
    /// other in the queue, so its processed pages are still there.
    fn next_waiting(&self) -> Option<usize> {
        let open = |id| self.site(id).is_some_and(Site::is_open);
        let ready = |q: &QueueItem| matches!(q.state, ItemState::Waiting) && open(q.site);
        self.queue.iter().position(ready)
    }

    /// Nothing goes on before a site can be reached again.
    pub fn waits_for_connection(&self) -> bool {
        self.sites.iter().any(|site| site.reconnect.is_some())
            && self.running.is_none()
            && self.next_waiting().is_none()
    }

    pub fn queue_view(&self) -> Vec<Queued> {
        let grouped = |q: &QueueItem| self.site(q.site).is_some_and(|s| !s.api.is_wordpress());
        self.queue
            .iter()
            .map(|item| {
                let mut view = item.view();
                if !grouped(item) {
                    view.group = String::new();
                }
                view
            })
            .collect()
    }

    /// Starts the next waiting chapter, when nothing holds the queue.
    pub fn pump(&mut self) {
        if self.running.is_some() || self.stopping || self.paused {
            return;
        }
        let Some(index) = self.next_waiting() else {
            return;
        };
        let item = &mut self.queue[index];
        item.state = ItemState::Processing(0, item.pages);
        let (id, site, request) = (item.id, item.site, item.request());
        let Some(api) = self.site(site).map(|site| site.api.clone()) else {
            return;
        };

        self.runs += 1;
        let run = self.runs;
        let cancel = CancellationToken::new();
        self.running = Some(Running {
            run,
            id,
            site,
            api: api.clone(),
            cancel: cancel.clone(),
            stop: None,
            request: request.clone(),
        });
        let progress = self.tx.clone();
        let events: Events = Arc::new(move |event| {
            let _ = progress.send(Msg::Progress(run, event));
        });
        let tx = self.tx.clone();
        let (data_dir, options) = (self.data_dir.clone(), self.options.clone());
        let upload = tokio::spawn(async move {
            let uploader = Uploader {
                api: &api,
                data_dir,
                options,
                events,
                cancel,
            };
            uploader.upload_chapter(&request).await
        });
        tokio::spawn(async move {
            // Only a bug makes this fail; the queue must go on regardless.
            let result = upload
                .await
                .unwrap_or_else(|e| Err(Error::Io(std::io::Error::other(e))));
            let _ = tx.send(Msg::Uploaded(run, result));
        });
    }

    pub fn stop_running(&mut self, stop: Stop) {
        let Some(running) = &mut self.running else {
            return;
        };
        running.cancel.cancel();
        if running.stop != Some(Stop::Remove) {
            running.stop = Some(stop);
        }
        let id = running.id;
        if let Some(item) = self.item_mut(id) {
            item.state = ItemState::Waiting;
        }
    }

    pub fn progress(&mut self, run: u64, event: Event) {
        let Some(running) = &self.running else {
            return;
        };
        if running.run != run || running.stop.is_some() {
            return;
        }
        let (id, site) = (running.id, running.site);
        let state = match event {
            Event::PageProcessed { done, total, .. } => {
                self.awake.moving();
                ItemState::Processing(done, total)
            }
            Event::PageUploaded { done, total } => {
                self.connected(site);
                ItemState::Uploading(done, total)
            }
            Event::Finalizing | Event::Waiting => {
                self.connected(site);
                ItemState::Finishing
            }
            Event::RulesChanged => ItemState::Processing(0, 0),
            Event::Warning(_) => return,
        };
        if let Some(item) = self.item_mut(id) {
            item.state = state;
        }
    }

    fn connected(&mut self, id: SiteId) {
        self.awake.moving();
        self.back_online(id);
        let shortest = self.delays.reconnect_min;
        if let Some(site) = self.site_mut(id) {
            site.lost_connection = false;
            site.reconnect_delay = shortest;
        }
    }

    pub fn uploaded(&mut self, run: u64, result: Result<Uploaded>) {
        if self.running.as_ref().is_none_or(|r| r.run != run) {
            return;
        }
        let Some(running) = self.running.take() else {
            return;
        };
        if running.stop == Some(Stop::Remove) {
            self.abandon(&running.api, &running.request);
            return;
        }
        let site = running.site;
        let state = match result {
            Ok(uploaded) => {
                self.connected(site);
                if let Some(item) = self.item_mut(running.id) {
                    item.outcome = Some(uploaded);
                }
                self.refresh_chapters(site, &running.request.manga_id);
                ItemState::Done
            }
            Err(Error::Cancelled | Error::Outdated { .. }) => ItemState::Waiting,
            Err(error @ (Error::SignedOut | Error::NotSignedIn)) => {
                // Unless the person has signed out themselves in the meantime.
                if running.stop.is_none() {
                    self.end_session(site, Some(error.message()));
                }
                ItemState::Waiting
            }
            Err(error) if is_offline(&error) => {
                if running.stop.is_none() {
                    self.wait_for_connection(site);
                }
                ItemState::Waiting
            }
            Err(error) => {
                self.connected(site);
                if let Some(item) = self.item_mut(running.id) {
                    item.exists = matches!(error, Error::DuplicateChapter(_));
                }
                failure(&error, running.api.is_wordpress())
            }
        };
        if let Some(item) = self.item_mut(running.id) {
            item.state = state;
        }
        self.tidy();
    }

    fn wait_for_connection(&mut self, id: SiteId) {
        self.awake.stuck();
        let longest = self.delays.reconnect_max;
        let Some(site) = self.site_mut(id) else {
            return;
        };
        site.reconnects += 1;
        site.reconnect = Some(site.reconnects);
        site.lost_connection = true;
        let (nth, delay) = (site.reconnects, site.reconnect_delay);
        site.reconnect_delay = (delay * 2).min(longest);
        self.ask(id, tokio::time::sleep(delay), move |()| {
            SiteMsg::Reconnect(nth)
        });
    }

    fn abandon(&self, api: &Api, request: &UploadRequest) {
        let _ = upload::abandon(&self.data_dir, api.base(), request);
        self.tidy();
    }

    /// Deletes processed pages that sites shared once no other one takes them soon.
    /// For a site that cannot take any now only those of its first chapter stay,
    /// and the others are made again later: a whole queue of them would pile up.
    fn tidy(&self) {
        let mut held = HashSet::new();
        self.keep_pages(|item| {
            let open = self.site(item.site).is_some_and(Site::is_open);
            open || held.insert(item.site)
        });
    }

    /// The same for what was left when the app was closed, before any site is known
    /// to be there.
    pub fn clean_work(&self) {
        self.keep_pages(|_| true);
    }

    fn keep_pages(&self, mut wanted: impl FnMut(&QueueItem) -> bool) {
        let keep: Vec<&Path> = self
            .queue
            .iter()
            .filter(|q| matches!(q.state, ItemState::Waiting) && wanted(q))
            .filter(|q| q.shared)
            .map(|q| q.folder.as_path())
            .collect();
        // Leftovers only cost disk space, and are swept up later anyway.
        let _ = upload::release(&self.data_dir, &keep);
    }

    pub fn start(&mut self, ids: &[ChapterId]) {
        let times = self.publish_times();
        let ready: Vec<ChapterId> = self
            .drafts
            .iter()
            .zip(self.check(&times))
            .filter(|(d, checked)| ids.contains(&d.id) && checked.problems.is_empty())
            .map(|(d, _)| d.id)
            .collect();
        let times: HashMap<ChapterId, Publish> = self
            .drafts
            .iter()
            .zip(times)
            .filter_map(|(d, publish)| Some((d.id, publish?)))
            .collect();
        self.keep_times_without(&ready, &times);
        for id in ready {
            let Some(index) = self.drafts.iter().position(|d| d.id == id) else {
                continue;
            };
            let Some(&publish) = times.get(&id) else {
                continue;
            };
            let draft = self.drafts.remove(index);
            // A site that has it already is left out.
            let wanted: Vec<_> = draft
                .targets
                .iter()
                .filter_map(|to| Some((draft.target(to)?, to.manga.clone()?)))
                .filter(|(target, _)| !self.already_exists(target))
                .collect();
            let shared = wanted.len() > 1;
            for (nth, (target, manga)) in wanted.into_iter().enumerate() {
                let Some(site) = self.site_mut(target.site) else {
                    continue;
                };
                site.last_group = Some(target.group);
                let group = site.groups.iter().find(|g| g.id == target.group);
                let group = group.map_or_else(|| target.group.to_string(), |g| g.name.clone());
                self.refresh_chapters(target.site, &target.manga);
                // The first one keeps the id of the draft.
                let own = match nth {
                    0 => id,
                    _ => self.new_id(),
                };
                self.queue.push(QueueItem {
                    id: own,
                    folder: draft.folder.clone(),
                    key: draft.key.clone(),
                    manga,
                    number: target.number.to_string(),
                    value: target.number,
                    title: draft.title.trim().to_string(),
                    group_id: target.group,
                    group,
                    pages: draft.pages,
                    state: ItemState::Waiting,
                    publish,
                    outcome: None,
                    exists: false,
                    site: target.site,
                    first: (nth > 0).then_some(id),
                    shared,
                });
            }
        }
    }

    /// A chapter leaves the list once no site needs it any more.
    pub fn clear_finished(&mut self) {
        let unfinished = |q: &&QueueItem| !matches!(q.state, ItemState::Done);
        let kept: HashSet<ChapterId> = self
            .queue
            .iter()
            .filter(unfinished)
            .map(QueueItem::chapter)
            .collect();
        self.queue.retain(|q| kept.contains(&q.chapter()));
    }

    pub fn remove(&mut self, ids: &[ChapterId]) {
        self.drafts.retain(|d| !ids.contains(&d.id));
        let running = self.running.as_ref().map(|r| r.id);
        if running.is_some_and(|id| ids.contains(&id)) {
            self.stop_running(Stop::Remove);
        }
        let (removed, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.queue)
            .into_iter()
            .partition(|q| ids.contains(&q.id));
        self.queue = kept;
        for item in removed {
            // The running one is cleaned up once it has stopped.
            if Some(item.id) != running
                && !matches!(item.state, ItemState::Done)
                && let Some(api) = self.site(item.site).map(|site| site.api.clone())
            {
                self.abandon(&api, &item.request());
            }
        }
    }

    pub fn retry(&mut self, ids: &[ChapterId]) {
        let mut mangas = Vec::new();
        for item in self.queue.iter_mut().filter(|q| ids.contains(&q.id)) {
            if matches!(
                item.state,
                ItemState::Failed {
                    can_retry: true,
                    ..
                }
            ) {
                item.state = ItemState::Waiting;
                mangas.push((item.site, item.manga.id.clone()));
            }
        }
        for (site, manga) in mangas {
            self.refresh_chapters(site, &manga);
            if self.site(site).is_some_and(|s| !s.groups_pending) {
                self.check_queue_groups(site);
            }
        }
    }

    /// After signing in, maybe as someone else.
    pub fn check_queue_groups(&mut self, id: SiteId) {
        let Some(site) = self.sites.iter().find(|site| site.id == id) else {
            return;
        };
        if !site.signed_in() || site.groups.is_empty() {
            return;
        }
        for item in self.queue.iter_mut().filter(|item| item.site == id) {
            if matches!(item.state, ItemState::Waiting)
                && !site.groups.iter().any(|g| g.id == item.group_id)
            {
                item.state = not_a_member(&item.group);
            }
        }
    }

    pub fn pause(&mut self) {
        self.paused = true;
        for site in &mut self.sites {
            site.reconnect = None;
            site.lost_connection = false;
        }
        self.stop_running(Stop::Keep);
    }

    pub fn resume(&mut self) {
        self.paused = false;
        for id in self.sites.iter().map(|site| site.id).collect::<Vec<_>>() {
            self.back_online(id);
        }
        for site in &mut self.sites {
            site.reconnect = None;
            site.lost_connection = false;
            site.reconnect_delay = self.delays.reconnect_min;
        }
    }
}
