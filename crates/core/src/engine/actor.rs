//! The state and everything about it except running the queue (see `queue`).

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::File;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};
use tokio::task::AbortHandle;
use tokio_util::sync::CancellationToken;

use crate::api::{self, Api, Chapter, Group, Me, User};
use crate::auth::{self, LoginPrompt, TokenStore};
use crate::awake::Awake;
use crate::engine::db::{Db, Saved};
use crate::engine::library::{self, LibraryState};
use crate::engine::model::{DraftItem, ItemState, Manga, QueueItem, Target};
use crate::engine::names::{self, normalise};
use crate::engine::publish::Publisher;
use crate::engine::queue::{Running, is_offline};
use crate::engine::scan::{self, Scanned};
use crate::engine::updates::{self, Updates};
use crate::engine::{
    Account, ChapterId, Command, Config, Delays, GroupRef, MangaRef, OpenBrowser, Outdated,
    Problem, Search, Snapshot,
};
use crate::error::{Error, Result};
use crate::events::Event;
use crate::library::manifest::Manifest;
use crate::process::ProcessOptions;
use crate::schedule::{self, Publish, Zone};
use crate::upload::Uploaded;

const SUGGESTIONS: usize = 5;
const SEARCH_LIMIT: u32 = 10;

pub(super) enum Msg {
    Command(Command),
    Shutdown,
    Scanned(Scanned),
    Matched(String, Result<Vec<api::Manga>>),
    Searched(u64, Result<Vec<api::Manga>>),
    Chapters(String, Result<Vec<Chapter>>),
    Me(u64, Result<Me>),
    CheckAgain(u64),
    Groups(u64, Result<Vec<Group>>),
    LoginPrompt(u64, LoginPrompt),
    LoginDone(u64, Result<User>),
    Progress(u64, Event),
    Uploaded(u64, Result<Uploaded>),
    Reconnect(u64),
    Library(library::Msg),
    Update(updates::Msg),
    /// The server refused this version.
    Outdated,
}

/// The small things that survive a restart.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Meta {
    paused: bool,
    next_id: ChapterId,
    last_group: Option<i64>,
    name: Option<String>,
    groups: Vec<(i64, String)>,
}

pub(super) struct Actor {
    pub api: Arc<Api>,
    token_store: Arc<dyn TokenStore>,
    pub data_dir: PathBuf,
    pub options: ProcessOptions,
    open_browser: OpenBrowser,
    pub delays: Delays,
    pub tx: mpsc::UnboundedSender<Msg>,
    pub db: Db,
    saved: Saved,
    publisher: Publisher,
    _lock: File,

    account: Account,
    /// Answers for an earlier sign-in are ignored.
    pub session: u64,
    login: Option<CancellationToken>,
    name: Option<String>,
    pub groups: Vec<GroupRef>,
    /// The queue waits until it is known which groups this account has.
    pub groups_pending: bool,
    /// The website answered for this sign-in, even if with no group at all.
    groups_fetched: bool,
    last_group: Option<i64>,
    check_delay: Duration,
    /// Only the newest planned check runs.
    planned_check: u64,
    /// The session whose account is being checked right now.
    checking: Option<u64>,
    offline_start: bool,
    /// Set while the server refuses this version; not kept on disk.
    pub outdated: Option<Outdated>,
    pub updates: Updates,

    pub drafts: Vec<DraftItem>,
    pub queue: Vec<QueueItem>,
    next_id: ChapterId,

    search: Search,
    search_id: u64,
    search_task: Option<AbortHandle>,
    pub matches: HashMap<String, (Option<MangaRef>, Vec<MangaRef>)>,
    match_queue: VecDeque<String>,
    matching: Option<String>,

    /// (number, group) of the chapters the website has, per manga.
    pub existing: HashMap<String, Vec<(f64, Option<i64>)>>,
    loading: HashSet<String>,
    stale: HashSet<String>,

    pub paused: bool,
    pub running: Option<Running>,
    pub runs: u64,
    /// Set while waiting to try the connection again.
    pub reconnect: Option<u64>,
    pub reconnects: u64,
    pub reconnect_delay: Duration,
    pub lost_connection: bool,

    /// Turns times of the clock on the wall into moments.
    pub zone: Zone,
    pub awake: Awake,
    pub scanning: usize,
    pub library: LibraryState,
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
        let refused = tx.clone();
        let api = Api::new(&config.api_base, None)?
            .with_timing(config.delays.api)
            // Arrives before the answer of the request that found out.
            .with_outdated_hook(move || {
                let _ = refused.send(Msg::Outdated);
            });
        let api = Arc::new(api);
        let (db, damaged) = Db::open(&config.data_dir)?;
        let saved = db.load()?;
        let meta: Meta = serde_json::from_str(&saved.meta).unwrap_or_default();
        let drafts: Vec<DraftItem> = saved
            .drafts
            .iter()
            .filter_map(|row| serde_json::from_str(row).ok())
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

        let mut actor = Self {
            api,
            token_store: Arc::from(config.token_store),
            data_dir: config.data_dir,
            options: config.process,
            open_browser: config.open_browser,
            delays: config.delays,
            tx,
            db,
            saved,
            publisher,
            _lock: lock,
            account: Account::Loading,
            session: 0,
            login: None,
            name: meta.name,
            groups: meta
                .groups
                .into_iter()
                .map(|(id, name)| GroupRef { id, name })
                .collect(),
            groups_pending: false,
            groups_fetched: false,
            last_group: meta.last_group,
            check_delay: config.delays.reconnect_min,
            planned_check: 0,
            checking: None,
            offline_start: false,
            outdated: None,
            updates: Updates::new(config.update),
            drafts,
            queue,
            next_id,
            search: Search::default(),
            search_id: 0,
            search_task: None,
            matches: HashMap::new(),
            match_queue: VecDeque::new(),
            matching: None,
            existing: HashMap::new(),
            loading: HashSet::new(),
            stale: HashSet::new(),
            paused: meta.paused,
            running: None,
            runs: 0,
            reconnect: None,
            reconnects: 0,
            reconnect_delay: config.delays.reconnect_min,
            lost_connection: false,
            zone: config.zone,
            awake: Awake::new(config.keep_awake),
            scanning: 0,
            library,
            uploading: watch::Sender::new(false),
            notice,
            stopping: false,
        };
        match actor.token_store.load() {
            Ok(Some(token)) => actor.api.set_token(Some(token)),
            Ok(None) => actor.account = Account::SignedOut { reason: None },
            Err(error) => {
                actor.account = Account::SignedOut {
                    reason: Some(error.message()),
                };
            }
        }
        actor.publisher.publish(actor.snapshot());
        Ok(actor)
    }

    pub async fn run(mut self, mut inbox: mpsc::UnboundedReceiver<Msg>) {
        if matches!(self.account, Account::Loading) {
            self.check_me();
        }
        for index in 0..self.drafts.len() {
            self.find_manga(index);
        }
        let mangas: Vec<String> = self
            .drafts
            .iter()
            .filter_map(|d| Some(d.manga.as_ref()?.id.clone()))
            .collect();
        for manga in mangas {
            self.need_chapters(&manga);
        }
        self.read_backup_folder();
        self.plan_update_checks();
        self.look_for_backup_later();
        loop {
            self.next_search();
            self.pump();
            self.tell_uploading();
            self.start_due_backup();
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
                if let Some(login) = self.login.take() {
                    login.cancel();
                }
                self.stop_running(crate::engine::queue::Stop::Keep);
                self.stop_library_job();
                self.updates.cancel();
            }
            Msg::Scanned(scanned) => self.scanned(scanned),
            Msg::Matched(key, result) => self.matched(key, result),
            Msg::Searched(id, result) => self.searched(id, result),
            Msg::Chapters(manga, result) => self.chapters(manga, result),
            Msg::Me(session, result) if session == self.session => self.me(result),
            Msg::CheckAgain(id) if id == self.planned_check => self.check_me(),
            Msg::Groups(session, result) if session == self.session => self.groups(result),
            Msg::LoginPrompt(session, prompt) if session == self.session => {
                self.account = Account::SigningIn {
                    code: prompt.user_code,
                    url: prompt.verify_url,
                };
            }
            Msg::LoginDone(session, result) => self.login_done(session, result),
            Msg::Me(..) | Msg::CheckAgain(_) | Msg::Groups(..) | Msg::LoginPrompt(..) => {}
            Msg::Progress(run, event) => self.progress(run, event),
            Msg::Uploaded(run, result) => self.uploaded(run, result),
            Msg::Library(message) => self.library_message(message),
            Msg::Update(message) => self.update_message(message),
            Msg::Reconnect(id) => {
                if self.reconnect == Some(id) {
                    self.reconnect = None;
                }
            }
            Msg::Outdated => self.hold_for_update(),
        }
    }

    /// Stops all work the way closing the app does, so that nothing is lost.
    fn hold_for_update(&mut self) {
        // Gone again if "check again" overtook the message.
        let Some(outdated) = self.api.outdated() else {
            return;
        };
        self.outdated = Some(outdated);
        self.stop_running(crate::engine::queue::Stop::Keep);
        self.stop_library_job();
        self.reconnect = None;
        self.lost_connection = false;
        self.offline_start = false;
        self.planned_check += 1;
        self.check_update();
    }

    fn check_version(&mut self) {
        if self.outdated.take().is_none() {
            return;
        }
        self.api.forget_outdated();
        self.library.clear_error();
        if self.signed_in() {
            // The queue waits until the answer is there.
            self.groups_pending = true;
            self.check_me();
        } else {
            // Nothing to resume, but the banner must not go away for good
            // while the server still refuses.
            let api = self.api.clone();
            tokio::spawn(async move { api.search_manga("", 1).await });
        }
    }

    fn command(&mut self, command: Command) {
        match command {
            Command::SignIn => self.sign_in(),
            Command::CancelSignIn => {
                if let Some(login) = self.login.take() {
                    login.cancel();
                    self.session += 1;
                    self.account = Account::SignedOut { reason: None };
                }
            }
            Command::SignOut => self.sign_out(),
            Command::AddPaths(paths) => self.add_paths(paths),
            Command::SearchManga(query) => self.search_manga(query),
            Command::SetManga(ids, manga) => self.set_manga(&ids, manga),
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
                    draft.group = Some(group);
                    self.last_group = Some(group);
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
            Command::Retry(ids) => self.retry(&ids),
            Command::Pause => self.pause(),
            Command::Resume => self.resume(),
            Command::ClearFinished => self.queue.retain(|q| !matches!(q.state, ItemState::Done)),
            Command::LoadLibrary => self.want_library(),
            Command::SetBackupFolder(folder) => self.set_backup_folder(folder),
            Command::StartBackup(mangas) => self.start_backup(mangas),
            Command::StartOptimize(mangas) => self.start_optimize(mangas),
            Command::SetOptimizeSettings(settings) => self.set_optimize_settings(settings),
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
            Command::CheckVersion => {
                self.check_version();
                self.check_update();
            }
            Command::DownloadUpdate => self.download_update(),
            Command::CancelUpdate => self.cancel_update(),
            Command::InstallUpdate => self.install_update(),
        }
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

    // Account

    pub fn signed_in(&self) -> bool {
        matches!(self.account, Account::SignedIn { .. })
    }

    fn check_me(&mut self) {
        if self.checking == Some(self.session) {
            return;
        }
        self.checking = Some(self.session);
        self.planned_check += 1;
        let (api, tx, session) = (self.api.clone(), self.tx.clone(), self.session);
        tokio::spawn(async move {
            let _ = tx.send(Msg::Me(session, api.me().await));
        });
    }

    /// The server was reached, or may be again: no need to wait for the planned check.
    pub fn back_online(&mut self) {
        if self.offline_start {
            self.check_me();
        }
    }

    fn me(&mut self, result: Result<Me>) {
        self.checking = None;
        match result {
            Ok(me) => self.welcome(&me.user),
            Err(error @ (Error::SignedOut | Error::NotSignedIn)) => {
                self.end_session(Some(error.message()));
            }
            // Too old says nothing about the sign-in.
            Err(Error::Outdated { .. }) => self.assume_signed_in(),
            // Offline is not signed out.
            Err(_) => {
                self.assume_signed_in();
                self.offline_start = true;
                self.check_later();
            }
        }
    }

    fn assume_signed_in(&mut self) {
        let name = self.name.clone().unwrap_or_else(|| "akunmu".into());
        self.account = Account::SignedIn { name };
        self.groups_pending = false;
        self.default_groups();
    }

    fn check_later(&mut self) {
        self.planned_check += 1;
        self.after(self.check_delay, Msg::CheckAgain(self.planned_check));
        self.check_delay = (self.check_delay * 2).min(self.delays.reconnect_max);
    }

    fn welcome(&mut self, user: &User) {
        let name = user.label().to_string();
        self.name = Some(name.clone());
        self.account = Account::SignedIn { name };
        self.offline_start = false;
        self.groups_pending = true;
        self.fetch_groups();
        self.search_again();
        let mangas: Vec<String> = self
            .drafts
            .iter()
            .filter_map(|d| Some(d.manga.as_ref()?.id.clone()))
            .collect();
        for manga in mangas {
            self.need_chapters(&manga);
        }
        self.library_signed_in();
    }

    /// Series whose search could not reach the server.
    fn search_again(&mut self) {
        for index in 0..self.drafts.len() {
            if std::mem::take(&mut self.drafts[index].search_failed) {
                self.find_manga(index);
            }
        }
    }

    fn fetch_groups(&self) {
        let (api, tx, session) = (self.api.clone(), self.tx.clone(), self.session);
        tokio::spawn(async move {
            let _ = tx.send(Msg::Groups(session, api.groups().await));
        });
    }

    fn groups(&mut self, result: Result<Vec<Group>>) {
        self.groups_pending = false;
        match result {
            Ok(groups) => {
                self.check_delay = self.delays.reconnect_min;
                self.groups = groups
                    .into_iter()
                    .map(|g| GroupRef {
                        id: g.id,
                        name: g.name,
                    })
                    .collect();
                self.groups_fetched = true;
                if self.groups.is_empty() {
                    // A group left over from before cannot be used any more.
                    for draft in &mut self.drafts {
                        draft.group = None;
                    }
                }
                self.default_groups();
                self.check_queue_groups();
            }
            Err(error @ (Error::SignedOut | Error::NotSignedIn)) => {
                self.end_session(Some(error.message()));
            }
            Err(Error::Outdated { .. }) => {}
            Err(_) => self.check_later(),
        }
    }

    /// The only group, or the one used last.
    fn default_group(&self) -> Option<i64> {
        match self.groups.as_slice() {
            [only] => Some(only.id),
            groups => self
                .last_group
                .filter(|last| groups.iter().any(|g| g.id == *last)),
        }
    }

    fn default_groups(&mut self) {
        if self.groups.is_empty() {
            return;
        }
        let default = self.default_group();
        let groups = &self.groups;
        for draft in &mut self.drafts {
            if !draft
                .group
                .is_some_and(|id| groups.iter().any(|g| g.id == id))
            {
                draft.group = default;
            }
        }
    }

    fn sign_in(&mut self) {
        if !matches!(self.account, Account::SignedOut { .. }) || self.outdated.is_some() {
            return;
        }
        self.session += 1;
        self.account = Account::SigningIn {
            code: String::new(),
            url: String::new(),
        };
        let cancel = CancellationToken::new();
        self.login = Some(cancel.clone());
        let (api, store, open) = (
            self.api.clone(),
            self.token_store.clone(),
            self.open_browser.clone(),
        );
        let (tx, session) = (self.tx.clone(), self.session);
        let device = gethostname::gethostname().to_string_lossy().into_owned();
        tokio::spawn(async move {
            let prompts = tx.clone();
            let prompt = move |p: &LoginPrompt| {
                let prompt = LoginPrompt {
                    user_code: p.user_code.clone(),
                    verify_url: p.verify_url.clone(),
                };
                let _ = prompts.send(Msg::LoginPrompt(session, prompt));
            };
            let open = move |url: &url::Url| open(url);
            let result = auth::login(&api, &device, store.as_ref(), &open, &prompt, &cancel).await;
            let _ = tx.send(Msg::LoginDone(session, result));
        });
    }

    fn login_done(&mut self, session: u64, result: Result<User>) {
        if session != self.session {
            // Approved just as it was cancelled.
            if result.is_ok() && !self.signed_in() && self.login.is_none() {
                self.forget_token();
            }
            return;
        }
        self.login = None;
        match result {
            Ok(user) => self.welcome(&user),
            Err(error) => {
                // The window has its own words for an old version.
                let silent = matches!(error, Error::Cancelled | Error::Outdated { .. });
                let reason = (!silent).then(|| error.message());
                self.account = Account::SignedOut { reason };
            }
        }
    }

    fn forget_token(&mut self) {
        self.api.set_token(None);
        if let Err(error) = self.token_store.delete() {
            self.notice = Some(error.message());
        }
    }

    /// Keeps the queue: it continues after signing in again.
    pub fn end_session(&mut self, reason: Option<String>) {
        self.session += 1;
        if let Some(login) = self.login.take() {
            login.cancel();
        }
        self.forget_token();
        self.account = Account::SignedOut { reason };
        self.offline_start = false;
        self.planned_check += 1;
        self.groups_pending = false;
        self.groups.clear();
        self.groups_fetched = false;
        self.stop_running(crate::engine::queue::Stop::Keep);
        self.library_signed_out();
    }

    fn sign_out(&mut self) {
        // A separate client, so a new sign-in cannot be affected by the old one.
        if let Ok(Some(token)) = self.token_store.load()
            && let Ok(api) = Api::new(self.api.base().as_str(), Some(token))
        {
            let api = api.with_timing(self.delays.api);
            tokio::spawn(async move { api.logout().await });
        }
        self.end_session(None);
        self.name = None;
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

    pub fn scanned(&mut self, scanned: Scanned) {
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
        self.search_again();
        let mut backed_mangas = HashSet::new();
        for chapter in scanned.chapters {
            if !listed.insert(chapter.key.clone()) {
                continue;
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
            let parsed = names::parse(&folder_name, &parents);
            self.drafts.push(DraftItem {
                id: self.next_id,
                folder: chapter.folder,
                key: chapter.key,
                series: parsed.series,
                manga: None,
                searching: false,
                suggestions: Vec::new(),
                number: parsed.number,
                title: parsed.title,
                group: self.default_group(),
                pages: chapter.pages,
                bytes: chapter.bytes,
                no_pages: chapter.problem == Some(Problem::NoPages),
                unreadable: chapter.problem == Some(Problem::Unreadable),
                search_failed: false,
                warnings: chapter.warnings,
                plan: Default::default(),
                own_time: None,
            });
            self.next_id += 1;
            if let Some(backup) = chapter.backup {
                backed_mangas.insert(backup.manga_id.clone());
                self.describe_from_backup(self.drafts.len() - 1, *backup);
            }
            self.find_manga(self.drafts.len() - 1);
        }
        for manga in backed_mangas {
            self.check_manga(manga);
        }
    }

    /// A backup says what the chapter is, so nothing is read from the names.
    fn describe_from_backup(&mut self, index: usize, backup: Manifest) {
        let default = self.default_group();
        let known = self.groups_fetched || !self.groups.is_empty();
        let group = backup
            .group_id
            .filter(|id| !known || self.groups.iter().any(|g| g.id == *id));
        let draft = &mut self.drafts[index];
        if backup.group_id.is_some() && group.is_none() {
            let name = backup.group_name.as_deref().unwrap_or("lain");
            draft.warnings.push(format!(
                "Di cadangan, chapter ini dari grup {name}, tapi akun ini bukan anggotanya. Cek grupnya sebelum mengunggah."
            ));
        }
        draft.group = group.or(default);
        draft.series = backup.manga_title.clone();
        draft.number = backup.number.to_string();
        draft.title = backup.title;
        draft.manga = Some(Manga {
            id: backup.manga_id.clone(),
            title: backup.manga_title,
        });
        self.need_chapters(&backup.manga_id);
    }

    // Titles

    /// Fills in the manga from memory, or queues a search for the series.
    pub fn find_manga(&mut self, index: usize) {
        let Some(draft) = self.drafts.get_mut(index) else {
            return;
        };
        let key = draft.series_key();
        if draft.manga.is_some() || draft.searching || key.is_empty() {
            return;
        }
        if let Some(manga) = self.db.remembered(&key) {
            let id = manga.id.clone();
            draft.manga = Some(manga.into());
            self.need_chapters(&id);
        } else if let Some((found, suggestions)) = self.matches.get(&key) {
            draft.manga = found.clone().map(Manga::from);
            draft.suggestions = suggestions.clone();
            if let Some(manga) = found.clone() {
                self.need_chapters(&manga.id);
            }
        } else {
            draft.searching = true;
            if self.matching.as_ref() != Some(&key) && !self.match_queue.contains(&key) {
                self.match_queue.push_back(key);
            }
        }
    }

    /// One series at a time.
    fn next_search(&mut self) {
        while self.matching.is_none() {
            let Some(key) = self.match_queue.pop_front() else {
                return;
            };
            let waiting = self
                .drafts
                .iter()
                .find(|d| d.searching && d.series_key() == key);
            let Some(query) = waiting.map(|d| d.series.clone()) else {
                continue;
            };
            self.matching = Some(key.clone());
            let (api, tx) = (self.api.clone(), self.tx.clone());
            let debounce = self.delays.search_debounce;
            tokio::spawn(async move {
                tokio::time::sleep(debounce).await;
                let result = api.search_manga(&query, SEARCH_LIMIT).await;
                let _ = tx.send(Msg::Matched(key, result));
            });
        }
    }

    fn matched(&mut self, key: String, result: Result<Vec<api::Manga>>) {
        self.matching = None;
        if result.as_ref().is_err_and(is_offline) && self.signed_in() && !self.offline_start {
            self.check_later();
        }
        let answer = result.ok().map(|list| {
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
        if let Some(answer) = answer {
            self.matches.insert(key.clone(), answer);
        }
        let mut any = false;
        for draft in &mut self.drafts {
            if draft.searching && draft.series_key() == key {
                draft.searching = false;
                draft.search_failed = failed;
                draft.manga = found.clone().map(Manga::from);
                draft.suggestions = suggestions.clone();
                any = true;
            }
        }
        if let Some(manga) = found.filter(|_| any) {
            self.need_chapters(&manga.id);
        }
    }

    fn search_manga(&mut self, query: String) {
        if let Some(task) = self.search_task.take() {
            task.abort();
        }
        self.search_id += 1;
        let text = query.trim().to_string();
        self.search = Search {
            busy: !text.is_empty(),
            query,
            ..Search::default()
        };
        if text.is_empty() {
            return;
        }
        let (api, tx, id) = (self.api.clone(), self.tx.clone(), self.search_id);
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
                self.back_online();
                self.search.results = list
                    .into_iter()
                    .map(|m| MangaRef {
                        id: m.id,
                        title: m.title,
                    })
                    .collect();
            }
            Err(error) => self.search.error = Some(error.message()),
        }
    }

    fn set_manga(&mut self, ids: &[ChapterId], manga: MangaRef) {
        for draft in self.drafts.iter_mut().filter(|d| ids.contains(&d.id)) {
            draft.manga = Some(manga.clone().into());
            draft.searching = false;
            let key = draft.series_key();
            if !key.is_empty()
                && let Err(error) = self.db.remember(&key, &manga)
            {
                self.notice = Some(error.message());
            }
        }
        self.need_chapters(&manga.id);
    }

    // Chapters the website already has

    fn need_chapters(&mut self, manga: &str) {
        if !self.existing.contains_key(manga) && !self.loading.contains(manga) {
            self.fetch_chapters(manga);
        }
    }

    pub fn refresh_chapters(&mut self, manga: &str) {
        if self.loading.contains(manga) {
            self.stale.insert(manga.to_string());
        } else {
            self.fetch_chapters(manga);
        }
    }

    fn fetch_chapters(&mut self, manga: &str) {
        self.loading.insert(manga.to_string());
        let (api, tx, manga) = (self.api.clone(), self.tx.clone(), manga.to_string());
        tokio::spawn(async move {
            let result = api.chapters(&manga).await;
            let _ = tx.send(Msg::Chapters(manga, result));
        });
    }

    fn chapters(&mut self, manga: String, result: Result<Vec<Chapter>>) {
        self.loading.remove(&manga);
        // Unknown is not a problem: the upload checks again before it starts.
        if let Ok(chapters) = result {
            let list = chapters.iter().map(|c| (c.number, c.group_id())).collect();
            self.existing.insert(manga.clone(), list);
        }
        if self.stale.remove(&manga) {
            self.fetch_chapters(&manga);
        }
    }

    pub fn already_exists(&self, target: &Target) -> bool {
        let website = self.existing.get(&target.manga).is_some_and(|list| {
            list.iter()
                .any(|&(number, group)| number == target.number && group == Some(target.group))
        });
        website
            || self
                .queue
                .iter()
                .any(|q| matches!(q.state, ItemState::Done) && q.target() == *target)
    }

    /// Problems of every draft, in draft order, as are `times`.
    pub fn problems(&self, times: &[Option<Publish>]) -> Vec<Vec<Problem>> {
        let now = schedule::now();
        let targets: Vec<Option<Target>> = self.drafts.iter().map(DraftItem::target).collect();
        let queued: Vec<Target> = self
            .queue
            .iter()
            .filter(|q| !matches!(q.state, ItemState::Done))
            .map(QueueItem::target)
            .collect();
        self.drafts
            .iter()
            .zip(&targets)
            .zip(times)
            .map(|((draft, target), publish)| {
                let number = draft.number.trim();
                let mut problems = Vec::new();
                let mut add = |wrong: bool, problem| {
                    if wrong {
                        problems.push(problem);
                    }
                };
                add(draft.no_pages, Problem::NoPages);
                add(draft.unreadable, Problem::Unreadable);
                add(draft.manga.is_none(), Problem::NoManga);
                add(number.is_empty(), Problem::NoNumber);
                add(
                    !number.is_empty() && crate::engine::model::parse_number(number).is_none(),
                    Problem::BadNumber,
                );
                add(draft.group.is_none(), Problem::NoGroup);
                if let Some(target) = target {
                    add(self.already_exists(target), Problem::AlreadyExists);
                    let twins = targets.iter().flatten().filter(|t| *t == target).count();
                    add(twins > 1 || queued.contains(target), Problem::Repeated);
                }
                if let Some(Publish::At(at)) = *publish {
                    add(at <= now, Problem::TimePassed);
                    add(at > now + schedule::MAX_AHEAD, Problem::TimeTooFar);
                }
                problems
            })
            .collect()
    }

    pub fn remember_group(&mut self, group: i64) {
        self.last_group = Some(group);
    }

    fn snapshot(&self) -> Snapshot {
        let notice = if self.lost_connection {
            Some(
                "Koneksi ke situs terputus. Unggahan dicoba lagi otomatis. Cek internet kamu, atau tekan Lanjutkan untuk coba sekarang."
                    .to_string(),
            )
        } else if self.offline_start {
            Some(
                "Belum bisa terhubung ke situs. Cek internet kamu. Aplikasi akan mencoba lagi sendiri."
                    .to_string(),
            )
        } else {
            self.notice.clone()
        };
        let times = self.publish_times();
        Snapshot {
            account: self.account.clone(),
            groups: self.groups.clone(),
            groups_known: self.groups_fetched || !self.groups.is_empty(),
            drafts: self
                .drafts
                .iter()
                .zip(self.problems(&times))
                .zip(times)
                .map(|((d, problems), publish)| d.view(problems, publish))
                .collect(),
            queue: self.queue.iter().map(QueueItem::view).collect(),
            paused: self.paused || self.reconnect.is_some(),
            search: self.search.clone(),
            scanning: self.scanning > 0,
            notice,
            library: self.library_view(),
            outdated: self.outdated.clone(),
            update: self.updates.update.clone(),
        }
    }

    fn save(&mut self) {
        let meta = Meta {
            paused: self.paused,
            next_id: self.next_id,
            last_group: self.last_group,
            name: self.name.clone(),
            groups: self.groups.iter().map(|g| (g.id, g.name.clone())).collect(),
        };
        // A folder name that is not valid text cannot be written; it is left out.
        let saved = Saved {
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
