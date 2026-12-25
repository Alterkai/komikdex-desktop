//! The engine's own view of drafts and queued chapters, as kept on disk.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::engine::names::normalise;
use crate::engine::{ChapterId, Draft, MangaMatch, MangaRef, Problem, Queued, QueuedState};
use crate::error::PageFailure;
use crate::schedule::{Plan, Publish};
use crate::upload::{UploadRequest, Uploaded};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Manga {
    pub id: String,
    pub title: String,
}

impl From<MangaRef> for Manga {
    fn from(m: MangaRef) -> Self {
        Self {
            id: m.id,
            title: m.title,
        }
    }
}

impl Manga {
    pub fn to_ref(&self) -> MangaRef {
        MangaRef {
            id: self.id.clone(),
            title: self.title.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct DraftItem {
    pub id: ChapterId,
    pub folder: PathBuf,
    pub key: PathBuf,
    pub series: String,
    pub manga: Option<Manga>,
    #[serde(skip)]
    pub searching: bool,
    #[serde(skip)]
    pub suggestions: Vec<MangaRef>,
    #[serde(skip)]
    pub search_failed: bool,
    pub number: String,
    pub title: String,
    pub group: Option<i64>,
    pub pages: usize,
    pub bytes: u64,
    pub no_pages: bool,
    pub unreadable: bool,
    pub warnings: Vec<String>,
    // Not in 1.0.0.
    #[serde(default)]
    pub plan: Plan,
    /// Unix seconds, when chosen for this chapter alone.
    #[serde(default)]
    pub own_time: Option<i64>,
}

impl DraftItem {
    pub fn series_key(&self) -> String {
        normalise(&self.series)
    }

    /// What would be uploaded, once manga, number and group are all usable.
    pub fn target(&self) -> Option<Target> {
        Some(Target {
            manga: self.manga.as_ref()?.id.clone(),
            number: parse_number(&self.number)?,
            group: self.group?,
        })
    }

    pub fn view(&self, problems: Vec<Problem>, publish: Option<Publish>) -> Draft {
        Draft {
            id: self.id,
            folder: self.folder.clone(),
            guessed_series: self.series.clone(),
            manga: match &self.manga {
                Some(manga) => MangaMatch::Found(manga.to_ref()),
                None if self.searching => MangaMatch::Searching,
                None => MangaMatch::Unsure(self.suggestions.clone()),
            },
            number: self.number.clone(),
            title: self.title.clone(),
            group: self.group,
            pages: self.pages,
            bytes: self.bytes,
            plan: self.plan,
            publish,
            own_time: self.own_time.is_some(),
            problems,
            warnings: self.warnings.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Target {
    pub manga: String,
    pub number: f64,
    pub group: i64,
}

/// A finite number, not negative, with at most two decimals; "12,5" is fine.
pub(super) fn parse_number(text: &str) -> Option<f64> {
    let text = text.trim().replace(',', ".");
    let (whole, fraction) = text.split_once('.').unwrap_or((&text, "0"));
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !digits(whole) || !digits(fraction) || fraction.trim_end_matches('0').len() > 2 {
        return None;
    }
    text.parse().ok().filter(|n: &f64| n.is_finite())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) enum ItemState {
    Waiting,
    #[serde(skip)]
    Processing(usize, usize),
    #[serde(skip)]
    Uploading(usize, usize),
    #[serde(skip)]
    Finishing,
    Done,
    Failed {
        message: String,
        /// (file, reason)
        pages: Vec<(String, String)>,
        can_retry: bool,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct QueueItem {
    pub id: ChapterId,
    pub folder: PathBuf,
    pub key: PathBuf,
    pub manga: Manga,
    /// As confirmed, for showing.
    pub number: String,
    pub value: f64,
    pub title: String,
    pub group_id: i64,
    pub group: String,
    pub pages: usize,
    pub state: ItemState,
    // Not in 1.0.0, which only published at once.
    /// As asked for.
    #[serde(default)]
    pub publish: Publish,
    /// Once done, what became of it.
    #[serde(default)]
    pub outcome: Option<Uploaded>,
    /// It failed because the website has this chapter already.
    #[serde(default)]
    pub exists: bool,
}

impl QueueItem {
    pub fn target(&self) -> Target {
        Target {
            manga: self.manga.id.clone(),
            number: self.value,
            group: self.group_id,
        }
    }

    pub fn request(&self) -> UploadRequest {
        UploadRequest {
            folder: self.folder.clone(),
            manga_id: self.manga.id.clone(),
            group_id: self.group_id,
            number: self.value,
            title: Some(self.title.clone()).filter(|t| !t.trim().is_empty()),
            publish: self.publish,
        }
    }

    /// A running chapter is saved as waiting, so a restart continues it.
    pub fn saved(&self) -> Self {
        let mut item = self.clone();
        if !matches!(item.state, ItemState::Done | ItemState::Failed { .. }) {
            item.state = ItemState::Waiting;
        }
        item
    }

    pub fn view(&self) -> Queued {
        Queued {
            id: self.id,
            folder: self.folder.clone(),
            manga: self.manga.to_ref(),
            number: self.number.clone(),
            title: self.title.clone(),
            group: self.group.clone(),
            pages: self.pages,
            publish: self.outcome.map_or(self.publish, |o| o.publish),
            late: self.outcome.is_some_and(|o| o.late),
            exists: self.exists,
            state: match &self.state {
                ItemState::Waiting => QueuedState::Waiting,
                &ItemState::Processing(done, total) => QueuedState::Processing { done, total },
                &ItemState::Uploading(done, total) => QueuedState::Uploading { done, total },
                ItemState::Finishing => QueuedState::Finishing,
                ItemState::Done => QueuedState::Done,
                ItemState::Failed {
                    message,
                    pages,
                    can_retry,
                } => QueuedState::Failed {
                    message: message.clone(),
                    pages: pages
                        .iter()
                        .map(|(file, reason)| PageFailure {
                            file: file.clone(),
                            reason: reason.clone(),
                        })
                        .collect(),
                    can_retry: *can_retry,
                },
            },
        }
    }
}
