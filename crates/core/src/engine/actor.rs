//! The state and everything about it except the sites (see `sites`) and running the
//! queue (see `queue`).

use std::collections::{BTreeSet, HashSet};
use std::fs::File;
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};
use tokio::task::AbortHandle;

use crate::api::Wanted;
use crate::api::{self, Chapter};
use crate::awake::Awake;
use crate::engine::db::{Db, Saved};
use crate::engine::library::{self, LibraryState};
use crate::engine::model::{Checked, DraftItem, ItemState, Manga, QueueItem, Target};
use crate::engine::names::{self, normalise};
use crate::engine::network::NetworkState;
use crate::engine::project::{ProjectMsg, ProjectState};
use crate::engine::publish::Publisher;
use crate::engine::queue::{Running, is_offline};
use crate::engine::removed::Bin;
use crate::engine::scan::{self, Scanned};
use crate::engine::sites::{KOMIKDEX_NAME, Kept, Site, SiteMsg};
use crate::engine::updates::{self, Updates};
use crate::engine::viewer::ViewerState;
use crate::engine::{
    Account, Adding, AddingTitle, ChapterId, Command, Config, Delays, KOMIKDEX, MangaRef,
    OpenBrowser, Problem, Search, SiteId, SiteTokens, Snapshot, Thumb,
};
use crate::error::{Error, Result};
use crate::events::Event;
use crate::library::manifest::Manifest;
use crate::library::network::Synced;
use crate::library::viewer;
use crate::process::ProcessOptions;
use crate::schedule::{self, Publish, Zone};
use crate::site::Found;
use crate::upload::Uploaded;

const SUGGESTIONS: usize = 5;
const SEARCH_LIMIT: u32 = 10;

pub(super) enum Msg {
    Command(Command),
    Shutdown,
    Scanned(Scanned),
    Searched(u64, Result<Vec<api::Manga>>),
    Site(SiteId, SiteMsg),
    SiteFound(u64, Result<Found>),
    Progress(u64, Event),
    Uploaded(u64, Result<Uploaded>),
    /// Which removal the time to undo was for.
    ForgetRemoved(u64),
    Library(library::Msg),
    Project(ProjectMsg),
    Update(updates::Msg),
    /// Of which round of the viewer.
    Viewer(u64, viewer::Update),
    /// The first page of a draft was read, or could not be.
    Thumb(ChapterId, Option<Thumb>),
    Network(u64, crate::error::Result<Option<Synced>>),
    /// Of that look: what admins ask of this computer.
    Wanted(u64, crate::error::Result<Vec<Wanted>>),
}

/// The small things that survive a restart.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Meta {
    paused: bool,
    next_id: ChapterId,
    /// About KomikDex, which had no name in 1.0.0.
    #[serde(flatten)]
    komikdex: Kept,
    // Not in 1.1.0.
    next_site: SiteId,
    /// Chosen last for a series.
    sites: Option<Vec<SiteId>>,
}

pub(super) struct Actor {
    pub data_dir: PathBuf,
    pub options: ProcessOptions,
    pub open_browser: OpenBrowser,
    pub site_tokens: SiteTokens,
    pub delays: Delays,
    pub tx: mpsc::UnboundedSender<Msg>,
    pub db: Db,
    saved: Saved,
    publisher: Publisher,
    _lock: File,

    /// KomikDex first; that one is always there.
    pub sites: Vec<Site>,
    pub next_site: SiteId,
    /// Chosen last for a series, until then every site is.
    pub last_sites: Option<Vec<SiteId>>,
    /// No longer listed, but an approval may still be on its way.
    pub removed: Vec<Site>,
    pub adding: Adding,
    /// Only the newest search for a site counts.
    pub add_id: u64,
    pub updates: Updates,

    pub drafts: Vec<DraftItem>,
    pub queue: Vec<QueueItem>,
    pub bin: Bin,
    next_id: ChapterId,

    pub search: Search,
    search_id: u64,
    search_task: Option<AbortHandle>,
    pub adding_title: AddingTitle,
    /// Only the newest lookup counts.
    pub lookup_id: u64,
    pub unreviewed: BTreeSet<String>,
    pub paused: bool,
    pub running: Option<Running>,
    pub runs: u64,

    /// Turns times of the clock on the wall into moments.
    pub zone: Zone,
    pub awake: Awake,
    pub scanning: usize,
    pub library: LibraryState,
    pub viewer: ViewerState,
    pub project: ProjectState,
    /// One is being read; they are read one at a time.
    pub reading_thumb: bool,
    pub network: NetworkState,
    /// Tells a library job to let uploads go first.
    pub uploading: watch::Sender<bool>,
    pub notice: Option<String>,
    pub stopping: bool,
}

impl Actor {
    pub fn new(
        config: Config,
        tx: mpsc::UnboundedSender<Msg>,
        publisher: Publisher,
        lock: File,
    ) -> Result<Self> {
        let (db, damaged) = Db::open(&config.data_dir)?;
        let saved = db.load()?;
        let meta: Meta = serde_json::from_str(&saved.meta).unwrap_or_default();
        let drafts: Vec<DraftItem> = saved
            .drafts
            .iter()
            .filter_map(|row| DraftItem::read(row))
            .collect();
        let queue: Vec<QueueItem> = saved
            .queue
            .iter()
            .filter_map(|row| serde_json::from_str(row).ok())
            .collect();
        let used = drafts.iter().map(|d| d.id);
        let next_id = used
            .chain(queue.iter().map(|q| q.id))
            .max()
            .map_or(0, |id| id.saturating_add(1))
            .max(meta.next_id);
        let unreadable = drafts.len() < saved.drafts.len() || queue.len() < saved.queue.len();
        let notice = (damaged || unreadable).then(|| {
            "Sebagian data unggahan di komputer ini rusak dan tidak bisa dibuka. Tambahkan lagi folder yang hilang."
                .to_string()
        });

        let library = LibraryState::open(&config.data_dir)?;
        let options = ProcessOptions {
            quality: library.store().upload_quality()?,
            ..config.process
        };

        let project = ProjectState::open(library.store())?;
        let mut actor = Self {
            data_dir: config.data_dir,
            options,
            open_browser: config.open_browser,
            site_tokens: config.site_tokens,
            delays: config.delays,
            tx,
            db,
            saved,
            publisher,
            _lock: lock,
            sites: Vec::new(),
            next_site: meta.next_site.max(KOMIKDEX + 1),
            last_sites: meta.sites,
            removed: Vec::new(),
            adding: Adding::default(),
            add_id: 0,
            updates: Updates::new(config.update),
            drafts,
            queue,
            bin: Bin::default(),
            next_id,
            search: Search::default(),
            search_id: 0,
            search_task: None,
            adding_title: AddingTitle::default(),
            lookup_id: 0,
            unreviewed: BTreeSet::new(),
            paused: meta.paused,
            running: None,
            runs: 0,
            zone: config.zone,
            awake: Awake::new(config.keep_awake),
            scanning: 0,
            library,
            viewer: ViewerState::default(),
            project,
            reading_thumb: false,
            network: NetworkState::default(),
            uploading: watch::Sender::new(false),
            notice,
            stopping: false,
        };
        let api = actor.client(KOMIKDEX, &config.api_base)?;
        actor.sites.push(Site::new(
            KOMIKDEX,
            KOMIKDEX_NAME.into(),
            api,
            config.token_store,
            meta.komikdex,
            &config.delays,
        ));
        let rows = std::mem::take(&mut actor.saved.sites);
        actor.read_sites(&rows);
        actor.saved.sites = rows;
        if actor.drop_strangers() || actor.sites.len() <= actor.saved.sites.len() {
            actor.notice = Some(
                "Sebagian data situs di komputer ini rusak dan tidak bisa dibuka. Tambahkan lagi situs yang hilang."
                    .into(),
            );
        }
        actor.publisher.publish(actor.snapshot());
        Ok(actor)
    }

    /// Forgets what goes to sites that are no longer there.
    fn drop_strangers(&mut self) -> bool {
        let known: HashSet<SiteId> = self.sites.iter().map(|site| site.id).collect();
        let mut dropped = false;
        let mut stays = |site: &SiteId| {
            let stays = known.contains(site);
            dropped |= !stays;
            stays
        };
        self.queue.retain(|item| stays(&item.site));
        for draft in &mut self.drafts {
            draft.targets.retain(|to| stays(&to.site));
        }
        if let Some(chosen) = &mut self.last_sites {
            chosen.retain(&mut stays);
        }
        self.last_sites = self.last_sites.take().filter(|chosen| !chosen.is_empty());
        for index in 0..self.drafts.len() {
            if self.drafts[index].targets.is_empty() {
                self.drafts[index].targets = self.destinations(&self.default_sites());
            }
        }
        dropped
    }

    pub async fn run(mut self, mut inbox: mpsc::UnboundedReceiver<Msg>) {
        let loading = |site: &&Site| matches!(site.account, Account::Loading);
        let loading: Vec<SiteId> = self.sites.iter().filter(loading).map(|s| s.id).collect();
        for id in loading {
            self.check_me(id);
        }
        for index in 0..self.drafts.len() {
            self.find_mangas(index);
        }
        for id in self.sites.iter().map(|site| site.id).collect::<Vec<_>>() {
            self.need_all_chapters(id);
        }
        self.clean_work();
        self.clean_views();
        self.start_project();
        self.read_backup_folder();
        self.plan_update_checks();
        self.look_for_backup_later();
        loop {
            self.next_searches();
            self.pump();
            self.tell_uploading();
            self.start_due_backup();
            self.next_thumb();
            self.share_plans();
            self.awake.follow(self.working());
            self.save();
            self.publisher.publish(self.snapshot());
            if self.stopping && self.running.is_none() && !self.library_busy() {
                break;
            }
            // The actor holds a sender, so the channel never closes under it.
            let Some(message) = inbox.recv().await else {
                break;
            };
            self.handle(message);
        }
    }

    fn handle(&mut self, message: Msg) {
        match message {
            Msg::Command(command) if !self.stopping => self.command(command),
            Msg::Command(_) => {}
            Msg::Shutdown => {
                self.stopping = true;
                self.cancel_logins();
                self.forget_removed();
                self.stop_running(crate::engine::queue::Stop::Keep);
                self.stop_library_job();
                self.updates.cancel();
                self.close_viewer();
            }
            Msg::Scanned(scanned) => self.scanned(scanned, None),
            Msg::Searched(id, result) => self.searched(id, result),
            Msg::Site(site, message) => self.site_message(site, message),
            Msg::SiteFound(id, result) => self.site_found(id, result),
            Msg::Progress(run, event) => self.progress(run, event),
            Msg::Uploaded(run, result) => self.uploaded(run, result),
            Msg::ForgetRemoved(round) => self.forget_removed_after(round),
            Msg::Library(message) => self.library_message(message),
            Msg::Project(message) => self.project_message(message),
            Msg::Update(message) => self.update_message(message),
            Msg::Viewer(round, update) => self.viewer_message(round, update),
            Msg::Thumb(id, thumb) => self.thumb_read(id, thumb),
            Msg::Network(round, result) => self.network_synced(round, result),
            Msg::Wanted(look, result) => self.wanted_found(look, result),
        }
    }

    fn command(&mut self, command: Command) {
        match command {
            Command::SignIn(site) => self.sign_in(site),
            Command::CancelSignIn(site) => self.cancel_sign_in(site),
            Command::SignOut(site) => self.sign_out(site),
            Command::AddSite(address) => self.add_site(address),
            Command::CloseAddSite => self.close_add_site(),
            Command::RemoveSite(site) => self.remove_site(site),
            Command::AddPaths(paths) => self.add_paths(paths),
            Command::SetSite(ids, site, on) => self.set_site(&ids, site, on),
            Command::SearchManga(site, query) => self.search_manga(site, query),
            Command::SetManga(ids, site, manga) => self.set_manga(&ids, site, manga),
            Command::OpenNewTitle(round, query) => self.open_new_title(round, query),
            Command::LookUpTitle(query) => self.look_up_title(query),
            Command::AddTitle(ids, title) => self.add_title(ids, *title),
            Command::SetNumber(id, number) => {
                if let Some(draft) = self.draft_mut(id) {
                    draft.number = number;
                }
            }
            Command::SetTitle(id, title) => {
                if let Some(draft) = self.draft_mut(id) {
                    draft.title = title;
                }
            }
            Command::SetGroup(ids, group) => {
                for draft in self.drafts.iter_mut().filter(|d| ids.contains(&d.id)) {
                    if let Some(to) = draft.to_mut(KOMIKDEX) {
                        to.group = Some(group);
                        self.sites[0].last_group = Some(group);
                    }
                }
            }
            Command::SetPlan(ids, plan) => {
                for draft in self.drafts.iter_mut().filter(|d| ids.contains(&d.id)) {
                    draft.plan = plan;
                    draft.own_time = None;
                }
            }
            Command::SetTime(id, time) => {
                if let Some(draft) = self.draft_mut(id) {
                    draft.own_time = time;
                }
            }
            Command::Start(ids) => self.start(&ids),
            Command::Remove(ids) => self.remove(&ids),
            Command::UndoRemove => self.undo_remove(),
            Command::Retry(ids) => self.retry(&ids),
            Command::Pause => self.pause(),
            Command::Resume => self.resume(),
            Command::ClearFinished => self.clear_finished(),
            Command::LoadLibrary => self.want_library(),
            Command::SetBackupFolder(folder) => self.set_backup_folder(folder),
            Command::StartBackup(mangas) => self.start_backup(&mangas),
            Command::StartBackupOf(scope) => self.start_backup_of(scope),
            Command::NetworkAsked => self.answer_network(None),
            Command::CheckMissing(mangas) => self.check_missing(&mangas),
            Command::RepairMissing => self.repair_missing(),
            Command::AnswerNetwork(join) => self.answer_network(Some(join)),
            Command::SetSends(sends) => self.set_sends(sends),
            Command::AnswerRequests(chapters, send) => self.answer_requests(&chapters, send),
            Command::StartOptimize(mangas) => self.start_optimize(mangas),
            Command::SetOptimizeSettings(settings) => self.set_optimize_settings(settings),
            Command::SetAllThreads(all) => self.set_all_threads(all),
            Command::SetUploadQuality(quality) => self.set_upload_quality(quality),
            Command::PreviewOptimize {
                mangas,
                settings,
                nth,
            } => self.preview_optimize(mangas, settings, nth),
            Command::EstimateOptimize { mangas, tries } => self.estimate_optimize(mangas, tries),
            Command::StopLibraryJob => {
                self.library.auto.stopped_by_person();
                self.stop_library_job();
            }
            Command::SetBackupPlan(plan) => self.set_backup_plan(plan),
            Command::RestoreBackup(folder) => self.restore_backup(folder),
            Command::RestoreImages(chapter) => self.restore_images(chapter),
            Command::CheckAccount => self.recheck(KOMIKDEX, self.delays.recheck),
            Command::OpenViewer(source) => self.open_viewer(source),
            Command::ViewPages(want) => self.view_pages(want),
            Command::CloseViewer => self.close_viewer(),
            Command::CheckVersion => {
                self.check_version();
                self.check_update();
            }
            Command::DownloadUpdate => self.download_update(),
            Command::CancelUpdate => self.cancel_update(),
            Command::InstallUpdate => self.install_update(),
            Command::SetProjectFolder(folder) => self.set_project_folder(folder),
            Command::ReadProject => self.read_project(),
            Command::HideProject(hidden) => self.hide_project(hidden),
            Command::PickVersion {
                title,
                chapter,
                kind,
                path,
            } => self.pick_version(&title, &chapter, kind, path),
            Command::PrepareChapters(chapters) => self.prepare_chapters(&chapters),
            Command::SearchTranslations { query, title } => self.search_translations(query, title),
            Command::AddPromos(paths) => self.add_promos(paths),
            Command::SetPromo(promo) => self.set_promo(promo),
            Command::RemovePromo(id) => self.remove_promo(id),
            Command::SetPlacement(placement) => self.set_placement(placement),
        }
    }

    pub fn new_id(&mut self) -> ChapterId {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn draft_mut(&mut self, id: ChapterId) -> Option<&mut DraftItem> {
        self.drafts.iter_mut().find(|d| d.id == id)
    }

    pub fn after(&self, delay: Duration, message: Msg) {
        let tx = self.tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            let _ = tx.send(message);
        });
    }

    // Folders

    fn add_paths(&mut self, paths: Vec<PathBuf>) {
        self.scanning += 1;
        self.notice = None;
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let scanned = tokio::task::spawn_blocking(move || scan::scan(&paths))
                .await
                .unwrap_or_else(|_| Scanned {
                    chapters: Vec::new(),
                    notice: Some("Folder tidak bisa dibaca. Coba tambahkan lagi.".into()),
                });
            let _ = tx.send(Msg::Scanned(scanned));
        });
    }

    /// `only` is where a backup goes back to.
    pub fn scanned(&mut self, scanned: Scanned, only: Option<SiteId>) {
        self.scanning = self.scanning.saturating_sub(1);
        if scanned.notice.is_some() {
            self.notice = scanned.notice;
        }
        let mut listed: HashSet<PathBuf> = self
            .drafts
            .iter()
            .map(|d| d.key.clone())
            .chain(self.queue.iter().map(|q| q.key.clone()))
            .collect();
        for id in self.sites.iter().map(|site| site.id).collect::<Vec<_>>() {
            self.search_again(id);
        }
        let mut backed_mangas = HashSet::new();
        for chapter in scanned.chapters {
            if !listed.insert(chapter.key.clone()) {
                continue;
            }
            // Added again, so putting it back would list it twice.
            if self.bin.holds_folder(&chapter.key) {
                self.forget_removed();
            }
            let names: Vec<String> = chapter
                .key
                .ancestors()
                .map(|p| match p.file_name() {
                    Some(name) => name.to_string_lossy().into_owned(),
                    // A drive or the file system root.
                    None => "C:".into(),
                })
                .collect();
            let folder_name = names.first().cloned().unwrap_or_default();
            let parents: Vec<&str> = names.iter().skip(1).map(String::as_str).collect();
            let mut parsed = names::parse(&folder_name, &parents);
            if let Some((series, number)) = self.project.known.remove(&chapter.key) {
                parsed.series = series;
                parsed.number = number;
                parsed.title.clear();
            }
            // One that joins a series goes where the others go.
            let key = normalise(&parsed.series);
            let joined = self
                .drafts
                .iter()
                .find(|d| !key.is_empty() && d.series_key() == key);
            let sites = match (only, joined) {
                (Some(only), _) => vec![only],
                (None, Some(other)) => other.targets.iter().map(|to| to.site).collect(),
                (None, None) => self.default_sites(),
            };
            let targets = self.destinations(&sites);
            let id = self.new_id();
            self.drafts.push(DraftItem {
                id,
                folder: chapter.folder,
                key: chapter.key,
                series: parsed.series,
                number: parsed.number,
                title: parsed.title,
                pages: chapter.pages,
                bytes: chapter.bytes,
                no_pages: chapter.problem == Some(Problem::NoPages),
                unreadable: chapter.problem == Some(Problem::Unreadable),
                warnings: chapter.warnings,
                plan: Default::default(),
                own_time: None,
                targets,
                manga: None,
                group: None,
                backup: chapter.backup.is_some(),
                thumb: None,
            });
            if let Some(backup) = chapter.backup {
                let home = self.site_of_backup(&backup.site);
                if let Some(home) = home {
                    backed_mangas.insert((home, backup.manga_id.clone()));
                }
                self.describe_from_backup(self.drafts.len() - 1, home, *backup);
            }
            self.find_mangas(self.drafts.len() - 1);
        }
        for (site, manga) in backed_mangas {
            self.check_manga(site, manga);
        }
    }

    /// A backup says what the chapter is, so nothing is read from the names.
    /// `home` is the site it was made of, if that is still listed.
    fn describe_from_backup(&mut self, index: usize, home: Option<SiteId>, backup: Manifest) {
        let draft = &mut self.drafts[index];
        draft.series = backup.manga_title.clone();
        draft.number = backup.number.to_string();
        draft.title = backup.title;
        let Some((id, site)) = home.and_then(|id| Some((id, self.site(id)?))) else {
            return;
        };
        let default = site.default_group();
        let known = site.groups_fetched || !site.groups.is_empty();
        let group = backup
            .group_id
            .filter(|id| !known || site.groups.iter().any(|g| g.id == *id));
        let draft = &mut self.drafts[index];
        let listed = draft.to(id).is_some();
        if listed && backup.group_id.is_some() && group.is_none() {
            let name = backup.group_name.as_deref().unwrap_or("lain");
            draft.warnings.push(format!(
                "Di cadangan, chapter ini dari grup {name}, tapi akun ini bukan anggotanya. Cek grupnya sebelum mengunggah."
            ));
        }
        // Other sites have the title under another id.
        if let Some(to) = draft.to_mut(id) {
            to.group = group.or(default);
            to.manga = Some(Manga {
                id: backup.manga_id.clone(),
                title: backup.manga_title,
            });
            self.need_chapters(id, &backup.manga_id);
        }
    }

    // Titles

    pub fn find_mangas(&mut self, index: usize) {
        let to = self.drafts[index].targets.iter();
        for id in to.map(|to| to.site).collect::<Vec<_>>() {
            self.find_manga(index, id);
        }
    }

    /// Fills in the manga from memory, or queues a search for the series.
    pub fn find_manga(&mut self, index: usize, id: SiteId) {
        let Some(draft) = self.drafts.get_mut(index) else {
            return;
        };
        let key = draft.series_key();
        let Some(to) = draft.to_mut(id) else {
            return;
        };
        let Some(site) = self.sites.iter_mut().find(|site| site.id == id) else {
            return;
        };
        if to.manga.is_some() || to.searching || key.is_empty() {
            return;
        }
        if let Some(manga) = self.db.remembered(id, &key) {
            let manga_id = manga.id.clone();
            to.manga = Some(manga.into());
            self.need_chapters(id, &manga_id);
        } else if let Some((found, suggestions)) = site.matches.get(&key) {
            to.manga = found.clone().map(Manga::from);
            to.suggestions = suggestions.clone();
            if let Some(manga) = found.clone() {
                self.need_chapters(id, &manga.id);
            }
        } else {
            to.searching = true;
            if site.matching.as_ref() != Some(&key) && !site.match_queue.contains(&key) {
                site.match_queue.push_back(key);
            }
        }
    }

    /// Series whose search could not reach the server.
    pub fn search_again(&mut self, id: SiteId) {
        for index in 0..self.drafts.len() {
            if let Some(to) = self.drafts[index].to_mut(id)
                && std::mem::take(&mut to.search_failed)
            {
                self.find_manga(index, id);
            }
        }
    }

    /// One series at a time on every site.
    fn next_searches(&mut self) {
        for at in 0..self.sites.len() {
            let site = &mut self.sites[at];
            let id = site.id;
            while site.matching.is_none() {
                let Some(key) = site.match_queue.pop_front() else {
                    break;
                };
                let waiting = self
                    .drafts
                    .iter()
                    .find(|d| d.to(id).is_some_and(|to| to.searching) && d.series_key() == key);
                let Some(query) = waiting.map(|d| d.series.clone()) else {
                    continue;
                };
                site.matching = Some(key.clone());
                let (api, tx) = (site.api.clone(), self.tx.clone());
                let debounce = self.delays.search_debounce;
                tokio::spawn(async move {
                    tokio::time::sleep(debounce).await;
                    let result = api.search_manga(&query, SEARCH_LIMIT).await;
                    let _ = tx.send(Msg::Site(id, SiteMsg::Matched(key, result)));
                });
            }
        }
    }

    pub fn matched(&mut self, id: SiteId, key: String, result: Result<Vec<api::Manga>>) {
        let Some(site) = self.site_mut(id) else {
            return;
        };
        site.matching = None;
        let unreachable = result.as_ref().is_err_and(is_offline);
        if unreachable && site.signed_in() && !site.offline_start {
            self.check_later(id);
        }
        if let Err(error) = &result {
            self.sign_out_if_refused(id, error);
        }
        let answer = result.ok().map(|list| {
            if id == KOMIKDEX {
                self.note_unreviewed(&list);
            }
            let is_exact = |m: &api::Manga| {
                std::iter::once(m.title.as_str())
                    .chain(m.other_titles())
                    .any(|t| normalise(t) == key)
            };
            let (exact, others): (Vec<_>, Vec<_>) = list.into_iter().partition(is_exact);
            let single = exact.len() == 1;
            let suggestions: Vec<MangaRef> = exact
                .into_iter()
                .chain(others)
                .take(SUGGESTIONS)
                .map(|m| MangaRef {
                    id: m.id,
                    title: m.title,
                })
                .collect();
            let found = suggestions.first().filter(|_| single).cloned();
            (found, suggestions)
        });
        // A failed search is not remembered, so it is tried again later.
        let failed = answer.is_none();
        let (found, suggestions) = answer.clone().unwrap_or_default();
        if let Some(answer) = answer
            && let Some(site) = self.site_mut(id)
        {
            site.matches.insert(key.clone(), answer);
        }
        let mut any = false;
        for draft in &mut self.drafts {
            let same = draft.series_key() == key;
            if let Some(to) = draft.to_mut(id)
                && same
                && to.searching
            {
                to.searching = false;
                to.search_failed = failed;
                to.manga = found.clone().map(Manga::from);
                to.suggestions = suggestions.clone();
                any = true;
            }
        }
        if let Some(manga) = found.filter(|_| any) {
            self.need_chapters(id, &manga.id);
        }
    }

    pub fn search_manga(&mut self, site: SiteId, query: String) {
        if let Some(task) = self.search_task.take() {
            task.abort();
        }
        self.search_id += 1;
        let text = query.trim().to_string();
        self.search = Search {
            site,
            busy: !text.is_empty(),
            query,
            ..Search::default()
        };
        let api = self.site(site).map(|site| site.api.clone());
        let Some(api) = api.filter(|_| !text.is_empty()) else {
            self.search.busy = false;
            return;
        };
        let (tx, id) = (self.tx.clone(), self.search_id);
        let debounce = self.delays.search_debounce;
        let task = tokio::spawn(async move {
            tokio::time::sleep(debounce).await;
            let result = api.search_manga(&text, SEARCH_LIMIT).await;
            let _ = tx.send(Msg::Searched(id, result));
        });
        self.search_task = Some(task.abort_handle());
    }

    fn searched(&mut self, id: u64, result: Result<Vec<api::Manga>>) {
        if id != self.search_id {
            return;
        }
        self.search.busy = false;
        match result {
            Ok(list) => {
                self.back_online(self.search.site);
                if self.search.site == KOMIKDEX {
                    self.note_unreviewed(&list);
                }
                self.search.results = list
                    .into_iter()
                    .map(|m| MangaRef {
                        id: m.id,
                        title: m.title,
                    })
                    .collect();
            }
            Err(error) => {
                self.search.error = Some(error.message());
                self.sign_out_if_refused(self.search.site, &error);
            }
        }
    }

    /// Searching with a sign-in that ended. A WordPress site is left to its own checks.
    pub fn sign_out_if_refused(&mut self, id: SiteId, error: &Error) {
        let signed_in = self.site(id).is_some_and(Site::signed_in);
        if id == KOMIKDEX && signed_in && matches!(error, Error::SignedOut) {
            self.end_session(id, Some(error.message()));
        }
    }

    fn note_unreviewed(&mut self, list: &[api::Manga]) {
        for manga in list {
            if manga.is_draft {
                self.unreviewed.insert(manga.id.clone());
            } else {
                self.unreviewed.remove(&manga.id);
            }
        }
    }

    pub fn set_manga(&mut self, ids: &[ChapterId], site: SiteId, manga: MangaRef) {
        for draft in self.drafts.iter_mut().filter(|d| ids.contains(&d.id)) {
            let key = draft.series_key();
            let Some(to) = draft.to_mut(site) else {
                continue;
            };
            to.manga = Some(manga.clone().into());
            to.searching = false;
            if !key.is_empty()
                && let Err(error) = self.db.remember(site, &key, &manga)
            {
                self.notice = Some(error.message());
            }
        }
        self.need_chapters(site, &manga.id);
    }

    // Chapters a site already has

    pub fn need_all_chapters(&mut self, id: SiteId) {
        let to = self.drafts.iter().filter_map(|d| d.to(id));
        let mangas: Vec<String> = to
            .filter_map(|to| Some(to.manga.as_ref()?.id.clone()))
            .collect();
        for manga in mangas {
            self.need_chapters(id, &manga);
        }
    }

    pub fn need_chapters(&mut self, id: SiteId, manga: &str) {
        if let Some(site) = self.site_mut(id)
            && !site.existing.contains_key(manga)
            && !site.loading.contains(manga)
        {
            self.fetch_chapters(id, manga);
        }
    }

    pub fn refresh_chapters(&mut self, id: SiteId, manga: &str) {
        let Some(site) = self.site_mut(id) else {
            return;
        };
        if site.loading.contains(manga) {
            site.stale.insert(manga.to_string());
        } else {
            self.fetch_chapters(id, manga);
        }
    }

    fn fetch_chapters(&mut self, id: SiteId, manga: &str) {
        let Some(site) = self.site_mut(id) else {
            return;
        };
        site.loading.insert(manga.to_string());
        let (api, manga) = (site.api.clone(), manga.to_string());
        let asked = manga.clone();
        self.ask(id, async move { api.chapters(&asked).await }, |result| {
            SiteMsg::Chapters(manga, result)
        });
    }

    pub fn chapters(&mut self, id: SiteId, manga: String, result: Result<Vec<Chapter>>) {
        let Some(site) = self.site_mut(id) else {
            return;
        };
        site.loading.remove(&manga);
        // Unknown is not a problem: the upload checks again before it starts.
        if let Ok(chapters) = result {
            let list = chapters.iter().map(|c| (c.number, c.group_id())).collect();
            site.existing.insert(manga.clone(), list);
        }
        if site.stale.remove(&manga) {
            self.fetch_chapters(id, &manga);
        }
    }

    pub fn already_exists(&self, target: &Target) -> bool {
        let site = self.site(target.site);
        let list = site.and_then(|site| site.existing.get(&target.manga));
        let website = list.is_some_and(|list| {
            list.iter()
                .any(|&(number, group)| number == target.number && group == Some(target.group))
        });
        website
            || self
                .queue
                .iter()
                .any(|q| matches!(q.state, ItemState::Done) && q.target() == *target)
    }

    /// What stands in the way of every draft, in draft order, as are `times`.
    pub fn check(&self, times: &[Option<Publish>]) -> Vec<Checked> {
        let now = schedule::now();
        let targets: Vec<Vec<Option<Target>>> = self
            .drafts
            .iter()
            .map(|draft| draft.targets.iter().map(|to| draft.target(to)).collect())
            .collect();
        let queued: Vec<Target> = self
            .queue
            .iter()
            .filter(|q| !matches!(q.state, ItemState::Done))
            .map(QueueItem::target)
            .collect();
        let signed_out = |id: SiteId| {
            self.site(id)
                .is_none_or(|site| !matches!(site.account, Account::Loading) && !site.signed_in())
        };
        self.drafts
            .iter()
            .zip(&targets)
            .zip(times)
            .map(|((draft, own), publish)| {
                let mut checked = Checked::default();
                for (to, target) in draft.targets.iter().zip(own) {
                    let mut problems = Vec::new();
                    let mut add = |wrong: bool, problem| {
                        if wrong {
                            problems.push(problem);
                        }
                    };
                    // Without an account nothing else can be known.
                    let known = !signed_out(to.site);
                    add(!known, Problem::SignedOut);
                    add(known && to.manga.is_none(), Problem::NoManga);
                    add(known && to.group.is_none(), Problem::NoGroup);
                    if let Some(target) = target {
                        add(self.already_exists(target), Problem::AlreadyExists);
                        let all = targets.iter().flatten().flatten();
                        let twins = all.filter(|t| *t == target).count();
                        add(twins > 1 || queued.contains(target), Problem::Repeated);
                    }
                    checked.targets.push(problems);
                }
                let there = |of: &[Problem]| of.contains(&Problem::AlreadyExists);
                let everywhere = checked.targets.iter().all(|of| there(of));
                // A site that has it is left out while another one does not.
                let of_targets: Vec<Problem> = checked
                    .targets
                    .iter()
                    .filter(|of| everywhere || !there(of))
                    .flatten()
                    .copied()
                    .collect();

                let number = draft.number.trim();
                let late = |wrong: fn(i64, i64) -> bool| match *publish {
                    Some(Publish::At(at)) => wrong(at, now),
                    _ => false,
                };
                let of_target = |problem| of_targets.contains(&problem);
                checked.problems = [
                    (Problem::NoPages, draft.no_pages),
                    (Problem::Unreadable, draft.unreadable),
                    (Problem::SignedOut, of_target(Problem::SignedOut)),
                    (Problem::NoManga, of_target(Problem::NoManga)),
                    (Problem::NoNumber, number.is_empty()),
                    (
                        Problem::BadNumber,
                        !number.is_empty() && crate::engine::model::parse_number(number).is_none(),
                    ),
                    (Problem::NoGroup, of_target(Problem::NoGroup)),
                    (Problem::AlreadyExists, of_target(Problem::AlreadyExists)),
                    (Problem::Repeated, of_target(Problem::Repeated)),
                    (Problem::TimePassed, late(|at, now| at <= now)),
                    (
                        Problem::TimeTooFar,
                        late(|at, now| at > now + schedule::MAX_AHEAD),
                    ),
                ]
                .into_iter()
                .filter_map(|(problem, wrong)| wrong.then_some(problem))
                .collect();
                checked
            })
            .collect()
    }

    fn snapshot(&self) -> Snapshot {
        let times = self.publish_times();
        Snapshot {
            sites: self.sites.iter().map(Site::view).collect(),
            adding: self.adding.clone(),
            drafts: self
                .drafts
                .iter()
                .zip(self.check(&times))
                .zip(times)
                .map(|((d, checked), publish)| {
                    let extras = self.inserts(d, publish).map_or(0, |i| i.count());
                    d.view(checked, publish, extras)
                })
                .collect(),
            queue: self.queue_view(),
            upload_quality: self.options.quality,
            removed: self.removed_view(),
            paused: self.paused || self.waits_for_connection(),
            search: self.search.clone(),
            adding_title: self.adding_title.clone(),
            unreviewed: self.unreviewed.clone(),
            scanning: self.scanning > 0,
            notice: self.trouble().or_else(|| self.notice.clone()),
            library: self.library_view(),
            update: self.updates.update.clone(),
            viewing: self.viewer.viewing.clone(),
            project: self.project.view(),
        }
    }

    fn save(&mut self) {
        let meta = Meta {
            paused: self.paused,
            next_id: self.next_id,
            komikdex: self.komikdex().kept(),
            next_site: self.next_site,
            sites: self.last_sites.clone(),
        };
        // A folder name that is not valid text cannot be written; it is left out.
        let saved = Saved {
            sites: self.sites[1..].iter().filter_map(Site::saved).collect(),
            drafts: self
                .drafts
                .iter()
                .filter_map(|d| serde_json::to_string(d).ok())
                .collect(),
            queue: self
                .queue
                .iter()
                .filter_map(|q| serde_json::to_string(&q.saved()).ok())
                .collect(),
            meta: serde_json::to_string(&meta).unwrap_or_default(),
        };
        if saved != self.saved {
            match self.db.save(&saved) {
                Ok(()) => self.saved = saved,
                Err(error) => self.notice = Some(error.message()),
            }
        }
    }
}
