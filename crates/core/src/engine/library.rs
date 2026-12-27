//! The actor's side of the library: what the window sees of it, and starting the
//! jobs that run beside the actor (see [`crate::library`]).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::api::{LibraryData, Restored};
use crate::engine::actor::{Actor, Msg as ActorMsg};
use crate::engine::auto::Auto;
use crate::engine::scan::{self, Scanned};
use crate::engine::sites::KOMIKDEX_NAME;
use crate::engine::{
    BackupScope, Estimate, JobSteps, KOMIKDEX, Library, LibraryEntry, LibraryFailure, LibraryJob,
    LibraryJobKind, LibraryJobState, LibraryManga, MangaKey, OptimizeSettings, OptimizedChapter,
    Preview, RepairState, SiteId,
};
use crate::error::{Error, Result};
use crate::library::estimate::{self, Measured};
use crate::library::optimize::{Optimize, Pace};
use crate::library::preview::{self, Failure};
use crate::library::repair::{self, Gap};
use crate::library::restore;
use crate::library::store::{LibraryStore, Skip, tried_under};
use crate::library::{
    self, Job, Report, Reporter, Step, UNSUPPORTED, backup, index, manifest, versions,
};
use crate::site;

/// By [`site::home`], then chapter id: the versions the backup folder holds
/// completely.
type Backed = HashMap<String, HashMap<String, HashSet<String>>>;

pub(super) enum Msg {
    /// With the ids of the account's own groups.
    Loaded(
        SiteId,
        u64,
        Result<(LibraryData, HashSet<i64>)>,
        Option<String>,
    ),
    Indexed(PathBuf, Backed),
    /// Whether the website knows of missing files, for this sign-in.
    Repairable(u64, bool),
    Report(u64, Report),
    Done(u64, Result<()>),
    Restored(Restoring),
    ImagesRestored(u64, String, Result<Restored>),
    MangaGone(SiteId, String),
    Previewed(u64, preview::Outcome),
    Estimated(u64, std::result::Result<Measured, Failure>),
    /// Wakes the actor, which then sees whether a backup has to start by itself.
    BackupCheck,
}

struct Active {
    id: u64,
    cancel: CancellationToken,
    /// Stops only what it does for that site.
    sites: HashMap<SiteId, CancellationToken>,
    /// A backup got through with one.
    any_done: bool,
}

/// What one website has.
#[derive(Default)]
struct Shelf {
    data: Option<LibraryData>,
    /// Ids of the groups the account is a member of.
    mine: HashSet<i64>,
    error: Option<String>,
    /// The load under way.
    load: Option<u64>,
}

/// What is to be restored from a backup.
pub(super) struct Restoring {
    /// Per site, with the session it was asked in.
    sites: Vec<(SiteId, u64, Result<Scanned>)>,
    /// Sites in the backup that nobody is signed in to here.
    left: Vec<String>,
}

pub(super) struct LibraryState {
    store: LibraryStore,
    /// The window asked at least once, so each new sign-in loads it.
    wanted: bool,
    shelves: HashMap<SiteId, Shelf>,
    error: Option<String>,
    loads: u64,
    folder: Option<PathBuf>,
    backed: Backed,
    mangas: Vec<LibraryManga>,
    chapters: Arc<Vec<LibraryEntry>>,
    optimized: Vec<OptimizedChapter>,
    restoring: HashSet<String>,
    /// Whether the website knows of missing files; `None` while not asked.
    repairable: Option<bool>,
    /// What the last check found.
    gaps: Vec<Gap>,
    checked: bool,
    job: Option<LibraryJob>,
    /// The task of a job, until it has ended.
    active: Option<Active>,
    jobs: u64,
    settings: OptimizeSettings,
    all_threads: bool,
    /// The pace of the job that optimises.
    pace: Option<Arc<Pace>>,
    preview: Preview,
    /// Only the newest preview counts; the others are cancelled.
    previews: (u64, CancellationToken),
    preview_page: preview::Kept,
    estimate: Estimate,
    /// As for previews.
    estimates: (u64, CancellationToken),
    pub auto: Auto,
}

impl LibraryState {
    pub fn store(&self) -> &LibraryStore {
        &self.store
    }

    /// The website where pages can be made smaller.
    fn komikdex(&self) -> Option<&LibraryData> {
        self.shelves.get(&KOMIKDEX)?.data.as_ref()
    }

    pub fn backup_folder(&self) -> Option<PathBuf> {
        self.folder.clone()
    }

    pub fn clear_error(&mut self, site: SiteId) {
        self.error = None;
        if let Some(shelf) = self.shelves.get_mut(&site) {
            shelf.error = None;
        }
    }

    pub fn open(data_dir: &Path) -> Result<Self> {
        let store = LibraryStore::open(data_dir)?;
        let folder = store.backup_folder()?;
        let optimized = store.optimized()?;
        let settings = store.optimize_settings()?;
        let all_threads = store.all_threads()?;
        let auto = Auto::open(&store)?;
        Ok(Self {
            store,
            wanted: false,
            shelves: HashMap::new(),
            error: None,
            loads: 0,
            folder,
            backed: Backed::new(),
            mangas: Vec::new(),
            chapters: Arc::default(),
            optimized,
            restoring: HashSet::new(),
            repairable: None,
            gaps: Vec::new(),
            checked: false,
            job: None,
            active: None,
            jobs: 0,
            settings,
            all_threads,
            pace: None,
            preview: Preview::default(),
            previews: (0, CancellationToken::new()),
            preview_page: preview::Kept::default(),
            estimate: Estimate::default(),
            estimates: (0, CancellationToken::new()),
            auto,
        })
    }
}

fn scan_backed(folder: &Path) -> Backed {
    let sites = index::scan(folder).sites.into_iter();
    sites
        .map(|(home, index)| (home, index.versions()))
        .collect()
}

fn writable(folder: &Path) -> bool {
    let probe = folder.join(manifest::temp_name());
    let written = folder.is_dir() && std::fs::write(&probe, b"ok").is_ok();
    let _ = std::fs::remove_file(probe);
    written
}

fn load_error(error: &Error) -> String {
    match error {
        Error::Server { status: 404, .. } => UNSUPPORTED.into(),
        _ => error.message(),
    }
}

struct NewJob {
    id: u64,
    /// Stops it for all sites.
    cancel: CancellationToken,
    jobs: Vec<(SiteId, String, Job)>,
}

impl Actor {
    pub fn library_busy(&self) -> bool {
        self.library.active.is_some()
    }

    pub fn tell_uploading(&self) {
        let busy = self.running.is_some();
        self.uploading
            .send_if_modified(|was| std::mem::replace(was, busy) != busy);
    }

    /// Why a list could not be loaded, with the site where there are others.
    fn library_error(&self) -> Option<String> {
        let state = &self.library;
        if state.error.is_some() {
            return state.error.clone();
        }
        let used = self.sites.iter().filter(|site| site.signed_in()).count();
        let errors = self.sites.iter().filter_map(|site| {
            let error = state.shelves.get(&site.id)?.error.as_ref()?;
            Some(match used > 1 {
                true => format!("{}: {error}", site.title()),
                false => error.clone(),
            })
        });
        let errors: Vec<String> = errors.collect();
        (!errors.is_empty()).then(|| errors.join(" "))
    }

    pub fn library_view(&self) -> Library {
        let state = &self.library;
        let signed_in = self.komikdex().signed_in();
        let mut optimized = match signed_in {
            true => state.optimized.clone(),
            false => Vec::new(),
        };
        for chapter in &mut optimized {
            chapter.restoring = state.restoring.contains(&chapter.id);
        }
        let mut shelves = state.shelves.values();
        Library {
            loaded: shelves.clone().any(|shelf| shelf.data.is_some()),
            busy: shelves.any(|shelf| shelf.load.is_some()),
            error: self.library_error(),
            mangas: state.mangas.clone(),
            chapters: state.chapters.clone(),
            can_optimize: state.komikdex().is_some_and(|d| d.can_optimize),
            settings: state.settings,
            all_threads: state.all_threads,
            preview: state.preview.clone(),
            estimate: state.estimate.clone(),
            backup_folder: state.folder.clone(),
            job: state.job.clone(),
            optimized,
            auto: self.auto_view(),
            network: self.network.view.clone(),
            repair: (state.repairable == Some(true)).then(|| RepairState {
                checked: state.checked,
                chapters: state.gaps.len(),
                images: state.gaps.iter().map(|gap| gap.images).sum(),
                usable: state.gaps.iter().map(|gap| gap.usable).sum(),
            }),
        }
    }

    /// Counts per manga, after anything they are made of has changed.
    fn recount(&mut self) {
        let state = &mut self.library;
        match state.store.optimized() {
            Ok(optimized) => state.optimized = optimized,
            Err(error) => self.notice = Some(error.message()),
        }
        let rules = state.store.rules_version().unwrap_or_default();
        let tried = tried_under(&rules, &state.settings);
        let skipped = state.store.skip_counts(&tried).unwrap_or_default();
        state.mangas.clear();
        let mut chapters = Vec::new();
        for site in &self.sites {
            let shelf = state.shelves.get(&site.id);
            let Some(data) = shelf.and_then(|shelf| shelf.data.as_ref()) else {
                continue;
            };
            let backed = state.backed.get(&site::home(site.api.base().as_str()));
            let mut mangas: Vec<LibraryManga> = data
                .mangas
                .iter()
                .map(|m| LibraryManga {
                    site: site.id,
                    id: m.id.clone(),
                    title: m.title.clone(),
                    chapters: 0,
                    pages: 0,
                    backed_up: 0,
                    heavy_pages: 0,
                })
                .collect();
            let places: HashMap<&str, usize> = data
                .mangas
                .iter()
                .enumerate()
                .map(|(i, m)| (m.id.as_str(), i))
                .collect();
            for chapter in &data.chapters {
                let Some(&at) = places.get(chapter.manga_id.as_str()) else {
                    continue;
                };
                let manga = &mut mangas[at];
                manga.chapters += 1;
                manga.pages += chapter.pages;
                let versions = backed.and_then(|backed| backed.get(&chapter.id));
                let backed_up = versions.is_some_and(|v| v.contains(&chapter.version));
                manga.backed_up += usize::from(backed_up);
                let group = data.groups.iter().find(|g| Some(g.id) == chapter.group_id);
                chapters.push(LibraryEntry {
                    site: site.id,
                    manga: chapter.manga_id.clone(),
                    id: chapter.id.clone(),
                    number: chapter.number,
                    group: group.map(|g| g.name.clone()).unwrap_or_default(),
                    pages: chapter.pages,
                    backed_up,
                    mine: chapter
                        .group_id
                        .is_some_and(|id| shelf.is_some_and(|s| s.mine.contains(&id))),
                });
                if site.id != KOMIKDEX {
                    continue;
                }
                let left_alone = skipped.get(&(chapter.id.clone(), chapter.version.clone()));
                manga.heavy_pages += chapter
                    .heavy_pages
                    .saturating_sub(left_alone.copied().unwrap_or(0));
            }
            state.mangas.append(&mut mangas);
        }
        state.chapters = Arc::new(chapters);
    }

    pub fn want_library(&mut self) {
        self.library.wanted = true;
        self.read_backup_folder();
        self.load_library();
    }

    /// Again, if it was ever asked for.
    pub fn reload_library(&mut self, id: SiteId) {
        if self.library.wanted {
            self.load_library_of(id);
        }
    }

    pub fn library_signed_in(&mut self, id: SiteId) {
        self.reload_library(id);
        self.backup_site_entered(id);
    }

    fn load_library(&mut self) {
        for id in self.sites.iter().map(|site| site.id).collect::<Vec<_>>() {
            self.load_library_of(id);
        }
    }

    fn load_library_of(&mut self, id: SiteId) {
        let Some(site) = self.site(id).filter(|site| site.signed_in()) else {
            return;
        };
        let (api, tx) = (site.api.clone(), self.tx.clone());
        self.library.loads += 1;
        let load = self.library.loads;
        self.library.shelves.entry(id).or_default().load = Some(load);
        tokio::spawn(async move {
            let rules = async {
                match id {
                    KOMIKDEX => api.rules().await.ok().map(|r| r.version),
                    _ => None,
                }
            };
            let mine = async {
                if id != KOMIKDEX {
                    return Ok::<_, Error>(HashSet::new());
                }
                let groups = api.groups().await?;
                let mine = groups.iter().filter(|g| g.is_member()).map(|g| g.id);
                Ok(mine.collect())
            };
            let (data, rules, mine) = tokio::join!(api.library(), rules, mine);
            let data = data.and_then(|data| Ok((data, mine?)));
            let _ = tx.send(ActorMsg::Library(Msg::Loaded(id, load, data, rules)));
        });
    }

    pub fn read_backup_folder(&mut self) {
        let Some(folder) = self.library.folder.clone() else {
            return;
        };
        let tx = self.tx.clone();
        tokio::task::spawn_blocking(move || {
            let backed = scan_backed(&folder);
            let _ = tx.send(ActorMsg::Library(Msg::Indexed(folder, backed)));
        });
    }

    pub fn set_backup_folder(&mut self, folder: PathBuf) {
        let backing_up = self.library_busy()
            && self
                .library
                .job
                .as_ref()
                .is_some_and(|j| j.kind == LibraryJobKind::Backup);
        if backing_up {
            self.notice = Some(
                "Pencadangan masih berjalan. Tunggu selesai atau hentikan dulu, lalu pilih folder lagi."
                    .into(),
            );
            return;
        }
        if versions::is_inside(&folder) {
            self.library.error = Some(
                "Folder itu berisi versi lama dari sebuah cadangan. Pilih folder lain.".into(),
            );
            return;
        }
        if !writable(&folder) {
            self.library.error =
                Some("Folder itu tidak bisa dipakai untuk menyimpan. Pilih folder lain.".into());
            return;
        }
        if let Err(error) = self.library.store.set_backup_folder(&folder) {
            self.notice = Some(error.message());
        }
        self.library.error = None;
        self.library.folder = Some(folder);
        self.library.backed.clear();
        // What a check said holds for the other folder.
        self.library.gaps.clear();
        self.library.checked = false;
        self.recount();
        self.read_backup_folder();
        self.library.auto.try_again();
        self.sync_network();
    }

    /// One job at a time; returns what it needs for each of the sites that can
    /// be used now, unless it may not start.
    fn new_job(&mut self, kind: LibraryJobKind, sites: &[SiteId]) -> Option<NewJob> {
        let usable = self.sites.iter().filter(|site| site.can_copy());
        let usable: Vec<_> = usable
            .filter(|site| sites.contains(&site.id))
            .map(|site| (site.id, site.title().to_string(), site.api.clone()))
            .collect();
        if usable.is_empty() || self.library_busy() {
            return None;
        }
        self.library.jobs += 1;
        let id = self.library.jobs;
        let tx = self.tx.clone();
        let report: Reporter = Arc::new(move |report| {
            let _ = tx.send(ActorMsg::Library(Msg::Report(id, report)));
        });
        let delays = (self.delays.reconnect_min, self.delays.reconnect_max);
        let cancel = CancellationToken::new();
        let mut tokens = HashMap::new();
        let mut jobs = Vec::new();
        for (site, name, api) in usable {
            let token = cancel.child_token();
            tokens.insert(site, token.clone());
            jobs.push((site, name, Job::new(api, token, report.clone(), delays)));
        }
        self.library.job = Some(LibraryJob {
            kind,
            sites: jobs.iter().map(|(site, ..)| *site).collect(),
            state: LibraryJobState::Running,
            chapters_done: 0,
            chapters_total: 0,
            current: String::new(),
            pages_done: 0,
            pages_total: 0,
            bytes: 0,
            steps: JobSteps::default(),
            failures: Vec::new(),
        });
        self.library.active = Some(Active {
            id,
            cancel: cancel.clone(),
            sites: tokens,
            any_done: false,
        });
        Some(NewJob { id, cancel, jobs })
    }

    fn spawn_job(&self, id: u64, work: impl Future<Output = Result<()>> + Send + 'static) {
        let tx = self.tx.clone();
        let task = tokio::spawn(work);
        tokio::spawn(async move {
            // Only a bug makes this fail; the job must end regardless.
            let result = task
                .await
                .unwrap_or_else(|e| Err(Error::Io(std::io::Error::other(e))));
            let _ = tx.send(ActorMsg::Library(Msg::Done(id, result)));
        });
    }

    pub fn start_backup(&mut self, mangas: &[MangaKey]) {
        if self.library.folder.is_none() {
            self.library.error = Some("Pilih folder cadangan dulu.".into());
            return;
        }
        let of = |site: SiteId| -> Vec<String> {
            let of = mangas.iter().filter(|manga| manga.site == site);
            of.map(|manga| manga.id.clone()).collect()
        };
        let sites = self.sites.iter().map(|site| (site.id, of(site.id)));
        let sites = sites.filter(|(_, mangas)| !mangas.is_empty());
        let sites = sites.map(|(id, mangas)| (id, Some(mangas))).collect();
        self.run_backup(sites, BackupScope::Chosen, None);
    }

    pub fn start_backup_of(&mut self, scope: BackupScope) {
        if self.library.folder.is_none() {
            self.library.error = Some("Pilih folder cadangan dulu.".into());
            return;
        }
        let only_mine = match scope {
            BackupScope::Mine => true,
            BackupScope::All => false,
            // That is `start_backup`, which says which.
            BackupScope::Chosen => return,
        };
        let sites = self.sites.iter().map(|site| site.id);
        let sites = sites.filter(|id| !only_mine || *id == KOMIKDEX);
        let sites = sites.map(|id| (id, None)).collect();
        self.run_backup(sites, scope, None);
    }

    /// Of each site these manga ids, or all. Returns whether it started.
    pub fn run_backup(
        &mut self,
        mut sites: Vec<(SiteId, Option<Vec<String>>)>,
        scope: BackupScope,
        uploading: Option<watch::Receiver<bool>>,
    ) -> bool {
        let Some(folder) = self.library.folder.clone() else {
            return false;
        };
        let ids: Vec<SiteId> = sites.iter().map(|(id, _)| *id).collect();
        let Some(new) = self.new_job(LibraryJobKind::Backup, &ids) else {
            return false;
        };
        self.backup_starts();
        let only_mine = scope == BackupScope::Mine;
        if ids.contains(&KOMIKDEX)
            && let Err(error) = self.library.store.set_backup_scope(scope.name())
        {
            self.notice = Some(error.message());
        }
        // A site that is down must not keep the others from being saved.
        let patience = (new.jobs.len() > 1).then(|| self.delays.reconnect_max * 2);
        let orders = new.jobs.into_iter().map(|(site, name, job)| {
            let mut mangas = sites.iter_mut().filter(|(id, _)| *id == site);
            backup::SiteOrder {
                site,
                name,
                job,
                mangas: mangas.next().and_then(|(_, mangas)| mangas.take()),
                only_mine,
                known: self.library.auto.lacking(site),
            }
        });
        let order = backup::Order {
            sites: orders.collect(),
            keep_days: self.library.auto.keep_days(),
            uploading,
            patience,
        };
        self.spawn_job(new.id, async move {
            backup::run(&folder, order, &new.cancel).await
        });
        true
    }

    pub fn start_optimize(&mut self, mangas: Vec<String>) {
        let Some(mut new) = self.new_job(LibraryJobKind::Optimize, &[KOMIKDEX]) else {
            return;
        };
        let Some((id, (.., job))) = Some(new.id).zip(new.jobs.pop()) else {
            return;
        };
        self.forget_samples();
        let (data_dir, options) = (self.data_dir.clone(), self.options.clone());
        let settings = self.library.settings;
        let uploading = self.uploading.subscribe();
        let pace = Arc::new(Pace::new(options.threads, self.library.all_threads));
        self.library.pace = Some(pace.clone());
        self.spawn_job(id, async move {
            let optimize = Optimize {
                job: &job,
                store: LibraryStore::open(&data_dir)?,
                data_dir,
                memory_budget: options.memory_budget,
                pace,
                settings,
                uploading,
            };
            optimize.run(&mangas).await
        });
    }

    /// Whether files can be put back is asked again, and what a check found
    /// no longer holds.
    pub(super) fn forget_repair(&mut self) {
        let state = &mut self.library;
        (state.repairable, state.checked) = (None, false);
        state.gaps.clear();
    }

    /// Asks about one chapter, to learn whether the website has the route.
    fn ask_repairable(&mut self) {
        if self.library.repairable.is_some() {
            return;
        }
        let first = self
            .library
            .komikdex()
            .and_then(|data| data.chapters.first());
        let Some((chapter, site)) = first.map(|c| c.id.clone()).zip(self.site(KOMIKDEX)) else {
            return;
        };
        let (api, session, tx) = (site.api.clone(), site.session, self.tx.clone());
        tokio::spawn(async move {
            let can = match api.missing_pages(&chapter).await {
                Ok(_) => true,
                Err(Error::Server {
                    status: 403 | 404, ..
                }) => false,
                // Asked again at the next load.
                Err(_) => return,
            };
            let _ = tx.send(ActorMsg::Library(Msg::Repairable(session, can)));
        });
    }

    pub fn check_missing(&mut self, mangas: &[String]) {
        let Some(data) = self.library.komikdex() else {
            return;
        };
        let title = |id: &str| data.mangas.iter().find(|m| m.id == id).map(|m| &*m.title);
        let targets: Vec<repair::Target> = data
            .chapters
            .iter()
            .filter(|c| mangas.contains(&c.manga_id))
            .map(|c| repair::Target {
                id: c.id.clone(),
                name: library::label(title(&c.manga_id).unwrap_or_default(), c.number),
            })
            .collect();
        if targets.is_empty() {
            return;
        }
        let Some(mut new) = self.new_job(LibraryJobKind::Check, &[KOMIKDEX]) else {
            return;
        };
        let Some((id, (.., job))) = Some(new.id).zip(new.jobs.pop()) else {
            return;
        };
        self.library.gaps.clear();
        self.library.checked = true;
        let folder = self.library.folder.clone();
        self.spawn_job(
            id,
            async move { repair::check(&job, folder, targets).await },
        );
    }

    pub fn repair_missing(&mut self) {
        let usable = self.library.gaps.iter().filter(|gap| gap.usable > 0);
        let gaps: Vec<_> = usable.cloned().collect();
        let Some(folder) = self.library.folder.clone().filter(|_| !gaps.is_empty()) else {
            return;
        };
        let Some(mut new) = self.new_job(LibraryJobKind::Repair, &[KOMIKDEX]) else {
            return;
        };
        let Some((id, (.., job))) = Some(new.id).zip(new.jobs.pop()) else {
            return;
        };
        // Found again by the next check, as far as it did not work.
        self.library.gaps.clear();
        self.library.checked = false;
        let uploading = self.uploading.subscribe();
        self.spawn_job(id, async move {
            repair::repair(&job, folder, gaps, uploading, false).await
        });
    }

    /// Sends what an admin asked for, and returns the job, if it can start now.
    pub(super) fn send_requested(&mut self, gaps: Vec<repair::Gap>) -> Option<u64> {
        let folder = self.library.folder.clone().filter(|dir| dir.is_dir())?;
        let mut new = self.new_job(LibraryJobKind::Repair, &[KOMIKDEX])?;
        let (.., job) = new.jobs.pop()?;
        let uploading = self.uploading.subscribe();
        self.spawn_job(new.id, async move {
            repair::repair(&job, folder, gaps, uploading, true).await
        });
        Some(new.id)
    }

    pub(super) fn stop_job(&mut self, id: u64) {
        if self.library.active.as_ref().is_some_and(|a| a.id == id) {
            self.stop_library_job();
        }
    }

    pub fn set_upload_quality(&mut self, quality: Option<u8>) {
        if let Err(error) = self.library.store.set_upload_quality(quality) {
            self.notice = Some(error.message());
        }
        self.options.quality = quality;
    }

    pub fn set_all_threads(&mut self, all: bool) {
        if let Err(error) = self.library.store.set_all_threads(all) {
            self.notice = Some(error.message());
        }
        self.library.all_threads = all;
        if let Some(pace) = &self.library.pace {
            pace.set_all(all);
        }
    }

    pub fn set_optimize_settings(&mut self, settings: OptimizeSettings) {
        let optimizing = self.library_busy()
            && self
                .library
                .job
                .as_ref()
                .is_some_and(|j| j.kind == LibraryJobKind::Optimize);
        if optimizing || settings == self.library.settings {
            return;
        }
        if let Err(error) = self.library.store.set_optimize_settings(&settings) {
            self.notice = Some(error.message());
        }
        self.library.settings = settings;
        // Pages that were not worth it before may be now.
        self.recount();
    }

    pub fn preview_optimize(
        &mut self,
        mangas: Vec<String>,
        settings: OptimizeSettings,
        nth: usize,
    ) {
        let state = &mut self.library;
        let Some(data) = state.komikdex() else {
            return;
        };
        let chapters = data
            .chapters
            .iter()
            .filter(|c| c.heavy_pages > 0 && mangas.contains(&c.manga_id))
            .map(|c| {
                let manga = data.mangas.iter().find(|m| m.id == c.manga_id);
                let title = manga.map_or(&c.manga_id, |m| &m.title);
                (title.clone(), c.clone())
            })
            .collect();
        state.previews.1.cancel();
        let id = state.previews.0 + 1;
        let cancel = CancellationToken::new();
        state.previews = (id, cancel.clone());
        state.preview.busy = true;
        state.preview.error = None;
        let (api, tx) = (self.komikdex().api.clone(), self.tx.clone());
        let work = self.data_dir.join(format!("preview-{id}"));
        let kept = self.library.preview_page.clone();
        tokio::spawn(async move {
            let made = preview::run(&api, chapters, settings, nth, &work, kept, cancel).await;
            let _ = std::fs::remove_dir_all(&work);
            let _ = tx.send(ActorMsg::Library(Msg::Previewed(id, made.map(Arc::new))));
        });
    }

    fn previewed(&mut self, id: u64, made: preview::Outcome) {
        if id != self.library.previews.0 {
            return;
        }
        let preview = &mut self.library.preview;
        preview.busy = false;
        match made {
            Ok(sample) => preview.sample = Some(sample),
            Err(Failure::Error(error @ (Error::SignedOut | Error::NotSignedIn))) => {
                self.end_session(KOMIKDEX, Some(error.message()));
            }
            Err(failure) => {
                preview.sample = None;
                preview.error = Some(match failure {
                    Failure::Says(words) => words.into(),
                    Failure::Error(error) => library::message(&error),
                });
            }
        }
    }

    pub fn estimate_optimize(&mut self, mangas: Vec<String>, tries: Vec<OptimizeSettings>) {
        let state = &mut self.library;
        let Some(data) = state.komikdex() else {
            return;
        };
        let chapters: Vec<_> = data
            .chapters
            .iter()
            .filter(|c| c.heavy_pages > 0 && mangas.contains(&c.manga_id))
            .cloned()
            .collect();
        let heavy_pages = chapters.iter().map(|c| c.heavy_pages).sum();
        let known = &state.estimate;
        let same = known.mangas == mangas
            && known.tries == tries
            && known.heavy_pages == heavy_pages
            && (known.busy || known.sampled > 0);
        if same {
            return;
        }
        self.forget_estimate();
        let state = &mut self.library;
        state.estimate = Estimate {
            mangas,
            tries: tries.clone(),
            heavy_pages,
            busy: true,
            ..Default::default()
        };
        let (id, cancel) = state.estimates.clone();
        let (api, tx) = (self.komikdex().api.clone(), self.tx.clone());
        let work = self.data_dir.join(format!("estimate-{id}"));
        tokio::spawn(async move {
            let made = estimate::run(&api, chapters, tries, &work, cancel).await;
            let _ = std::fs::remove_dir_all(&work);
            let _ = tx.send(ActorMsg::Library(Msg::Estimated(id, made)));
        });
    }

    fn forget_estimate(&mut self) {
        let state = &mut self.library;
        state.estimates.1.cancel();
        state.estimates = (state.estimates.0 + 1, CancellationToken::new());
        state.estimate = Estimate::default();
    }

    /// What was looked at may be different on the website now.
    fn forget_samples(&mut self) {
        self.forget_estimate();
        self.library.preview_page.forget();
    }

    fn estimated(&mut self, id: u64, made: std::result::Result<Measured, Failure>) {
        if id != self.library.estimates.0 {
            return;
        }
        let estimate = &mut self.library.estimate;
        estimate.busy = false;
        match made {
            Ok(measured) => {
                let all = |bytes: u64| {
                    (u128::from(bytes) * estimate.heavy_pages as u128 / measured.pages as u128)
                        as u64
                };
                estimate.sampled = measured.pages;
                estimate.before = all(measured.before);
                estimate.after = measured.after.into_iter().map(all).collect();
                estimate.likeness = measured.likeness;
            }
            Err(Failure::Error(error @ (Error::SignedOut | Error::NotSignedIn))) => {
                self.end_session(KOMIKDEX, Some(error.message()));
            }
            Err(Failure::Says(words)) => estimate.error = Some(words.into()),
            Err(Failure::Error(error)) => estimate.error = Some(library::message(&error)),
        }
    }

    pub fn stop_library_job(&mut self) {
        if let Some(active) = &self.library.active {
            active.cancel.cancel();
        }
    }

    pub fn stop_library_job_on(&mut self, id: SiteId) {
        let active = self.library.active.as_ref();
        if let Some(site) = active.and_then(|active| active.sites.get(&id)) {
            site.cancel();
        }
    }

    pub fn library_signed_out(&mut self, id: SiteId) {
        self.stop_library_job_on(id);
        self.close_viewer_of(id);
        let nobody = !self.sites.iter().any(|site| site.signed_in());
        let state = &mut self.library;
        state.shelves.remove(&id);
        if nobody {
            state.error = None;
        }
        let kind = state.job.as_ref().map(|job| job.kind);
        if nobody || id == KOMIKDEX && kind.is_some_and(|kind| kind != LibraryJobKind::Backup) {
            state.job = None;
        }
        if id == KOMIKDEX {
            self.forget_network();
            self.forget_repair();
            let state = &mut self.library;
            state.previews.0 += 1;
            state.previews.1.cancel();
            state.preview = Preview::default();
            state.restoring.clear();
            self.forget_samples();
        }
        self.recount();
    }

    fn reported(&mut self, id: u64, report: Report) {
        if self.library.active.as_ref().is_none_or(|a| a.id != id) {
            return;
        }
        let recount = match &report {
            Report::BackedUp {
                home,
                chapter,
                version,
            } => {
                let backed = self.library.backed.entry(home.clone()).or_default();
                let versions = backed.entry(chapter.clone()).or_default();
                versions.insert(version.clone());
                true
            }
            // Skipped pages change the counts of an optimisation.
            Report::ChapterDone => self
                .library
                .job
                .as_ref()
                .is_some_and(|j| j.kind == LibraryJobKind::Optimize),
            _ => false,
        };
        match &report {
            // Waiting for the uploads is not being stuck.
            Report::Waiting(_) if self.running.is_none() => self.awake.stuck(),
            Report::Page | Report::Bytes(_) | Report::Step(..) | Report::ChapterDone => {
                self.awake.moving()
            }
            _ => {}
        }
        if let Report::Gap(gap) = report {
            self.library.gaps.push(gap);
            return;
        }
        if let Report::SiteDone(site, result, missed) = report {
            self.site_done(site, result, &missed);
            return;
        }
        let by_itself = self.library.auto.by_itself();
        if let Some(job) = &mut self.library.job {
            match report {
                Report::Totals { chapters, pages } => {
                    job.chapters_total += chapters;
                    job.pages_total += pages;
                }
                Report::Current(current) => job.current = current,
                Report::Page => job.pages_done = (job.pages_done + 1).min(job.pages_total),
                Report::Bytes(bytes) => job.bytes += bytes,
                Report::Step(step, pages) => {
                    let count = match step {
                        Step::Fetching => &mut job.steps.fetching,
                        Step::Converting => &mut job.steps.converting,
                        Step::Ready => &mut job.steps.ready,
                        Step::Sending => &mut job.steps.sending,
                    };
                    *count = count.saturating_add_signed(pages);
                }
                Report::ChapterDone => job.chapters_done += 1,
                // Said every day, it would hide what is new.
                Report::Failure { known: true, .. } if by_itself => {
                    job.chapters_total = job.chapters_total.saturating_sub(1);
                }
                Report::Failure {
                    chapter, message, ..
                } => job.failures.push(LibraryFailure {
                    site: false,
                    chapter,
                    message,
                }),
                Report::Waiting(why) => job.state = LibraryJobState::Waiting(why),
                Report::Running => job.state = LibraryJobState::Running,
                Report::BackedUp { .. } | Report::Gap(_) | Report::SiteDone(..) => {}
            }
        }
        if recount {
            self.recount();
        }
    }

    /// A backup is through with one site; others may follow.
    fn site_done(&mut self, id: SiteId, result: Result<()>, missed: &backup::Missed) {
        if let Some(active) = &mut self.library.active {
            active.any_done |= result.is_ok();
        }
        self.site_backed_up(id, &result, missed);
        let Err(error) = result else { return };
        if matches!(error, Error::SignedOut | Error::NotSignedIn) {
            self.end_session(id, Some(error.message()));
        }
        let name = self.site(id).map(|site| site.title().to_string());
        if let Some(job) = &mut self.library.job
            && !matches!(error, Error::Cancelled | Error::Outdated { .. })
        {
            let several = job.sites.len() > 1;
            let current = std::mem::take(&mut job.current);
            job.failures.push(LibraryFailure {
                site: several,
                chapter: name.filter(|_| several).unwrap_or(current),
                message: library::job_message(&error),
            });
        }
    }

    fn job_done(&mut self, id: u64, result: Result<()>) {
        let active = self.library.active.take_if(|active| active.id == id);
        let Some(active) = active else { return };
        // Without a job the person has signed out, which stopped it.
        let kind = self.library.job.as_ref().map(|job| job.kind);
        if matches!(kind, None | Some(LibraryJobKind::Backup)) {
            self.backup_ended(match (&result, kind) {
                (Ok(()), None) => &Err(Error::Cancelled),
                (result, _) => result,
            });
        }
        if matches!(result, Err(Error::SignedOut | Error::NotSignedIn)) && kind.is_some() {
            self.end_session(KOMIKDEX, result.err().map(|e| e.message()));
            return;
        }
        if let Some(job) = &mut self.library.job {
            let any_done = active.any_done || job.kind != LibraryJobKind::Backup;
            job.state = match &result {
                Ok(()) if any_done => LibraryJobState::Finished,
                _ => LibraryJobState::Stopped,
            };
            if let Err(error) = &result
                && !matches!(error, Error::Cancelled | Error::Outdated { .. })
            {
                job.failures.push(LibraryFailure {
                    site: false,
                    chapter: job.current.clone(),
                    message: library::job_message(error),
                });
            }
        }
        if !self.stopping {
            self.read_backup_folder();
            self.load_library();
        }
        self.recount();
    }

    /// The site a backup was made of, by the address in it.
    pub fn site_of_backup(&self, address: &str) -> Option<SiteId> {
        let home = site::home(address);
        let mut sites = self.sites.iter();
        let found = sites.find(|site| site::home(site.api.base().as_str()) == home);
        found.map(|site| site.id)
    }

    pub fn restore_backup(&mut self, folder: PathBuf) {
        if !self.sites.iter().any(|site| site.signed_in()) {
            self.notice = Some("Masuk dulu, lalu pulihkan cadangannya.".into());
            return;
        }
        let open = self.sites.iter().filter(|site| site.can_copy());
        let open: HashMap<String, _> = open
            .map(|site| {
                let home = site::home(site.api.base().as_str());
                (home, (site.id, site.session, site.api.clone()))
            })
            .collect();
        if open.is_empty() {
            return;
        }
        self.scanning += 1;
        self.notice = None;
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let mut all = Restoring {
                sites: Vec::new(),
                left: Vec::new(),
            };
            for (home, backed) in restore::read(folder).await {
                let Some((id, session, api)) = open.get(&home) else {
                    all.left.push(match home.is_empty() {
                        true => KOMIKDEX_NAME.into(),
                        false => home,
                    });
                    continue;
                };
                let result = match restore::missing(api, &backed).await {
                    Ok(folders) => tokio::task::spawn_blocking(move || scan::scan(&folders))
                        .await
                        .map_err(|e| Error::Io(std::io::Error::other(e))),
                    Err(error) => Err(error),
                };
                all.sites.push((*id, *session, result));
            }
            let _ = tx.send(ActorMsg::Library(Msg::Restored(all)));
        });
    }

    fn restored(&mut self, all: Restoring) {
        let Restoring { sites, left } = all;
        let empty = sites.is_empty() && left.is_empty();
        let several = sites.len() > 1;
        let (mut found, mut asked, mut errors) = (false, false, Vec::new());
        for (id, session, result) in sites {
            let Some(site) = self.site(id).filter(|site| site.session == session) else {
                continue;
            };
            let name = site.title().to_string();
            match result {
                Ok(scanned) => {
                    asked = true;
                    if !scanned.chapters.is_empty() {
                        found = true;
                        self.scanning += 1;
                        self.scanned(scanned, Some(id));
                    }
                }
                Err(error @ (Error::SignedOut | Error::NotSignedIn)) => {
                    self.end_session(id, Some(error.message()));
                    errors.extend(several.then(|| format!("{name}: {}", error.message())));
                }
                Err(Error::Outdated { .. }) => {}
                Err(error) if several => errors.push(format!("{name}: {}", error.message())),
                Err(error) => errors.push(error.message()),
            }
        }
        if !left.is_empty() {
            errors.push(format!(
                "Cadangan dari {} belum dipulihkan. Masuk ke situs itu dulu, lalu pulihkan lagi.",
                left.join(" dan ")
            ));
        }
        if empty {
            self.notice = Some(
                "Tidak ada cadangan di folder ini. Pilih folder cadangan, folder manga, atau folder satu chapter."
                    .into(),
            );
        } else if !errors.is_empty() {
            self.notice = Some(errors.join(" "));
        } else if asked && !found {
            self.notice = Some("Semua chapter di cadangan ini masih ada di situs.".to_string());
        }
        self.scanning = self.scanning.saturating_sub(1);
    }

    /// Leaves the pages of a chapter out of later optimising.
    fn keep_original(&mut self, chapter: &str, entries: &[String], version: Option<&str>) {
        let known = self.library.komikdex();
        let known = known.and_then(|d| d.chapters.iter().find(|c| c.id == chapter));
        let manga_id = known.map_or("", |c| c.manga_id.as_str());
        let version = version.or(known.map(|c| c.version.as_str())).unwrap_or("");
        let store = &self.library.store;
        let kept = entries.iter().try_for_each(|entry| {
            store.skip(&Skip {
                entry,
                manga_id,
                chapter_id: chapter,
                rules: "",
                version,
            })
        });
        if let Err(error) = kept.and_then(|()| store.skip_version(chapter, version)) {
            self.notice = Some(error.message());
        }
    }

    pub fn restore_images(&mut self, chapter: String) {
        if !self.komikdex().signed_in()
            || self.komikdex().outdated.is_some()
            || !self.library.restoring.insert(chapter.clone())
        {
            return;
        }
        let entries = self.library.store.replaced_entries(&chapter);
        // Before asking, so a running job cannot convert them straight back.
        self.keep_original(&chapter, &entries.unwrap_or_default(), None);
        let (api, tx, session) = (
            self.komikdex().api.clone(),
            self.tx.clone(),
            self.komikdex().session,
        );
        tokio::spawn(async move {
            let result = api.restore_images(&chapter).await;
            let _ = tx.send(ActorMsg::Library(Msg::ImagesRestored(
                session, chapter, result,
            )));
        });
    }

    fn images_restored(&mut self, session: u64, chapter: String, result: Result<Restored>) {
        let entries = self.library.store.replaced_entries(&chapter);
        let entries = entries.unwrap_or_default();
        match result {
            Ok(restored) => {
                self.keep_original(&chapter, &entries, Some(&restored.version));
                if let Err(error) = self.library.store.forget_replaced(&chapter) {
                    self.notice = Some(error.message());
                }
                if restored.restored == 0 {
                    self.notice = Some(
                        "Tidak ada halaman lama yang bisa dikembalikan untuk chapter itu.".into(),
                    );
                }
            }
            Err(error) => {
                for entry in &entries {
                    let _ = self.library.store.unskip(entry);
                }
                if session == self.komikdex().session {
                    match error {
                        Error::SignedOut | Error::NotSignedIn => {
                            self.end_session(KOMIKDEX, Some(error.message()));
                        }
                        Error::Outdated { .. } => {}
                        _ => self.library.error = Some(load_error(&error)),
                    }
                }
            }
        }
        self.library.restoring.remove(&chapter);
        if session == self.komikdex().session {
            self.load_library_of(KOMIKDEX);
        }
        self.recount();
    }

    /// Whether the manga a backup names is still there.
    pub fn check_manga(&self, site: SiteId, id: String) {
        let Some(api) = self.site(site).map(|site| site.api.clone()) else {
            return;
        };
        let tx = self.tx.clone();
        tokio::spawn(async move {
            if let Err(Error::Server { status: 404, .. }) = api.manga_details(&id).await {
                let _ = tx.send(ActorMsg::Library(Msg::MangaGone(site, id)));
            }
        });
    }

    /// Its chapters are matched by title again.
    fn manga_gone(&mut self, at: SiteId, id: &str) {
        if let Err(error) = self.db.forget(at, id) {
            self.notice = Some(error.message());
        }
        let Some(site) = self.site_mut(at) else {
            return;
        };
        site.matches.retain(|_, (found, suggestions)| {
            found.iter().chain(suggestions.iter()).all(|m| m.id != id)
        });
        site.existing.remove(id);
        for index in 0..self.drafts.len() {
            if let Some(to) = self.drafts[index].to_mut(at)
                && to.manga.as_ref().is_some_and(|m| m.id == id)
            {
                to.manga = None;
                self.find_manga(index, at);
            }
        }
    }

    fn library_loaded(
        &mut self,
        id: SiteId,
        load: u64,
        result: Result<(LibraryData, HashSet<i64>)>,
        rules: Option<String>,
    ) {
        // Only the newest load counts.
        let shelf = self.library.shelves.get_mut(&id);
        let Some(shelf) = shelf.filter(|shelf| shelf.load == Some(load)) else {
            return;
        };
        shelf.load = None;
        match result {
            Ok((data, mine)) => {
                (shelf.data, shelf.mine) = (Some(data), mine);
                shelf.error = None;
                self.library.error = None;
                self.back_online(id);
                if let Some(rules) = rules
                    && let Err(error) = self.library.store.set_rules_version(&rules)
                {
                    self.notice = Some(error.message());
                }
                self.recount();
                if id == KOMIKDEX {
                    self.sync_network();
                    self.ask_repairable();
                }
            }
            Err(error @ (Error::SignedOut | Error::NotSignedIn)) => {
                self.end_session(id, Some(error.message()));
            }
            // The list that is there stays; the window says why it is old.
            Err(Error::Outdated { .. }) if shelf.data.is_some() => {}
            Err(error) => shelf.error = Some(load_error(&error)),
        }
    }

    pub fn library_message(&mut self, message: Msg) {
        match message {
            Msg::Loaded(id, load, result, rules) => self.library_loaded(id, load, result, rules),
            Msg::Indexed(folder, backed) => {
                if self.library.folder.as_ref() == Some(&folder) {
                    self.library.backed = backed;
                    self.recount();
                }
            }
            Msg::Repairable(session, can) => {
                let now = self.site(KOMIKDEX).map(|site| site.session);
                if now == Some(session) {
                    self.library.repairable = Some(can);
                }
            }
            Msg::Report(id, report) => self.reported(id, report),
            Msg::Done(id, result) => self.job_done(id, result),
            Msg::Restored(all) => self.restored(all),
            Msg::ImagesRestored(session, chapter, result) => {
                self.images_restored(session, chapter, result);
            }
            Msg::MangaGone(site, id) => self.manga_gone(site, &id),
            Msg::Previewed(id, made) => self.previewed(id, made),
            Msg::Estimated(id, made) => self.estimated(id, made),
            Msg::BackupCheck => {
                self.look_for_backup_later();
                self.look_for_requests_now_and_then();
            }
        }
    }
}
