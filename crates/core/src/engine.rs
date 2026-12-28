//! The contract between the app window and the upload engine.
//!
//! The window sends [`Command`]s and draws the latest [`Snapshot`]; it holds no
//! upload state of its own. Commands return at once, work happens elsewhere.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

use crate::project::{Placement, Project, Promo, StageKind};
use crate::schedule::{Plan, Publish};

pub use crate::api::NewTitle;
pub use crate::library::auto::{
    AutoBackup, BackupPlan, BackupScope, BackupTrouble, DEFAULT_KEEP_DAYS, Every, MAX_KEEP_DAYS,
    MangaKey, SiteBackup,
};
pub(crate) use queue::is_offline;
pub use real::{Config, Delays, KeepAwake, OpenBrowser, RealEngine, SiteTokens};

/// Identifies one chapter from the moment its folder is added until it is removed.
/// In the queue every site a chapter goes to has its own.
pub type ChapterId = u64;

/// Identifies a site for as long as it is listed; never used again after that.
pub type SiteId = u32;

/// The site that is always there.
pub const KOMIKDEX: SiteId = 0;

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    SignIn(SiteId),
    CancelSignIn(SiteId),
    /// What waits for the site stays, until someone signs in again.
    SignOut(SiteId),
    /// Looks for our plugin at an address as typed, see [`Snapshot::adding`]. The
    /// sign-in begins at once when it is there.
    AddSite(String),
    /// Forgets [`Snapshot::adding`], and the answer if there is none yet.
    CloseAddSite,
    /// Signs out, and drops what is not on that site yet. Not for KomikDex.
    RemoveSite(SiteId),
    /// Folders (or files) dropped on the window or chosen in a dialog.
    AddPaths(Vec<PathBuf>),
    /// Whether these chapters go to a site as well. The last one stays.
    SetSite(Vec<ChapterId>, SiteId, bool),
    /// Search the titles of a site; the answer arrives in [`Snapshot::search`].
    SearchManga(SiteId, String),
    /// Applies to every listed chapter, so a whole series is corrected at once.
    SetManga(Vec<ChapterId>, SiteId, MangaRef),
    /// Starts [`Snapshot::adding_title`] over under this number: asks what the
    /// account may do on KomikDex, and looks the text up on AniList.
    OpenNewTitle(u64, String),
    /// A title, an AniList link or its number.
    LookUpTitle(String),
    /// Adds a title to KomikDex, which these chapters then get as if chosen.
    AddTitle(Vec<ChapterId>, Box<NewTitle>),
    /// The text as typed; an unusable one is kept and reported in `problems`.
    SetNumber(ChapterId, String),
    SetTitle(ChapterId, String),
    /// Only on KomikDex, as no other site has groups.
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
    /// Puts back what [`Snapshot::removed`] tells of.
    UndoRemove,
    Retry(Vec<ChapterId>),
    Pause,
    Resume,
    ClearFinished,
    /// Fetches [`Snapshot::library`]; also refreshes one that is there.
    LoadLibrary,
    SetBackupFolder(PathBuf),
    /// When backups start by themselves, and how long old versions stay.
    SetBackupPlan(BackupPlan),
    /// Copies what the backup folder does not have yet.
    StartBackup(Vec<MangaKey>),
    /// Backs up without ticking: all of it, or what is of the account's groups.
    StartBackupOf(BackupScope),
    /// The question about the backup network was shown.
    NetworkAsked,
    /// Looks for chapters of these KomikDex mangas whose files are gone.
    CheckMissing(Vec<String>),
    /// Puts back from the backup what the last check found.
    RepairMissing,
    /// Whether to tell KomikDex what this computer holds; no takes it back.
    AnswerNetwork(bool),
    /// What to do when an admin asks for lost images that are saved here.
    SetSends(Sends),
    /// Whether to send the lost images of these chapters that were asked for.
    AnswerRequests(Vec<String>, bool),
    /// Manga ids, as below of KomikDex. Replaces heavy pages on the website with smaller ones.
    StartOptimize(Vec<String>),
    /// How later optimising converts pages; ignored while one runs.
    SetOptimizeSettings(OptimizeSettings),
    /// Whether optimising uses the whole processor; also changes a job that runs.
    SetAllThreads(bool),
    /// WebP quality of the chapters prepared from now on; `None` for the website's own.
    SetUploadQuality(Option<u8>),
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
    /// Lists chapters of a backup that their websites no longer have as drafts.
    RestoreBackup(PathBuf),
    /// Chapter id. Puts back the pages that an optimisation replaced.
    RestoreImages(String),
    /// Shows the pages of a chapter, see [`Snapshot::viewing`].
    OpenViewer(ViewSource),
    /// The parts of it that the window shows now.
    ViewPages(ViewWant),
    /// Stops all work for it.
    CloseViewer,
    /// Leaves [`Site::outdated`] and asks those servers once more.
    CheckVersion,
    /// The window is in front again: what the account may do may have changed.
    /// Asked of KomikDex at most once per [`Delays::recheck`].
    CheckAccount,
    /// Fetches the installer of [`Snapshot::update`].
    DownloadUpdate,
    CancelUpdate,
    /// Starts the downloaded installer, after which the app has to close.
    InstallUpdate,
    /// The folder that holds the titles people work on.
    SetProjectFolder(PathBuf),
    /// Looks at it again.
    ReadProject,
    /// Whether to leave the page out of the window.
    HideProject(bool),
    /// Which version of a step counts, where there are several.
    PickVersion {
        /// The folder.
        title: PathBuf,
        /// Its key.
        chapter: String,
        kind: StageKind,
        path: PathBuf,
    },
    /// By title folder and key: lists what is finished as drafts.
    PrepareChapters(Vec<(PathBuf, String)>),
    /// In the text and names of the translations, of one title if given.
    SearchTranslations {
        query: String,
        title: Option<String>,
    },
    /// Pictures to put into chapters that are uploaded from now on.
    AddPromos(Vec<PathBuf>),
    /// Changes the one with the same id.
    SetPromo(Promo),
    RemovePromo(u64),
    SetPlacement(Placement),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    /// KomikDex first, then the others in the order they were added.
    pub sites: Vec<Site>,
    pub adding: Adding,
    pub drafts: Vec<Draft>,
    /// In the order they are uploaded; the sites of one chapter together.
    pub queue: Vec<Queued>,
    /// `None` while uploads use the website's own WebP quality.
    pub upload_quality: Option<u8>,
    /// What was removed a moment ago.
    pub removed: Option<Removed>,
    pub paused: bool,
    pub search: Search,
    pub adding_title: AddingTitle,
    /// Ids of KomikDex titles that staff did not review yet, as far as seen.
    pub unreviewed: BTreeSet<String>,
    /// True while dropped folders are being read.
    pub scanning: bool,
    /// Something the person should know that belongs to no single chapter.
    pub notice: Option<String>,
    /// Of all sites together. Only KomikDex can have smaller pages.
    pub library: Library,
    /// A newer version that was published.
    pub update: Option<Update>,
    /// The chapter whose pages are being looked at.
    pub viewing: Option<Viewing>,
    pub project: Project,
}

impl Default for Snapshot {
    fn default() -> Self {
        Self {
            sites: vec![Site::komikdex()],
            adding: Adding::default(),
            drafts: Vec::new(),
            queue: Vec::new(),
            upload_quality: None,
            removed: None,
            paused: false,
            search: Search::default(),
            adding_title: AddingTitle::default(),
            unreviewed: BTreeSet::new(),
            scanning: false,
            notice: None,
            library: Library::default(),
            update: None,
            viewing: None,
            project: Project::default(),
        }
    }
}

impl Snapshot {
    pub fn site(&self, id: SiteId) -> Option<&Site> {
        self.sites.iter().find(|site| site.id == id)
    }

    pub fn komikdex(&self) -> &Site {
        &self.sites[0]
    }
}

/// Somewhere chapters go, with everything that is separate from other sites.
#[derive(Debug, Clone, PartialEq)]
pub struct Site {
    pub id: SiteId,
    /// Such as "KomikDex", or how a WordPress site calls itself.
    pub name: String,
    /// Such as "situs.com".
    pub address: String,
    /// It has no groups, and chapters are looked after elsewhere.
    pub wordpress: bool,
    pub account: Account,
    pub groups: Vec<GroupRef>,
    /// Whether `groups` is what the website or the cache said, so that an empty
    /// list means the account has no group.
    pub groups_known: bool,
    /// The connection is lost; it is tried again without being asked.
    pub offline: bool,
    /// The server no longer accepts this version: nothing is sent to it, and
    /// what was running waits.
    pub outdated: Option<Outdated>,
    /// An admin uses the rights of another role. Only on KomikDex.
    pub view_as: Option<ViewAs>,
}

/// Only the website can end it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewAs {
    /// Of the role.
    pub label: String,
    /// Unix seconds; `None` when the server's text could not be read.
    pub until: Option<i64>,
}

impl Site {
    /// Before anything is known about it.
    pub fn komikdex() -> Self {
        Self {
            id: KOMIKDEX,
            name: "KomikDex".into(),
            address: "komikdex.net".into(),
            wordpress: false,
            account: Account::Loading,
            groups: Vec::new(),
            groups_known: false,
            offline: false,
            outdated: None,
            view_as: None,
        }
    }

    pub fn signed_in(&self) -> bool {
        matches!(self.account, Account::SignedIn { .. })
    }
}

/// The latest [`Command::AddSite`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Adding {
    /// As typed.
    pub address: String,
    pub busy: bool,
    pub error: Option<String>,
    /// It is in [`Snapshot::sites`] now.
    pub added: Option<SiteId>,
}

/// Can still be put back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Removed {
    pub chapters: usize,
    /// Of the first one, such as "Judul Manga chapter 12".
    pub name: String,
    /// Only this site of a chapter that still goes to others.
    pub site: Option<SiteId>,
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
    pub site: SiteId,
    pub query: String,
    pub busy: bool,
    pub results: Vec<MangaRef>,
    pub error: Option<String>,
}

/// The latest [`Command::OpenNewTitle`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AddingTitle {
    pub round: u64,
    pub access: AccessState,
    pub lookup: Lookup,
    pub saving: bool,
    pub problem: Option<SaveProblem>,
    /// The title is there and the chapters have it.
    pub added: bool,
}

/// Whether the account may add titles.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum AccessState {
    #[default]
    Checking,
    No,
    /// Staff: a new title is public at once.
    Direct,
    /// For one of these groups, and staff review it.
    Groups(Vec<GroupRef>),
    Failed(String),
}

/// The latest [`Command::LookUpTitle`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Lookup {
    pub query: String,
    pub busy: bool,
    pub results: Vec<TitleInfo>,
    pub error: Option<String>,
}

/// A title as AniList has it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TitleInfo {
    pub anilist_id: Option<i64>,
    pub mal_id: Option<i64>,
    pub title: String,
    pub alternative_titles: Vec<String>,
    pub synopsis: String,
    pub genres: Vec<String>,
    /// "ONGOING", "COMPLETED", "HIATUS" or "CANCELLED".
    pub status: Option<String>,
    /// Such as "Manhwa"; may be empty.
    pub kind: String,
    pub year: Option<i32>,
    pub authors: Vec<String>,
    /// Its page on AniList.
    pub url: String,
    /// KomikDex has it already.
    pub existing: Option<MangaRef>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SaveProblem {
    pub message: String,
    /// The title may have been made all the same.
    pub unsure: bool,
}

/// A folder that was added but not started yet.
#[derive(Debug, Clone, PartialEq)]
pub struct Draft {
    pub id: ChapterId,
    pub folder: PathBuf,
    /// The series name read from the folders, also when no title matched.
    pub guessed_series: String,
    /// The sites it goes to, in the order of [`Snapshot::sites`]; never empty.
    pub targets: Vec<DraftTarget>,
    /// As typed or guessed, e.g. "12.5"; empty when nothing was found.
    pub number: String,
    pub title: String,
    pub pages: usize,
    /// Promotion and credit pages it gets besides.
    pub extras: usize,
    pub bytes: u64,
    /// The same for the whole series.
    pub plan: Plan,
    /// What the plan means for this chapter; `None` when it gives no time, as
    /// without a usable number.
    pub publish: Option<Publish>,
    /// The time was chosen for this chapter alone.
    pub own_time: bool,
    /// Of its first page, once that was read.
    pub thumb: Option<Thumb>,
    /// Must be fixed before the chapter can start, on any of its sites.
    pub problems: Vec<Problem>,
    /// Worth a look, such as skipped files.
    pub warnings: Vec<String>,
}

impl Draft {
    pub fn target(&self, site: SiteId) -> Option<&DraftTarget> {
        self.targets.iter().find(|target| target.site == site)
    }
}

/// One site a draft goes to.
#[derive(Debug, Clone, PartialEq)]
pub struct DraftTarget {
    pub site: SiteId,
    pub manga: MangaMatch,
    pub group: Option<i64>,
    /// Those of this site alone. [`Problem::AlreadyExists`] is no problem of the
    /// draft while another site lacks the chapter: this one is then left out.
    pub problems: Vec<Problem>,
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
    /// Nobody is signed in there.
    SignedOut,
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
    /// The same for one chapter on every site.
    pub chapter: ChapterId,
    pub site: SiteId,
    pub folder: PathBuf,
    pub manga: MangaRef,
    pub number: String,
    pub title: String,
    /// Empty where there are no groups.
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
    /// Those of one site together, by title.
    pub mangas: Vec<LibraryManga>,
    /// Their chapters, by site, manga and number.
    pub chapters: Arc<Vec<LibraryEntry>>,
    /// Whether this account may replace pages.
    pub can_optimize: bool,
    pub settings: OptimizeSettings,
    /// Optimising uses every thread of the processor instead of leaving some.
    pub all_threads: bool,
    pub preview: Preview,
    pub estimate: Estimate,
    pub backup_folder: Option<PathBuf>,
    /// The running job, or the last one until another starts.
    pub job: Option<LibraryJob>,
    /// Chapters optimised from this computer, newest first.
    pub optimized: Vec<OptimizedChapter>,
    /// Backups that start by themselves.
    pub auto: AutoBackup,
    /// `None` where there is no backup network to speak of.
    pub network: Option<Network>,
    /// `None` where the website cannot take back missing files.
    pub repair: Option<RepairState>,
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

/// A page before and after, both in the old page's pixels.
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
    /// The place in the crop that shows most, to look at first.
    pub middle: (u32, u32),
}

#[derive(Debug, PartialEq)]
pub struct SampleSide {
    pub bytes: u64,
    /// Of the whole page.
    pub width: u32,
    pub height: u32,
    pub crop_width: u32,
    pub crop_height: u32,
    /// RGB, row by row: the whole width, and all of a page that is not very long.
    pub crop: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LibraryManga {
    pub site: SiteId,
    pub id: String,
    pub title: String,
    pub chapters: usize,
    pub pages: usize,
    /// Chapters the backup folder holds in their present version.
    pub backed_up: usize,
    /// Pages that may shrink, without those already found not worth it.
    pub heavy_pages: usize,
}

/// A chapter of a [`LibraryManga`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LibraryEntry {
    pub site: SiteId,
    pub manga: String,
    pub id: String,
    pub number: f64,
    /// Empty where there are no groups.
    pub group: String,
    pub pages: usize,
    /// The backup folder holds its present version.
    pub backed_up: bool,
    /// Of a group the account is a member of.
    pub mine: bool,
}

impl LibraryManga {
    pub fn key(&self) -> MangaKey {
        MangaKey {
            site: self.site,
            id: self.id.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryJobKind {
    Backup,
    Optimize,
    /// Looking for missing files.
    Check,
    /// Putting them back.
    Repair,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LibraryJob {
    pub kind: LibraryJobKind,
    pub sites: Vec<SiteId>,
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
    pub steps: JobSteps,
    pub failures: Vec<LibraryFailure>,
}

/// What the last check for missing files found.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RepairState {
    /// A check has run.
    pub checked: bool,
    /// Chapters that lack files.
    pub chapters: usize,
    pub images: usize,
    /// Of those images, the ones a backup can give back.
    pub usable: usize,
}

/// Optimise: how many pages are at each step right now.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct JobSteps {
    pub fetching: usize,
    pub converting: usize,
    /// Converted but not on the website yet, those being sent among them.
    pub ready: usize,
    pub sending: usize,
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
    /// A whole site was left, and `chapter` is its name.
    pub site: bool,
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

/// A small picture for a list, 3 wide to 4 high.
#[derive(Clone)]
pub struct Thumb {
    pub width: u32,
    pub height: u32,
    /// RGB, row by row.
    pub pixels: Arc<Vec<u8>>,
}

impl std::fmt::Debug for Thumb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Thumb({}x{})", self.width, self.height)
    }
}

impl PartialEq for Thumb {
    /// The same pixels are the same allocation.
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.pixels, &other.pixels)
    }
}

/// What [`Command::OpenViewer`] shows.
#[derive(Debug, Clone, PartialEq)]
pub enum ViewSource {
    /// A folder that is (about to be) uploaded, with a heading for it.
    Folder { folder: PathBuf, title: String },
    /// A chapter on a website; files of the backup folder are used where it has
    /// the same ones.
    Chapter {
        site: SiteId,
        id: String,
        title: String,
    },
}

/// Rows of a tile; see [`ViewTile`].
pub const TILE: u32 = 1024;

pub use crate::library::network::{Network, Request, Sends};
pub use crate::library::viewer::{shown_height, shown_width};

/// What the window shows of a chapter.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ViewWant {
    /// The widest a page is shown, in pixels.
    pub width: u32,
    /// (page, tile), the most important first.
    pub tiles: Vec<(usize, u32)>,
}

/// The latest [`Command::OpenViewer`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Viewing {
    /// Goes up with every chapter opened.
    pub round: u64,
    pub title: String,
    /// The list of pages is not there yet.
    pub busy: bool,
    pub error: Option<String>,
    /// In reading order, which is that of an upload.
    pub pages: Arc<Vec<ViewPage>>,
    /// Of the parts asked for, what is ready.
    pub tiles: Arc<Vec<ViewTile>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewPage {
    /// The file name.
    pub name: String,
    /// Upright width and height; unknown until a page is downloaded.
    pub size: Option<(u32, u32)>,
    /// Why it cannot be shown.
    pub problem: Option<String>,
}

/// [`TILE`] rows, or what is left, of a page scaled to the width it is shown at.
#[derive(Debug, Clone)]
pub struct ViewTile {
    pub page: usize,
    /// Counted from the top.
    pub tile: u32,
    /// Also that of the whole page.
    pub width: u32,
    pub height: u32,
    /// RGB, row by row.
    pub pixels: Arc<Vec<u8>>,
}

impl PartialEq for ViewTile {
    /// The same pixels are the same allocation; comparing them would take long.
    fn eq(&self, other: &Self) -> bool {
        (self.page, self.tile) == (other.page, other.tile)
            && Arc::ptr_eq(&self.pixels, &other.pixels)
    }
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
pub(crate) mod names;
mod network;
mod project;
mod publish;
mod queue;
pub(crate) mod real;
mod removed;
mod scan;
pub(crate) mod sites;
mod timing;
mod titles;
mod updates;
mod viewer;
