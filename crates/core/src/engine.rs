//! The contract between the app window and the upload engine.
//!
//! The window sends [`Command`]s and draws the latest [`Snapshot`]; it holds no
//! upload state of its own. Commands return at once, work happens elsewhere.

use std::path::PathBuf;
use std::sync::Arc;

use crate::schedule::{Plan, Publish};

pub use crate::library::auto::{
    AutoBackup, BackupPlan, BackupTrouble, DEFAULT_KEEP_DAYS, Every, MAX_KEEP_DAYS,
};
pub(crate) use queue::is_offline;
pub use real::{Config, Delays, KeepAwake, OpenBrowser, RealEngine};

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
    /// When these chapters appear on the website; forgets their own times.
    SetPlan(Vec<ChapterId>, Plan),
    /// Its own time (Unix seconds) instead of the one its plan gives; `None` follows
    /// the plan again.
    SetTime(ChapterId, Option<i64>),
    /// Moves drafts without problems into the queue; the others stay.
    Start(Vec<ChapterId>),
    /// Drops a draft, a waiting, failed or finished chapter. A running one is cancelled first.
    Remove(Vec<ChapterId>),
    Retry(Vec<ChapterId>),
    Pause,
    Resume,
    ClearFinished,
    /// Fetches [`Snapshot::library`]; also refreshes one that is there.
    LoadLibrary,
    SetBackupFolder(PathBuf),
    /// When backups start by themselves, and how long old versions stay.
    SetBackupPlan(BackupPlan),
    /// Manga ids. Copies what the backup folder does not have yet.
    StartBackup(Vec<String>),
    /// Manga ids. Replaces heavy pages on the website with smaller ones.
    StartOptimize(Vec<String>),
    /// How later optimising converts pages; ignored while one runs.
    SetOptimizeSettings(OptimizeSettings),
    /// Tries settings on one heavy page of these manga ids, changing nothing.
    /// Another number shows another page.
    PreviewOptimize {
        mangas: Vec<String>,
        settings: OptimizeSettings,
        nth: usize,
    },
    /// Works out how much smaller the heavy pages of these manga ids would get
    /// under each of the settings, from a few of them.
    EstimateOptimize {
        mangas: Vec<String>,
        tries: Vec<OptimizeSettings>,
    },
    /// Stops after the current page; what is done stays done.
    StopLibraryJob,
    /// Lists chapters of a backup that the website no longer has as drafts.
    RestoreBackup(PathBuf),
    /// Chapter id. Puts back the pages that an optimisation replaced.
    RestoreImages(String),
    /// Leaves [`Snapshot::outdated`] and asks the server once more.
    CheckVersion,
    /// Fetches the installer of [`Snapshot::update`].
    DownloadUpdate,
    CancelUpdate,
    /// Starts the downloaded installer, after which the app has to close.
    InstallUpdate,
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
    pub library: Library,
    /// The server no longer accepts this version: nothing is sent to it, and
    /// what was running waits.
    pub outdated: Option<Outdated>,
    /// A newer version that was published.
    pub update: Option<Update>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Outdated {
    /// The oldest version the server accepts, when it says.
    pub min_version: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Update {
    /// Such as "1.2.0".
    pub version: String,
    /// The release on GitHub.
    pub page: String,
    /// The app can install it itself; otherwise only the page is offered.
    pub installable: bool,
    pub state: UpdateState,
}

#[derive(Debug, Clone, PartialEq)]
pub enum UpdateState {
    Available,
    Downloading {
        percent: u8,
    },
    /// Downloaded and checked.
    Ready,
    Installing,
    /// The installer runs and waits for the app to close.
    Launched,
    Failed(String),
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
    /// The same for the whole series.
    pub plan: Plan,
    /// What the plan means for this chapter; `None` when it gives no time, as
    /// without a usable number.
    pub publish: Option<Publish>,
    /// The time was chosen for this chapter alone.
    pub own_time: bool,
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
    /// Its time to appear has passed.
    TimePassed,
    /// Further ahead than the website allows.
    TimeTooFar,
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
    /// As asked for; once done, what became of it.
    pub publish: Publish,
    /// Published at once because its time had come before it was sent.
    pub late: bool,
    /// Failed because the website has it already, maybe as a draft that is not listed.
    pub exists: bool,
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

/// The chapters on the website that this account may back up.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Library {
    /// False until the first answer for this account.
    pub loaded: bool,
    pub busy: bool,
    pub error: Option<String>,
    /// By title.
    pub mangas: Vec<LibraryManga>,
    /// Whether this account may replace pages.
    pub can_optimize: bool,
    pub settings: OptimizeSettings,
    pub preview: Preview,
    pub estimate: Estimate,
    pub backup_folder: Option<PathBuf>,
    /// The running job, or the last one until another starts.
    pub job: Option<LibraryJob>,
    /// Chapters optimised from this computer, newest first.
    pub optimized: Vec<OptimizedChapter>,
    /// Backups that start by themselves.
    pub auto: AutoBackup,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum OptimizeFormat {
    /// Lossy WebP.
    #[default]
    Webp,
    /// Lossless WebP; `quality` below 100 rounds colours off first.
    WebpLossless,
}

/// How heavy pages are converted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OptimizeSettings {
    pub format: OptimizeFormat,
    /// [`Self::MIN_QUALITY`] to 100.
    pub quality: u8,
    /// Shades of gray a black and white page keeps, 2 to 256; 0 leaves it as it
    /// is. Coloured pages never change.
    pub grays: u16,
    /// Wider pages are scaled down to this; 0 leaves it to the website's limit.
    pub max_width: u32,
    /// Percent a page has to shrink to be replaced.
    pub min_saving: u8,
}

impl OptimizeSettings {
    pub const MIN_QUALITY: u8 = 30;
}

impl Default for OptimizeSettings {
    fn default() -> Self {
        Self {
            format: OptimizeFormat::Webp,
            quality: 82,
            grays: 32,
            max_width: 0,
            min_saving: 25,
        }
    }
}

/// The latest [`Command::PreviewOptimize`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Preview {
    pub busy: bool,
    pub error: Option<String>,
    pub sample: Option<Arc<Sample>>,
}

/// The latest [`Command::EstimateOptimize`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Estimate {
    pub mangas: Vec<String>,
    pub tries: Vec<OptimizeSettings>,
    /// Heavy pages of those mangas.
    pub heavy_pages: usize,
    pub busy: bool,
    pub error: Option<String>,
    /// Pages looked at; 0 until there is an answer.
    pub sampled: usize,
    /// All heavy pages together, in bytes.
    pub before: u64,
    /// The same under each of `tries`.
    pub after: Vec<u64>,
    /// How alike the pages would look under each of `tries`, going by the worst
    /// one looked at: 1000 is no difference at all.
    pub likeness: Vec<u16>,
}

/// The same part of a page before and after, in the old page's pixels.
#[derive(Debug, PartialEq)]
pub struct Sample {
    /// Such as "Judul Manga chapter 12, halaman 3".
    pub page: String,
    pub settings: OptimizeSettings,
    pub before: SampleSide,
    pub after: SampleSide,
    /// Whether an optimisation with these settings would replace the page.
    pub replaces: bool,
    /// Files the page becomes; more than one when it is a long strip.
    pub slices: usize,
}

#[derive(Debug, PartialEq)]
pub struct SampleSide {
    pub bytes: u64,
    /// Of the whole page.
    pub width: u32,
    pub height: u32,
    pub crop_width: u32,
    pub crop_height: u32,
    /// RGB, row by row.
    pub crop: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LibraryManga {
    pub id: String,
    pub title: String,
    pub chapters: usize,
    pub pages: usize,
    /// Chapters the backup folder holds in their present version.
    pub backed_up: usize,
    /// Pages that may shrink, without those already found not worth it.
    pub heavy_pages: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryJobKind {
    Backup,
    Optimize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LibraryJob {
    pub kind: LibraryJobKind,
    pub state: LibraryJobState,
    pub chapters_done: usize,
    pub chapters_total: usize,
    /// Such as "Judul Manga chapter 12".
    pub current: String,
    /// Of all its chapters together.
    pub pages_done: usize,
    pub pages_total: usize,
    /// Backup: bytes copied. Optimise: bytes saved.
    pub bytes: u64,
    pub failures: Vec<LibraryFailure>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum LibraryJobState {
    Running,
    /// Goes on by itself; the text says what it waits for.
    Waiting(String),
    Finished,
    Stopped,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LibraryFailure {
    pub chapter: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OptimizedChapter {
    pub id: String,
    pub manga: String,
    pub number: String,
    pub pages: usize,
    pub saved: u64,
    /// Until when (Unix seconds) the old pages can be put back.
    pub restorable_until: u64,
    /// The old pages are being put back.
    pub restoring: bool,
}

/// Called from any thread with the newest state, at most about 20 times a second.
pub type OnChange = Arc<dyn Fn(Snapshot) + Send + Sync>;

pub trait Engine: Send + Sync {
    fn send(&self, command: Command);
    fn snapshot(&self) -> Snapshot;
}

mod actor;
mod auto;
mod db;
mod library;
mod model;
mod names;
mod publish;
mod queue;
pub(crate) mod real;
mod scan;
mod timing;
mod updates;
