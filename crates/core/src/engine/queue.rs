//! Running the queue, one chapter at a time.

use std::collections::HashMap;
use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use crate::engine::ChapterId;
use crate::engine::actor::{Actor, Msg};
use crate::engine::model::{ItemState, QueueItem};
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

fn failure(error: &Error) -> ItemState {
    let (message, pages) = match error {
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

    /// Starts the next waiting chapter, when nothing holds the queue.
    pub fn pump(&mut self) {
        let held = self.running.is_some()
            || self.stopping
            || self.outdated.is_some()
            || self.paused
            || self.reconnect.is_some()
            || self.groups_pending
            || !self.signed_in();
        if held {
            return;
        }
        let waiting = self
            .queue
            .iter_mut()
            .find(|q| matches!(q.state, ItemState::Waiting));
        let Some(item) = waiting else {
            return;
        };
        item.state = ItemState::Processing(0, item.pages);
        let (id, request) = (item.id, item.request());

        self.runs += 1;
        let run = self.runs;
        let cancel = CancellationToken::new();
        self.running = Some(Running {
            run,
            id,
            cancel: cancel.clone(),
            stop: None,
            request: request.clone(),
        });
        let progress = self.tx.clone();
        let events: Events = Arc::new(move |event| {
            let _ = progress.send(Msg::Progress(run, event));
        });
        let (api, tx) = (self.api.clone(), self.tx.clone());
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
        let id = running.id;
        let state = match event {
            Event::PageProcessed { done, total, .. } => {
                self.awake.moving();
                ItemState::Processing(done, total)
            }
            Event::PageUploaded { done, total } => {
                self.connected();
                ItemState::Uploading(done, total)
            }
            Event::Finalizing | Event::Waiting => {
                self.connected();
                ItemState::Finishing
            }
            Event::RulesChanged => ItemState::Processing(0, 0),
            Event::Warning(_) => return,
        };
        if let Some(item) = self.item_mut(id) {
            item.state = state;
        }
    }

    fn connected(&mut self) {
        self.awake.moving();
        self.back_online();
        self.lost_connection = false;
        self.reconnect_delay = self.delays.reconnect_min;
    }

    pub fn uploaded(&mut self, run: u64, result: Result<Uploaded>) {
        if self.running.as_ref().is_none_or(|r| r.run != run) {
            return;
        }
        let Some(running) = self.running.take() else {
            return;
        };
        if running.stop == Some(Stop::Remove) {
            self.abandon(&running.request);
            return;
        }
        let state = match result {
            Ok(uploaded) => {
                self.connected();
                if let Some(item) = self.item_mut(running.id) {
                    item.outcome = Some(uploaded);
                }
                self.refresh_chapters(&running.request.manga_id);
                ItemState::Done
            }
            Err(Error::Cancelled | Error::Outdated { .. }) => ItemState::Waiting,
            Err(error @ (Error::SignedOut | Error::NotSignedIn)) => {
                // Unless the person has signed out themselves in the meantime.
                if running.stop.is_none() {
                    self.end_session(Some(error.message()));
                }
                ItemState::Waiting
            }
            Err(error) if is_offline(&error) => {
                if running.stop.is_none() {
                    self.wait_for_connection();
                }
                ItemState::Waiting
            }
            Err(error) => {
                self.connected();
                if let Some(item) = self.item_mut(running.id) {
                    item.exists = matches!(error, Error::DuplicateChapter(_));
                }
                failure(&error)
            }
        };
        if let Some(item) = self.item_mut(running.id) {
            item.state = state;
        }
    }

    fn wait_for_connection(&mut self) {
        self.awake.stuck();
        self.reconnects += 1;
        self.reconnect = Some(self.reconnects);
        self.lost_connection = true;
        let (tx, id, delay) = (self.tx.clone(), self.reconnects, self.reconnect_delay);
        self.reconnect_delay = (delay * 2).min(self.delays.reconnect_max);
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            let _ = tx.send(Msg::Reconnect(id));
        });
    }

    fn abandon(&mut self, request: &UploadRequest) {
        // Leftovers only cost disk space, and are swept up later anyway.
        let _ = upload::abandon(&self.data_dir, self.api.base(), request);
    }

    pub fn start(&mut self, ids: &[ChapterId]) {
        let times = self.publish_times();
        let ready: Vec<ChapterId> = self
            .drafts
            .iter()
            .zip(self.problems(&times))
            .filter(|(d, problems)| ids.contains(&d.id) && problems.is_empty())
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
            let draft = &self.drafts[index];
            let (Some(target), Some(manga), Some(&publish)) =
                (draft.target(), draft.manga.clone(), times.get(&id))
            else {
                continue;
            };
            let group = self.groups.iter().find(|g| g.id == target.group);
            let item = QueueItem {
                id,
                folder: draft.folder.clone(),
                key: draft.key.clone(),
                manga,
                number: target.number.to_string(),
                value: target.number,
                title: draft.title.trim().to_string(),
                group_id: target.group,
                group: group.map_or_else(|| target.group.to_string(), |g| g.name.clone()),
                pages: draft.pages,
                state: ItemState::Waiting,
                publish,
                outcome: None,
                exists: false,
            };
            self.drafts.remove(index);
            self.remember_group(target.group);
            self.refresh_chapters(&target.manga);
            self.queue.push(item);
        }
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
            if Some(item.id) != running && !matches!(item.state, ItemState::Done) {
                self.abandon(&item.request());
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
                mangas.push(item.manga.id.clone());
            }
        }
        for manga in mangas {
            self.refresh_chapters(&manga);
        }
        if !self.groups_pending {
            self.check_queue_groups();
        }
    }

    /// After signing in, maybe as someone else.
    pub fn check_queue_groups(&mut self) {
        if !self.signed_in() || self.groups.is_empty() {
            return;
        }
        for item in &mut self.queue {
            if matches!(item.state, ItemState::Waiting)
                && !self.groups.iter().any(|g| g.id == item.group_id)
            {
                item.state = not_a_member(&item.group);
            }
        }
    }

    pub fn pause(&mut self) {
        self.paused = true;
        self.reconnect = None;
        self.lost_connection = false;
        self.stop_running(Stop::Keep);
    }

    pub fn resume(&mut self) {
        self.back_online();
        self.paused = false;
        self.reconnect = None;
        self.lost_connection = false;
        self.reconnect_delay = self.delays.reconnect_min;
    }
}
