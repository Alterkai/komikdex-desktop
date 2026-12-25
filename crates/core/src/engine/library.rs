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
use crate::engine::{
    Estimate, KOMIKDEX, Library, LibraryFailure, LibraryJob, LibraryJobKind, LibraryJobState,
    LibraryManga, OptimizeSettings, OptimizedChapter, Preview,
};
use crate::error::{Error, Result};
use crate::library::estimate::{self, Measured};
use crate::library::optimize::Optimize;
use crate::library::preview::{self, Failure};
use crate::library::restore::{self, Plan};
use crate::library::store::{LibraryStore, Skip, tried_under};
use crate::library::{self, Job, Report, Reporter, UNSUPPORTED, backup, index, manifest, versions};

/// Chapter id to the versions the backup folder holds completely.
type Backed = HashMap<String, HashSet<String>>;

pub(super) enum Msg {
    Loaded(u64, Result<LibraryData>, Option<String>),
    Indexed(PathBuf, Backed),
    Report(u64, Report),
    Done(u64, Result<()>),
    Restored(u64, Result<Option<Scanned>>),
    ImagesRestored(u64, String, Result<Restored>),
    MangaGone(String),
    Previewed(u64, preview::Outcome),
    Estimated(u64, std::result::Result<Measured, Failure>),
    /// Wakes the actor, which then sees whether a backup has to start by itself.
    BackupCheck,
}

struct Active {
    id: u64,
    cancel: CancellationToken,
}

pub(super) struct LibraryState {
    store: LibraryStore,
    /// The window asked at least once, so each new sign-in loads it.
    wanted: bool,
    data: Option<LibraryData>,
    error: Option<String>,
    loading: bool,
    /// Only the newest load counts.
    load: u64,
    folder: Option<PathBuf>,
    backed: Backed,
    mangas: Vec<LibraryManga>,
    optimized: Vec<OptimizedChapter>,
    restoring: HashSet<String>,
    job: Option<LibraryJob>,
    /// The task of a job, until it has ended.
    active: Option<Active>,
    jobs: u64,
    settings: OptimizeSettings,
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

    pub fn clear_error(&mut self) {
        self.error = None;
    }

    pub fn open(data_dir: &Path) -> Result<Self> {
        let store = LibraryStore::open(data_dir)?;
        let folder = store.backup_folder()?;
        let optimized = store.optimized()?;
        let settings = store.optimize_settings()?;
        let auto = Auto::open(&store)?;
        Ok(Self {
            store,
            wanted: false,
            data: None,
            error: None,
            loading: false,
            load: 0,
            folder,
            backed: Backed::new(),
            mangas: Vec::new(),
            optimized,
            restoring: HashSet::new(),
            job: None,
            active: None,
            jobs: 0,
            settings,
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
    index::scan(folder).versions()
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

impl Actor {
    pub fn library_busy(&self) -> bool {
        self.library.active.is_some()
    }

    pub fn tell_uploading(&self) {
        let busy = self.running.is_some();
        self.uploading
            .send_if_modified(|was| std::mem::replace(was, busy) != busy);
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
        Library {
            loaded: state.data.is_some(),
            busy: state.loading,
            error: state.error.clone(),
            mangas: state.mangas.clone(),
            can_optimize: state.data.as_ref().is_some_and(|d| d.can_optimize),
            settings: state.settings,
            preview: state.preview.clone(),
            estimate: state.estimate.clone(),
            backup_folder: state.folder.clone(),
            job: state.job.clone(),
            optimized,
            auto: state.auto.view(self.zone),
        }
    }

    /// Counts per manga, after anything they are made of has changed.
    fn recount(&mut self) {
        let state = &mut self.library;
        match state.store.optimized() {
            Ok(optimized) => state.optimized = optimized,
            Err(error) => self.notice = Some(error.message()),
        }
        let Some(data) = &state.data else {
            state.mangas.clear();
            return;
        };
        let rules = state.store.rules_version().unwrap_or_default();
        let tried = tried_under(&rules, &state.settings);
        let skipped = state.store.skip_counts(&tried).unwrap_or_default();
        let mut mangas: Vec<LibraryManga> = data
            .mangas
            .iter()
            .map(|m| LibraryManga {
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
            let versions = state.backed.get(&chapter.id);
            manga.backed_up += usize::from(versions.is_some_and(|v| v.contains(&chapter.version)));
            let left_alone = skipped.get(&(chapter.id.clone(), chapter.version.clone()));
            manga.heavy_pages += chapter
                .heavy_pages
                .saturating_sub(left_alone.copied().unwrap_or(0));
        }
        state.mangas = mangas;
    }

    pub fn want_library(&mut self) {
        self.library.wanted = true;
        self.read_backup_folder();
        self.load_library();
    }

    pub fn library_signed_in(&mut self) {
        if self.library.wanted {
            self.load_library();
        }
        self.library.auto.try_again();
    }

    fn load_library(&mut self) {
        if !self.komikdex().signed_in() {
            return;
        }
        self.library.load += 1;
        self.library.loading = true;
        let (api, tx, load) = (
            self.komikdex().api.clone(),
            self.tx.clone(),
            self.library.load,
        );
        tokio::spawn(async move {
            let (data, rules) = tokio::join!(api.library(), api.rules());
            let rules = rules.ok().map(|r| r.version);
            let _ = tx.send(ActorMsg::Library(Msg::Loaded(load, data, rules)));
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
        self.recount();
        self.read_backup_folder();
        self.library.auto.try_again();
    }

    /// One job at a time; returns what it needs, unless it may not start.
    fn new_job(&mut self, kind: LibraryJobKind) -> Option<(u64, Job)> {
        if !self.komikdex().signed_in() || self.komikdex().outdated.is_some() || self.library_busy()
        {
            return None;
        }
        self.library.jobs += 1;
        let id = self.library.jobs;
        let cancel = CancellationToken::new();
        self.library.active = Some(Active {
            id,
            cancel: cancel.clone(),
        });
        self.library.job = Some(LibraryJob {
            kind,
            state: LibraryJobState::Running,
            chapters_done: 0,
            chapters_total: 0,
            current: String::new(),
            pages_done: 0,
            pages_total: 0,
            bytes: 0,
            failures: Vec::new(),
        });
        let tx = self.tx.clone();
        let report: Reporter = Arc::new(move |report| {
            let _ = tx.send(ActorMsg::Library(Msg::Report(id, report)));
        });
        let delays = (self.delays.reconnect_min, self.delays.reconnect_max);
        Some((
            id,
            Job::new(self.komikdex().api.clone(), cancel, report, delays),
        ))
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

    pub fn start_backup(&mut self, mangas: Vec<String>) {
        if self.library.folder.is_none() {
            self.library.error = Some("Pilih folder cadangan dulu.".into());
            return;
        }
        self.run_backup(Some(mangas), None);
    }

    /// Returns whether it started.
    pub fn run_backup(
        &mut self,
        mangas: Option<Vec<String>>,
        uploading: Option<watch::Receiver<bool>>,
    ) -> bool {
        let Some(folder) = self.library.folder.clone() else {
            return false;
        };
        let Some((id, job)) = self.new_job(LibraryJobKind::Backup) else {
            return false;
        };
        let order = backup::Order {
            mangas,
            keep_days: self.library.auto.keep_days(),
            uploading,
        };
        self.spawn_job(id, async move { backup::run(&job, &folder, order).await });
        true
    }

    pub fn start_optimize(&mut self, mangas: Vec<String>) {
        let Some((id, job)) = self.new_job(LibraryJobKind::Optimize) else {
            return;
        };
        self.forget_samples();
        let (data_dir, options) = (self.data_dir.clone(), self.options.clone());
        let settings = self.library.settings;
        let uploading = self.uploading.subscribe();
        self.spawn_job(id, async move {
            let optimize = Optimize {
                job: &job,
                store: LibraryStore::open(&data_dir)?,
                data_dir,
                options,
                settings,
                uploading,
            };
            optimize.run(&mangas).await
        });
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
        let Some(data) = &state.data else { return };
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
        let Some(data) = &state.data else { return };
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

    pub fn library_signed_out(&mut self) {
        self.stop_library_job();
        let state = &mut self.library;
        state.load += 1;
        state.loading = false;
        state.data = None;
        state.error = None;
        state.job = None;
        state.previews.0 += 1;
        state.previews.1.cancel();
        state.preview = Preview::default();
        self.forget_samples();
        let state = &mut self.library;
        state.mangas.clear();
        state.restoring.clear();
    }

    fn reported(&mut self, id: u64, report: Report) {
        if self.library.active.as_ref().is_none_or(|a| a.id != id) {
            return;
        }
        let recount = match &report {
            Report::BackedUp { chapter, version } => {
                let versions = self.library.backed.entry(chapter.clone()).or_default();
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
            Report::Page | Report::Bytes(_) | Report::ChapterDone => self.awake.moving(),
            _ => {}
        }
        if let Some(job) = &mut self.library.job {
            match report {
                Report::Totals { chapters, pages } => {
                    job.chapters_total = chapters;
                    job.pages_total = pages;
                }
                Report::Current(current) => job.current = current,
                Report::Page => job.pages_done = (job.pages_done + 1).min(job.pages_total),
                Report::Bytes(bytes) => job.bytes += bytes,
                Report::ChapterDone => job.chapters_done += 1,
                Report::Failure { chapter, message } => {
                    job.failures.push(LibraryFailure { chapter, message });
                }
                Report::Waiting(why) => job.state = LibraryJobState::Waiting(why),
                Report::Running => job.state = LibraryJobState::Running,
                Report::BackedUp { .. } => {}
            }
        }
        if recount {
            self.recount();
        }
    }

    fn job_done(&mut self, id: u64, result: Result<()>) {
        if self.library.active.as_ref().is_none_or(|a| a.id != id) {
            return;
        }
        self.library.active = None;
        // Without a job the person has signed out, which stopped it.
        let job = self.library.job.as_ref();
        match job.map(|j| (j.kind, j.failures.clone())) {
            Some((LibraryJobKind::Backup, failures)) => self.backup_ended(&result, &failures),
            None => self.backup_ended(&Err(Error::Cancelled), &[]),
            _ => {}
        }
        if matches!(result, Err(Error::SignedOut | Error::NotSignedIn))
            && self.library.job.is_some()
        {
            self.end_session(KOMIKDEX, result.err().map(|e| e.message()));
            return;
        }
        if let Some(job) = &mut self.library.job {
            job.state = match &result {
                Ok(()) => LibraryJobState::Finished,
                Err(_) => LibraryJobState::Stopped,
            };
            if let Err(error) = &result
                && !matches!(error, Error::Cancelled | Error::Outdated { .. })
            {
                job.failures.push(LibraryFailure {
                    chapter: job.current.clone(),
                    message: library::job_message(error),
                });
            }
        }
        if !self.stopping && self.komikdex().outdated.is_none() {
            self.read_backup_folder();
            self.load_library();
        }
        self.recount();
    }

    pub fn restore_backup(&mut self, folder: PathBuf) {
        if !self.komikdex().signed_in() {
            self.notice = Some("Masuk dulu, lalu pulihkan cadangannya.".into());
            return;
        }
        if self.komikdex().outdated.is_some() {
            return;
        }
        self.scanning += 1;
        self.notice = None;
        let (api, tx, session) = (
            self.komikdex().api.clone(),
            self.tx.clone(),
            self.komikdex().session,
        );
        tokio::spawn(async move {
            let result = match restore::plan(&api, &folder).await {
                Ok(Plan::NoBackup) => Ok(None),
                Ok(Plan::Missing(folders)) => {
                    tokio::task::spawn_blocking(move || scan::scan(&folders))
                        .await
                        .map(Some)
                        .map_err(|e| Error::Io(std::io::Error::other(e)))
                }
                Err(error) => Err(error),
            };
            let _ = tx.send(ActorMsg::Library(Msg::Restored(session, result)));
        });
    }

    fn restored(&mut self, session: u64, result: Result<Option<Scanned>>) {
        if session == self.komikdex().session {
            match result {
                Ok(Some(scanned)) if !scanned.chapters.is_empty() => {
                    self.scanned(scanned, Some(KOMIKDEX));
                    return;
                }
                Ok(Some(_)) => {
                    self.notice =
                        Some("Semua chapter di cadangan ini masih ada di situs.".to_string());
                }
                Ok(None) => {
                    self.notice = Some(
                        "Tidak ada cadangan di folder ini. Pilih folder cadangan, folder manga, atau folder satu chapter."
                            .into(),
                    );
                }
                Err(error @ (Error::SignedOut | Error::NotSignedIn)) => {
                    self.end_session(KOMIKDEX, Some(error.message()));
                }
                Err(Error::Outdated { .. }) => {}
                Err(error) => self.notice = Some(error.message()),
            }
        }
        self.scanning = self.scanning.saturating_sub(1);
    }

    /// Leaves the pages of a chapter out of later optimising.
    fn keep_original(&mut self, chapter: &str, entries: &[String], version: Option<&str>) {
        let known = self.library.data.as_ref();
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
            self.load_library();
        }
        self.recount();
    }

    /// Whether the manga a backup names is still there.
    pub fn check_manga(&self, id: String) {
        let (api, tx) = (self.komikdex().api.clone(), self.tx.clone());
        tokio::spawn(async move {
            if let Err(Error::Server { status: 404, .. }) = api.manga_details(&id).await {
                let _ = tx.send(ActorMsg::Library(Msg::MangaGone(id)));
            }
        });
    }

    /// Its chapters are matched by title again.
    fn manga_gone(&mut self, id: &str) {
        if let Err(error) = self.db.forget(KOMIKDEX, id) {
            self.notice = Some(error.message());
        }
        let Some(site) = self.site_mut(KOMIKDEX) else {
            return;
        };
        site.matches.retain(|_, (found, suggestions)| {
            found.iter().chain(suggestions.iter()).all(|m| m.id != id)
        });
        site.existing.remove(id);
        for index in 0..self.drafts.len() {
            if let Some(to) = self.drafts[index].to_mut(KOMIKDEX)
                && to.manga.as_ref().is_some_and(|m| m.id == id)
            {
                to.manga = None;
                self.find_manga(index, KOMIKDEX);
            }
        }
    }

    pub fn library_message(&mut self, message: Msg) {
        match message {
            Msg::Loaded(load, result, rules) => {
                if load != self.library.load {
                    return;
                }
                self.library.loading = false;
                match result {
                    Ok(data) => {
                        self.back_online(KOMIKDEX);
                        self.library.error = None;
                        self.library.data = Some(data);
                        if let Some(rules) = rules
                            && let Err(error) = self.library.store.set_rules_version(&rules)
                        {
                            self.notice = Some(error.message());
                        }
                        self.recount();
                    }
                    Err(error @ (Error::SignedOut | Error::NotSignedIn)) => {
                        self.end_session(KOMIKDEX, Some(error.message()));
                    }
                    // The list that is there stays; the window says why it is old.
                    Err(Error::Outdated { .. }) if self.library.data.is_some() => {}
                    Err(error) => self.library.error = Some(load_error(&error)),
                }
            }
            Msg::Indexed(folder, backed) => {
                if self.library.folder.as_ref() == Some(&folder) {
                    self.library.backed = backed;
                    self.recount();
                }
            }
            Msg::Report(id, report) => self.reported(id, report),
            Msg::Done(id, result) => self.job_done(id, result),
            Msg::Restored(session, result) => self.restored(session, result),
            Msg::ImagesRestored(session, chapter, result) => {
                self.images_restored(session, chapter, result);
            }
            Msg::MangaGone(id) => self.manga_gone(&id),
            Msg::Previewed(id, made) => self.previewed(id, made),
            Msg::Estimated(id, made) => self.estimated(id, made),
            Msg::BackupCheck => self.look_for_backup_later(),
        }
    }
}
