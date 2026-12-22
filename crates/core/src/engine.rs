//! The contract between the app window and the upload engine.
//!
//! The window sends [`Command`]s and draws the latest [`Snapshot`]; it holds no
//! upload state of its own. Commands return at once, work happens elsewhere.

use std::path::PathBuf;
use std::sync::Arc;

pub use real::{Config, Delays, OpenBrowser, RealEngine};

/// Identifies one chapter from the moment its folder is added until it is removed.
pub type ChapterId = u64;

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    SignIn,
    CancelSignIn,
    SignOut,
    /// Folders (or files) dropped on the window or chosen in a dialog.
    AddPaths(Vec<PathBuf>),
    /// Search titles for `chapter`; the answer arrives in [`Snapshot::search`].
    SearchManga(String),
    /// Applies to every listed chapter, so a whole series is corrected at once.
    SetManga(Vec<ChapterId>, MangaRef),
    /// The text as typed; an unusable one is kept and reported in `problems`.
    SetNumber(ChapterId, String),
    SetTitle(ChapterId, String),
    SetGroup(Vec<ChapterId>, i64),
    /// Moves drafts without problems into the queue; the others stay.
    Start(Vec<ChapterId>),
    /// Drops a draft, a waiting, failed or finished chapter. A running one is cancelled first.
    Remove(Vec<ChapterId>),
    Retry(Vec<ChapterId>),
    Pause,
    Resume,
    ClearFinished,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    pub account: Account,
    pub groups: Vec<GroupRef>,
    /// Whether `groups` is what the website or the cache said, so that an empty
    /// list means the account has no group.
    pub groups_known: bool,
    pub drafts: Vec<Draft>,
    /// In the order they are uploaded.
    pub queue: Vec<Queued>,
    pub paused: bool,
    pub search: Search,
    /// True while dropped folders are being read.
    pub scanning: bool,
    /// Something the person should know that belongs to no single chapter.
    pub notice: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub enum Account {
    /// Checking the stored sign-in at start.
    #[default]
    Loading,
    SignedOut {
        /// Why the last attempt or session ended, if there is something to say.
        reason: Option<String>,
    },
    /// Waiting for approval in the browser; the code is empty until known.
    SigningIn {
        code: String,
        url: String,
    },
    SignedIn {
        name: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MangaRef {
    pub id: String,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupRef {
    pub id: i64,
    pub name: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Search {
    pub query: String,
    pub busy: bool,
    pub results: Vec<MangaRef>,
    pub error: Option<String>,
}

/// A folder that was added but not started yet.
#[derive(Debug, Clone, PartialEq)]
pub struct Draft {
    pub id: ChapterId,
    pub folder: PathBuf,
    /// The series name read from the folders, also when no title matched.
    pub guessed_series: String,
    pub manga: MangaMatch,
    /// As typed or guessed, e.g. "12.5"; empty when nothing was found.
    pub number: String,
    pub title: String,
    pub group: Option<i64>,
    pub pages: usize,
    pub bytes: u64,
    /// Must be fixed before the chapter can start.
    pub problems: Vec<Problem>,
    /// Worth a look, such as skipped files.
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum MangaMatch {
    Searching,
    /// A confident match, or chosen by the person.
    Found(MangaRef),
    /// Close titles to choose from, best first; may be empty.
    Unsure(Vec<MangaRef>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Problem {
    NoManga,
    NoNumber,
    BadNumber,
    NoGroup,
    NoPages,
    Unreadable,
    /// The website already has this chapter from this group.
    AlreadyExists,
    /// Another draft or queued chapter has the same manga, number and group.
    Repeated,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Queued {
    pub id: ChapterId,
    pub folder: PathBuf,
    pub manga: MangaRef,
    pub number: String,
    pub title: String,
    pub group: String,
    pub pages: usize,
    pub state: QueuedState,
}

#[derive(Debug, Clone, PartialEq)]
pub enum QueuedState {
    Waiting,
    Processing {
        done: usize,
        total: usize,
    },
    Uploading {
        done: usize,
        total: usize,
    },
    /// The website is building the chapter.
    Finishing,
    Done,
    Failed {
        message: String,
        /// File names with their reasons, when single pages are to blame.
        pages: Vec<crate::PageFailure>,
        /// False when trying again cannot help without a change.
        can_retry: bool,
    },
}

/// Called from any thread with the newest state, at most about 20 times a second.
pub type OnChange = Arc<dyn Fn(Snapshot) + Send + Sync>;

pub trait Engine: Send + Sync {
    fn send(&self, command: Command);
    fn snapshot(&self) -> Snapshot;
}

mod actor;
mod db;
mod model;
mod names;
mod publish;
mod queue;
mod real;
mod scan;
