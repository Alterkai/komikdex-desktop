//! What was just dropped from the lists, for as long as it can be put back.

use std::collections::HashSet;

use crate::engine::actor::{Actor, Msg};
use crate::engine::model::{DraftItem, ItemState, QueueItem};
use crate::engine::queue::Stop;
use crate::engine::{ChapterId, Removed, SiteId};
use crate::error::Result;
use crate::upload::Uploaded;

/// An item and where it stood when it was taken out.
enum Taken {
    Draft(usize, DraftItem),
    Queued(usize, QueueItem),
}

#[derive(Default)]
pub(super) struct Bin {
    /// In the order they were taken out.
    taken: Vec<Taken>,
    /// Only the latest removal ends the time to undo.
    round: u64,
}

impl Bin {
    fn queued(&self) -> impl Iterator<Item = &QueueItem> {
        self.taken.iter().filter_map(|taken| match taken {
            Taken::Queued(_, item) => Some(item),
            Taken::Draft(..) => None,
        })
    }

    fn queued_mut(&mut self, id: ChapterId) -> Option<&mut QueueItem> {
        self.taken.iter_mut().find_map(|taken| match taken {
            Taken::Queued(_, item) if item.id == id => Some(item),
            _ => None,
        })
    }

    pub fn holds_folder(&self, key: &std::path::Path) -> bool {
        self.taken.iter().any(|taken| match taken {
            Taken::Draft(_, draft) => draft.key == key,
            Taken::Queued(_, item) => item.key == key,
        })
    }
}

impl Actor {
    /// Takes drafts and queued chapters out of the lists. Their progress is cleaned
    /// up once they can no longer be put back.
    pub fn remove(&mut self, ids: &[ChapterId]) {
        let running = self.running.as_ref().map(|r| r.id);
        if running.is_some_and(|id| ids.contains(&id)) {
            self.stop_running(Stop::Remove);
        }
        let before = self.bin.taken.len();
        while let Some(at) = self.drafts.iter().position(|d| ids.contains(&d.id)) {
            let draft = self.drafts.remove(at);
            self.bin.taken.push(Taken::Draft(at, draft));
        }
        while let Some(at) = self.queue.iter().position(|q| ids.contains(&q.id)) {
            let item = self.queue.remove(at);
            self.bin.taken.push(Taken::Queued(at, item));
        }
        if self.bin.taken.len() > before {
            self.bin.round += 1;
            self.after(self.delays.undo, Msg::ForgetRemoved(self.bin.round));
        }
    }

    /// The time to undo is over, unless something else was removed since.
    pub fn forget_removed_after(&mut self, round: u64) {
        if self.bin.round == round {
            self.forget_removed();
        }
    }

    pub fn forget_removed(&mut self) {
        let running = self.running.as_ref().map(|r| r.id);
        for taken in std::mem::take(&mut self.bin.taken) {
            // The running one is cleaned up once it has stopped.
            if let Taken::Queued(_, item) = taken
                && Some(item.id) != running
                && !matches!(item.state, ItemState::Done)
                && let Some(api) = self.site(item.site).map(|site| site.api.clone())
            {
                self.abandon(&api, &item.request());
            }
        }
    }

    /// Puts everything back where it was, as far as there still is such a place.
    pub fn undo_remove(&mut self) {
        let mut sites: HashSet<SiteId> = HashSet::new();
        let mut drafts = Vec::new();
        for taken in std::mem::take(&mut self.bin.taken).into_iter().rev() {
            match taken {
                Taken::Draft(at, mut draft) => {
                    // An answer that came in the meantime did not reach it.
                    for to in &mut draft.targets {
                        to.searching = false;
                    }
                    drafts.push(draft.id);
                    self.drafts.insert(at.min(self.drafts.len()), draft);
                }
                Taken::Queued(at, item) => {
                    if let Some(running) = &mut self.running
                        && running.id == item.id
                    {
                        running.stop = Some(Stop::Keep);
                    }
                    sites.insert(item.site);
                    let at = self.place_for(&item, at);
                    self.queue.insert(at, item);
                }
            }
        }
        for id in drafts {
            if let Some(index) = self.drafts.iter().position(|d| d.id == id) {
                self.find_mangas(index);
            }
        }
        for id in sites {
            self.check_queue_groups(id);
        }
    }

    /// The sites of a chapter follow each other in the queue, in the order of
    /// their ids, also when the queue has changed since.
    fn place_for(&self, item: &QueueItem, at: usize) -> usize {
        let same = |q: &QueueItem| q.chapter() == item.chapter();
        if let Some(last) = self.queue.iter().rposition(same) {
            let later = |q: &QueueItem| same(q) && q.id > item.id;
            return self.queue.iter().position(later).unwrap_or(last + 1);
        }
        let mut at = at.min(self.queue.len());
        while at > 0
            && at < self.queue.len()
            && self.queue[at - 1].chapter() == self.queue[at].chapter()
        {
            at += 1;
        }
        at
    }

    /// A removed chapter has stopped, or was finished before it could. Returns
    /// whether it can still be put back.
    pub fn removed_stopped(&mut self, id: ChapterId, result: Result<Uploaded>) -> bool {
        let Some(item) = self.bin.queued_mut(id) else {
            return false;
        };
        if let Ok(uploaded) = result {
            item.state = ItemState::Done;
            item.outcome = Some(uploaded);
        }
        true
    }

    pub fn removed_view(&self) -> Option<Removed> {
        let first = self.bin.taken.first()?;
        let name = match first {
            Taken::Draft(_, draft) => match (draft.series.trim(), draft.number.trim()) {
                ("", _) | (_, "") => "1 chapter".into(),
                (series, number) => format!("{series} chapter {number}"),
            },
            Taken::Queued(_, item) => format!("{} chapter {}", item.manga.title, item.number),
        };
        let chapters: HashSet<ChapterId> = self
            .bin
            .taken
            .iter()
            .map(|taken| match taken {
                Taken::Draft(_, draft) => draft.id,
                Taken::Queued(_, item) => item.chapter(),
            })
            .collect();
        // One site of a chapter that still goes to others.
        let mut queued = self.bin.queued();
        let site = queued.next().filter(|item| {
            let others = |q: &QueueItem| q.chapter() == item.chapter();
            self.bin.taken.len() == 1 && self.queue.iter().any(others)
        });
        Some(Removed {
            chapters: chapters.len(),
            name,
            site: site.map(|item| item.site),
        })
    }
}
