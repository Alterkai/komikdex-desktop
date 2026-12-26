//! What every site has for itself: its address, its account, what is known about
//! its titles, and whether it can be reached.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::api::{self, Api, Chapter, Group, Me, User};
use crate::auth::{self, LoginPrompt, TokenStore};
use crate::engine::actor::{Actor, Msg};
use crate::engine::db::Db;
use crate::engine::model::Destination;
use crate::engine::queue::Stop;
use crate::engine::{
    self, Account, Adding, Delays, GroupRef, KOMIKDEX, MangaRef, Outdated, SiteId, ViewAs,
};
use crate::error::{Error, Result, SiteProblem};
use crate::library::time::unix_seconds;
use crate::schedule;
use crate::site::{self, Found};

/// An answer of, or about, one site.
pub(super) enum SiteMsg {
    Matched(String, Result<Vec<api::Manga>>),
    TitleAccess(u64, Result<api::TitleAccess>),
    /// Of which lookup.
    Metadata(u64, Result<Vec<api::Metadata>>),
    TitleAdded(Vec<engine::ChapterId>, Result<api::CreatedTitle>),
    Chapters(String, Result<Vec<Chapter>>),
    Me(u64, Result<Me>),
    /// A later look at the account.
    Rechecked(u64, Result<Me>),
    Forbidden,
    /// Which plan of an end of viewing as another role.
    ViewExpired(u64),
    CheckAgain(u64),
    Groups(u64, Result<Vec<Group>>),
    LoginPrompt(u64, LoginPrompt),
    LoginDone(u64, Result<User>),
    Reconnect(u64),
    /// The server refused this version.
    Outdated,
}

/// The small things about a site that survive a restart. For KomikDex they are in
/// the state of the engine, where 1.0.0 put them.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Kept {
    pub last_group: Option<i64>,
    /// Of the account.
    pub name: Option<String>,
    pub groups: Vec<(i64, String)>,
}

#[derive(Serialize, Deserialize)]
struct SavedSite {
    id: SiteId,
    api: String,
    title: String,
    #[serde(flatten)]
    kept: Kept,
}

pub(super) struct Site {
    pub id: SiteId,
    title: String,
    pub api: Arc<Api>,
    token_store: Arc<dyn TokenStore>,

    pub account: Account,
    /// Answers for an earlier sign-in are ignored.
    pub session: u64,
    login: Option<CancellationToken>,
    name: Option<String>,
    pub groups: Vec<GroupRef>,
    /// The queue waits until it is known which groups this account has.
    pub groups_pending: bool,
    /// The website answered for this sign-in, even if with no group at all.
    pub groups_fetched: bool,
    pub last_group: Option<i64>,
    check_delay: Duration,
    /// Only the newest planned check runs.
    planned_check: u64,
    /// The session whose account is being checked right now.
    checking: Option<u64>,
    pub offline_start: bool,
    /// Set while the server refuses this version; not kept on disk.
    pub outdated: Option<Outdated>,
    /// Another role whose rights the account has for a while.
    pub view_as: Option<ViewAs>,
    /// Only the newest planned end counts.
    view_end: u64,
    /// When the account was last asked about, and whether an answer is due.
    checked_at: Option<Instant>,
    rechecking: bool,

    pub matches: HashMap<String, (Option<MangaRef>, Vec<MangaRef>)>,
    pub match_queue: VecDeque<String>,
    pub matching: Option<String>,
    /// (number, group) of the chapters the website has, per manga.
    pub existing: HashMap<String, Vec<(f64, Option<i64>)>>,
    pub loading: HashSet<String>,
    pub stale: HashSet<String>,

    /// Set while waiting to try the connection again.
    pub reconnect: Option<u64>,
    pub reconnects: u64,
    pub reconnect_delay: Duration,
    pub lost_connection: bool,
}

impl Site {
    pub fn new(
        id: SiteId,
        title: String,
        api: Api,
        token_store: Box<dyn TokenStore>,
        kept: Kept,
        delays: &Delays,
    ) -> Self {
        let account = match token_store.load() {
            Ok(Some(token)) => {
                api.set_token(Some(token));
                Account::Loading
            }
            Ok(None) => Account::SignedOut { reason: None },
            Err(error) => Account::SignedOut {
                reason: Some(error.message()),
            },
        };
        let groups = kept.groups.into_iter();
        Self {
            id,
            title,
            api: Arc::new(api),
            token_store: Arc::from(token_store),
            account,
            session: 0,
            login: None,
            name: kept.name,
            groups: groups.map(|(id, name)| GroupRef { id, name }).collect(),
            groups_pending: false,
            groups_fetched: false,
            last_group: kept.last_group,
            check_delay: delays.reconnect_min,
            planned_check: 0,
            checking: None,
            offline_start: false,
            outdated: None,
            view_as: None,
            view_end: 0,
            checked_at: None,
            rechecking: false,
            matches: HashMap::new(),
            match_queue: VecDeque::new(),
            matching: None,
            existing: HashMap::new(),
            loading: HashSet::new(),
            stale: HashSet::new(),
            reconnect: None,
            reconnects: 0,
            reconnect_delay: delays.reconnect_min,
            lost_connection: false,
        }
    }

    pub fn signed_in(&self) -> bool {
        matches!(self.account, Account::SignedIn { .. })
    }

    /// Its chapters can be sent now.
    pub fn is_open(&self) -> bool {
        self.signed_in()
            && !self.groups_pending
            && self.outdated.is_none()
            && self.reconnect.is_none()
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    /// Its chapters can be copied now.
    pub fn can_copy(&self) -> bool {
        self.signed_in() && self.outdated.is_none()
    }

    pub fn kept(&self) -> Kept {
        Kept {
            last_group: self.last_group,
            name: self.name.clone(),
            groups: self.groups.iter().map(|g| (g.id, g.name.clone())).collect(),
        }
    }

    pub fn saved(&self) -> Option<String> {
        serde_json::to_string(&SavedSite {
            id: self.id,
            api: self.api.base().to_string(),
            title: self.title.clone(),
            kept: self.kept(),
        })
        .ok()
    }

    pub fn view(&self) -> engine::Site {
        let wordpress = self.api.is_wordpress();
        engine::Site {
            id: self.id,
            name: self.title.clone(),
            address: match self.id {
                KOMIKDEX => engine::Site::komikdex().address,
                _ => site::label(self.api.base()),
            },
            wordpress,
            account: self.account.clone(),
            groups: self.groups.clone(),
            groups_known: self.groups_fetched || !self.groups.is_empty(),
            offline: self.lost_connection || self.offline_start,
            outdated: self.outdated.clone(),
            view_as: self.view_as.clone(),
        }
    }

    /// The only group, or the one used last.
    pub fn default_group(&self) -> Option<i64> {
        match self.groups.as_slice() {
            [only] => Some(only.id),
            groups => self
                .last_group
                .filter(|last| groups.iter().any(|g| g.id == *last)),
        }
    }

    fn cancel_login(&mut self) -> bool {
        let login = self.login.take();
        if let Some(login) = &login {
            login.cancel();
        }
        login.is_some()
    }

    fn forget_token(&self) -> Result<()> {
        self.api.set_token(None);
        self.token_store.delete()
    }

    /// Tells the server, with a separate client, so a new sign-in cannot be
    /// affected by the old one.
    fn log_out(&self, delays: &Delays) {
        if let Ok(Some(token)) = self.token_store.load()
            && let Ok(api) = Api::new(self.api.base().as_str(), Some(token))
        {
            let api = api.with_timing(delays.api);
            tokio::spawn(async move { api.logout().await });
        }
    }
}

/// Every site as the app left it: id, address and name.
pub(crate) fn listed(data_dir: &std::path::Path, api_base: &str) -> Result<Vec<Listed>> {
    let rows = Db::open(data_dir)?.0.load()?.sites;
    let saved = rows.iter().filter_map(|row| serde_json::from_str(row).ok());
    let komikdex = (KOMIKDEX, api_base.to_string(), KOMIKDEX_NAME.to_string());
    let others = saved.map(|s: SavedSite| (s.id, s.api, s.title));
    Ok(std::iter::once(komikdex).chain(others).collect())
}

pub(crate) type Listed = (SiteId, String, String);

pub(super) const KOMIKDEX_NAME: &str = "KomikDex";

impl Actor {
    /// The saved sites, without rows that cannot be read.
    pub fn read_sites(&mut self, rows: &[String]) {
        for row in rows {
            if let Ok(saved) = serde_json::from_str::<SavedSite>(row)
                && let Ok(api) = self.client(saved.id, &saved.api)
            {
                self.open_site(saved.id, saved.title, api, saved.kept);
            }
        }
    }

    pub fn client(&self, id: SiteId, base: &str) -> Result<Api> {
        let refused = self.tx.clone();
        let forbidden = self.tx.clone();
        Ok(Api::new(base, None)?
            .with_timing(self.delays.api)
            // Arrives before the answer of the request that found out.
            .with_outdated_hook(move || {
                let _ = refused.send(Msg::Site(id, SiteMsg::Outdated));
            })
            .with_forbidden_hook(move || {
                let _ = forbidden.send(Msg::Site(id, SiteMsg::Forbidden));
            }))
    }

    fn open_site(&mut self, id: SiteId, title: String, api: Api, kept: Kept) {
        let tokens = (self.site_tokens)(api.base());
        let site = Site::new(id, title, api, tokens, kept, &self.delays);
        self.next_site = self.next_site.max(id + 1);
        self.sites.push(site);
    }

    pub fn komikdex(&self) -> &Site {
        &self.sites[0]
    }

    pub fn site(&self, id: SiteId) -> Option<&Site> {
        self.sites.iter().find(|site| site.id == id)
    }

    pub fn site_mut(&mut self, id: SiteId) -> Option<&mut Site> {
        self.sites.iter_mut().find(|site| site.id == id)
    }

    /// Hands the answer of `work` to the actor.
    pub fn ask<T: Send + 'static>(
        &self,
        id: SiteId,
        work: impl Future<Output = T> + Send + 'static,
        answer: impl FnOnce(T) -> SiteMsg + Send + 'static,
    ) {
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let _ = tx.send(Msg::Site(id, answer(work.await)));
        });
    }

    pub fn site_message(&mut self, id: SiteId, message: SiteMsg) {
        let Some(site) = self.site(id) else {
            // Approved just as the site was removed.
            if let SiteMsg::LoginDone(_, result) = message
                && let Some(at) = self.removed.iter().position(|site| site.id == id)
            {
                let site = self.removed.swap_remove(at);
                if result.is_ok() {
                    site.log_out(&self.delays);
                    let _ = site.forget_token();
                }
            }
            return;
        };
        let now = site.session;
        match message {
            SiteMsg::Matched(key, result) => self.matched(id, key, result),
            SiteMsg::TitleAccess(session, result) if session == now => self.title_access(result),
            SiteMsg::TitleAccess(..) => {}
            SiteMsg::Metadata(nth, result) => self.title_metadata(nth, result),
            SiteMsg::TitleAdded(ids, result) => self.title_added(&ids, result),
            SiteMsg::Chapters(manga, result) => self.chapters(id, manga, result),
            SiteMsg::Me(session, result) if session == now => self.me(id, result),
            SiteMsg::Rechecked(session, result) if session == now => self.rechecked(id, result),
            SiteMsg::Forbidden => self.recheck(id, self.delays.recheck / 6),
            SiteMsg::ViewExpired(nth) if nth == site.view_end => {
                self.apply_view(id, None, true);
                self.recheck(id, Duration::ZERO);
            }
            SiteMsg::CheckAgain(check) if check == site.planned_check => self.check_me(id),
            SiteMsg::Groups(session, result) if session == now => self.groups(id, result),
            SiteMsg::LoginPrompt(session, prompt) if session == now => {
                if let Some(site) = self.site_mut(id) {
                    site.account = Account::SigningIn {
                        code: prompt.user_code,
                        url: prompt.verify_url,
                    };
                }
            }
            SiteMsg::LoginDone(session, result) => self.login_done(id, session, result),
            SiteMsg::Me(..)
            | SiteMsg::Rechecked(..)
            | SiteMsg::ViewExpired(_)
            | SiteMsg::CheckAgain(_)
            | SiteMsg::Groups(..)
            | SiteMsg::LoginPrompt(..) => {}
            SiteMsg::Reconnect(nth) => {
                if let Some(site) = self.site_mut(id)
                    && site.reconnect == Some(nth)
                {
                    site.reconnect = None;
                }
            }
            SiteMsg::Outdated => self.hold_for_update(id),
        }
    }

    // The version the server wants

    /// Stops all work the way closing the app does, so that nothing is lost.
    fn hold_for_update(&mut self, id: SiteId) {
        let Some(site) = self.site_mut(id) else {
            return;
        };
        // Gone again if "check again" overtook the message.
        let Some(outdated) = site.api.outdated() else {
            return;
        };
        site.outdated = Some(outdated);
        site.reconnect = None;
        site.lost_connection = false;
        site.offline_start = false;
        site.planned_check += 1;
        self.stop_running_on(id);
        self.stop_library_job_on(id);
        self.check_update();
    }

    pub fn check_version(&mut self) {
        let held = self.sites.iter().filter(|site| site.outdated.is_some());
        for id in held.map(|site| site.id).collect::<Vec<_>>() {
            self.library.clear_error(id);
            let Some(site) = self.site_mut(id) else {
                continue;
            };
            site.outdated = None;
            site.api.forget_outdated();
            if site.signed_in() {
                // The queue waits until the answer is there.
                site.groups_pending = true;
                self.check_me(id);
            } else {
                // Nothing to resume, but the banner must not go away for good
                // while the server still refuses.
                let api = site.api.clone();
                tokio::spawn(async move { api.search_manga("", 1).await });
            }
        }
    }

    // The account

    pub fn check_me(&mut self, id: SiteId) {
        let Some(site) = self.site_mut(id) else {
            return;
        };
        if site.checking == Some(site.session) {
            return;
        }
        site.checking = Some(site.session);
        site.checked_at = Some(Instant::now());
        site.planned_check += 1;
        let (api, session) = (site.api.clone(), site.session);
        self.ask(id, async move { api.me().await }, move |result| {
            SiteMsg::Me(session, result)
        });
    }

    /// The server was reached, or may be again: no need to wait for the planned check.
    pub fn back_online(&mut self, id: SiteId) {
        if self.site(id).is_some_and(|site| site.offline_start) {
            self.check_me(id);
        }
    }

    fn me(&mut self, id: SiteId, result: Result<Me>) {
        let Some(site) = self.site_mut(id) else {
            return;
        };
        site.checking = None;
        match result {
            Ok(me) => {
                // Nothing to load again before anything was loaded.
                let loaded = site.groups_fetched;
                self.apply_view(id, me.view_as, loaded);
                self.welcome(id, &me.user);
            }
            Err(error @ (Error::SignedOut | Error::NotSignedIn)) => {
                self.end_session(id, Some(error.message()));
            }
            // Too old says nothing about the sign-in.
            Err(Error::Outdated { .. }) => self.assume_signed_in(id),
            // Offline is not signed out.
            Err(_) => {
                site.offline_start = true;
                self.assume_signed_in(id);
                self.check_later(id);
            }
        }
    }

    // Viewing as another role

    /// Looks at the account again, unless that was done less than `gap` ago.
    pub fn recheck(&mut self, id: SiteId, gap: Duration) {
        let Some(site) = self.site_mut(id) else {
            return;
        };
        let recent = site.checked_at.is_some_and(|at| at.elapsed() < gap);
        if id != KOMIKDEX || !site.signed_in() || site.rechecking || recent {
            return;
        }
        site.rechecking = true;
        site.checked_at = Some(Instant::now());
        let (api, session) = (site.api.clone(), site.session);
        self.ask(id, async move { api.me().await }, move |result| {
            SiteMsg::Rechecked(session, result)
        });
    }

    fn rechecked(&mut self, id: SiteId, result: Result<Me>) {
        if let Some(site) = self.site_mut(id) {
            site.rechecking = false;
        }
        match result {
            Ok(me) => self.apply_view(id, me.view_as, true),
            Err(error @ (Error::SignedOut | Error::NotSignedIn)) => {
                self.end_session(id, Some(error.message()));
            }
            // Whatever it was, the next look may tell.
            Err(_) => {}
        }
    }

    /// Takes over what the server says about viewing as another role. With
    /// `reload`, what depends on the rights of the account is asked for again.
    fn apply_view(&mut self, id: SiteId, view: Option<api::ViewAs>, reload: bool) {
        let Some(site) = self.site_mut(id) else {
            return;
        };
        let now = site.api.server_now().unwrap_or_else(schedule::now);
        let view = view
            .map(|view| ViewAs {
                label: view.label,
                until: unix_seconds(&view.expires_at).map(|at| at as i64),
            })
            .filter(|view| view.until.is_none_or(|until| until > now));
        if site.view_as == view {
            return;
        }
        site.view_as = view;
        site.view_end += 1;
        let (nth, until) = (site.view_end, site.view_as.as_ref().and_then(|v| v.until));
        if let Some(until) = until {
            let left = Duration::from_secs((until - now).max(0) as u64);
            self.ask(id, tokio::time::sleep(left), move |()| {
                SiteMsg::ViewExpired(nth)
            });
        }
        if reload {
            self.rights_changed(id);
        }
    }

    /// The groups, the titles that may be found or added and the manga list. The
    /// queue stays: what the server now refuses fails with its reason.
    fn rights_changed(&mut self, id: SiteId) {
        let Some(site) = self.site_mut(id) else {
            return;
        };
        site.matches.clear();
        let (api, session) = (site.api.clone(), site.session);
        self.ask(id, async move { api.groups().await }, move |result| {
            SiteMsg::Groups(session, result)
        });
        if id == KOMIKDEX {
            self.forget_repair();
        }
        self.reload_library(id);
        for index in 0..self.drafts.len() {
            if let Some(to) = self.drafts[index].to_mut(id)
                && to.manga.is_none()
            {
                to.suggestions.clear();
                self.find_manga(index, id);
            }
        }
        if self.adding_title.round > 0 {
            self.ask_title_access();
        }
        if self.search.site == id && !self.search.query.is_empty() {
            self.search_manga(id, self.search.query.clone());
        }
    }

    fn assume_signed_in(&mut self, id: SiteId) {
        if let Some(site) = self.site_mut(id) {
            let name = site.name.clone().unwrap_or_else(|| "akunmu".into());
            site.account = Account::SignedIn { name };
            site.groups_pending = false;
            self.default_groups(id);
        }
    }

    pub fn check_later(&mut self, id: SiteId) {
        let longest = self.delays.reconnect_max;
        let Some(site) = self.site_mut(id) else {
            return;
        };
        site.planned_check += 1;
        let (check, delay) = (site.planned_check, site.check_delay);
        site.check_delay = (delay * 2).min(longest);
        self.ask(id, tokio::time::sleep(delay), move |()| {
            SiteMsg::CheckAgain(check)
        });
    }

    fn welcome(&mut self, id: SiteId, user: &User) {
        let Some(site) = self.site_mut(id) else {
            return;
        };
        let name = user.label().to_string();
        site.name = Some(name.clone());
        site.account = Account::SignedIn { name };
        site.offline_start = false;
        site.groups_pending = true;
        let (api, session) = (site.api.clone(), site.session);
        self.ask(id, async move { api.groups().await }, move |result| {
            SiteMsg::Groups(session, result)
        });
        self.search_again(id);
        self.need_all_chapters(id);
        self.library_signed_in(id);
    }

    fn groups(&mut self, id: SiteId, result: Result<Vec<Group>>) {
        let calm = self.delays.reconnect_min;
        let Some(site) = self.site_mut(id) else {
            return;
        };
        site.groups_pending = false;
        match result {
            Ok(groups) => {
                site.check_delay = calm;
                site.groups = groups
                    .into_iter()
                    .map(|g| GroupRef {
                        id: g.id,
                        name: g.name,
                    })
                    .collect();
                site.groups_fetched = true;
                // Its only group is the site itself.
                if site.api.is_wordpress()
                    && let [group] = site.groups.as_slice()
                {
                    site.title.clone_from(&group.name);
                }
                if site.groups.is_empty() {
                    // A group left over from before cannot be used any more.
                    for to in self.drafts.iter_mut().filter_map(|d| d.to_mut(id)) {
                        to.group = None;
                    }
                }
                self.default_groups(id);
                self.check_queue_groups(id);
            }
            Err(error @ (Error::SignedOut | Error::NotSignedIn)) => {
                self.end_session(id, Some(error.message()));
            }
            Err(Error::Outdated { .. }) => {}
            Err(_) => self.check_later(id),
        }
    }

    fn default_groups(&mut self, id: SiteId) {
        let Some(site) = self.sites.iter().find(|site| site.id == id) else {
            return;
        };
        if site.groups.is_empty() {
            return;
        }
        let default = site.default_group();
        for to in self.drafts.iter_mut().filter_map(|d| d.to_mut(id)) {
            let known = |group| site.groups.iter().any(|g| g.id == group);
            if !to.group.is_some_and(known) {
                to.group = default;
            }
        }
    }

    pub fn sign_in(&mut self, id: SiteId) {
        let (tx, open) = (self.tx.clone(), self.open_browser.clone());
        let Some(site) = self.site_mut(id) else {
            return;
        };
        if !matches!(site.account, Account::SignedOut { .. }) || site.outdated.is_some() {
            return;
        }
        site.session += 1;
        site.account = Account::SigningIn {
            code: String::new(),
            url: String::new(),
        };
        let cancel = CancellationToken::new();
        site.login = Some(cancel.clone());
        let (api, store) = (site.api.clone(), site.token_store.clone());
        let session = site.session;
        let device = gethostname::gethostname().to_string_lossy().into_owned();
        let work = async move {
            let prompt = move |p: &LoginPrompt| {
                let prompt = LoginPrompt {
                    user_code: p.user_code.clone(),
                    verify_url: p.verify_url.clone(),
                };
                let _ = tx.send(Msg::Site(id, SiteMsg::LoginPrompt(session, prompt)));
            };
            let open = move |url: &url::Url| open(url);
            auth::login(&api, &device, store.as_ref(), &open, &prompt, &cancel).await
        };
        self.ask(id, work, move |result| SiteMsg::LoginDone(session, result));
    }

    pub fn cancel_sign_in(&mut self, id: SiteId) {
        if let Some(site) = self.site_mut(id)
            && site.cancel_login()
        {
            site.session += 1;
            site.account = Account::SignedOut { reason: None };
        }
    }

    pub fn cancel_logins(&mut self) {
        for site in &mut self.sites {
            site.cancel_login();
        }
    }

    fn login_done(&mut self, id: SiteId, session: u64, result: Result<User>) {
        let Some(site) = self.site_mut(id) else {
            return;
        };
        if session != site.session {
            // Approved just as it was cancelled.
            if result.is_ok() && !site.signed_in() && site.login.is_none() {
                self.forget_token(id);
            }
            return;
        }
        site.login = None;
        match result {
            Ok(user) => {
                self.welcome(id, &user);
                // Signing in does not say whether another role is being viewed.
                self.recheck(id, Duration::ZERO);
            }
            Err(error) => {
                // The window has its own words for an old version.
                let silent = matches!(error, Error::Cancelled | Error::Outdated { .. });
                let reason = (!silent).then(|| error.message());
                site.account = Account::SignedOut { reason };
            }
        }
    }

    fn forget_token(&mut self, id: SiteId) {
        if let Some(Err(error)) = self.site(id).map(Site::forget_token) {
            self.notice = Some(error.message());
        }
    }

    /// Keeps the queue: it continues after signing in again.
    pub fn end_session(&mut self, id: SiteId, reason: Option<String>) {
        let Some(site) = self.site_mut(id) else {
            return;
        };
        site.session += 1;
        site.cancel_login();
        site.account = Account::SignedOut { reason };
        site.offline_start = false;
        site.planned_check += 1;
        site.groups_pending = false;
        site.groups.clear();
        site.groups_fetched = false;
        site.view_as = None;
        site.view_end += 1;
        site.rechecking = false;
        self.forget_token(id);
        self.stop_running_on(id);
        self.library_signed_out(id);
    }

    pub fn sign_out(&mut self, id: SiteId) {
        let Some(site) = self.site(id) else {
            return;
        };
        site.log_out(&self.delays);
        self.end_session(id, None);
        self.backup_site_left(id);
        if let Some(site) = self.site_mut(id) {
            site.name = None;
        }
    }

    // The list

    pub fn add_site(&mut self, address: String) {
        self.add_id += 1;
        self.adding = Adding {
            address: address.clone(),
            busy: true,
            ..Adding::default()
        };
        let (tx, id, timing) = (self.tx.clone(), self.add_id, self.delays.api);
        tokio::spawn(async move {
            let _ = tx.send(Msg::SiteFound(id, site::find(&address, timing).await));
        });
    }

    pub fn close_add_site(&mut self) {
        self.add_id += 1;
        self.adding = Adding::default();
    }

    pub fn site_found(&mut self, id: u64, result: Result<Found>) {
        if id != self.add_id {
            return;
        }
        self.adding.busy = false;
        match result.and_then(|found| self.take_in(found)) {
            Ok(id) => {
                self.adding.added = Some(id);
                self.sign_in(id);
            }
            Err(error) => self.adding.error = Some(error.message()),
        }
    }

    fn take_in(&mut self, found: Found) -> Result<SiteId> {
        let label = site::label(&found.api);
        if self
            .sites
            .iter()
            .any(|s| s.id != KOMIKDEX && site::label(s.api.base()) == label)
        {
            return Err(Error::Site {
                host: label,
                problem: SiteProblem::Known,
            });
        }
        let id = self.next_site;
        let api = self.client(id, found.api.as_str())?;
        self.open_site(id, found.name, api, Kept::default());
        self.backup_site_added(id);
        // Someone who adds a site wants chapters on it.
        if let Some(chosen) = &mut self.last_sites {
            chosen.push(id);
        }
        Ok(id)
    }

    pub fn remove_site(&mut self, id: SiteId) {
        if id == KOMIKDEX || self.site(id).is_none() {
            return;
        }
        let items = self.queue.iter().filter(|item| item.site == id);
        let items: Vec<_> = items.map(|item| item.id).collect();
        self.remove(&items);
        // While its site is still known.
        self.forget_removed();
        self.sign_out(id);
        self.backup_site_removed(id);
        if let Err(error) = self.db.forget_site(id) {
            self.notice = Some(error.message());
        }
        if let Some(at) = self.sites.iter().position(|site| site.id == id) {
            let site = self.sites.remove(at);
            // A sign-in that is just being approved still has to be undone.
            self.removed.push(site);
        }
        if self.adding.added == Some(id) {
            self.close_add_site();
        }
        if self.search.site == id {
            self.search_manga(KOMIKDEX, String::new());
        }
        if let Some(chosen) = &mut self.last_sites {
            chosen.retain(|site| *site != id);
            if chosen.is_empty() {
                self.last_sites = None;
            }
        }
        for index in 0..self.drafts.len() {
            let targets = &mut self.drafts[index].targets;
            targets.retain(|to| to.site != id);
            if targets.is_empty() {
                self.drafts[index].targets = self.destinations(&self.default_sites());
                self.find_mangas(index);
            }
        }
    }

    /// Where a new series goes: as chosen last, or to every site there is.
    pub fn default_sites(&self) -> Vec<SiteId> {
        if let Some(chosen) = &self.last_sites {
            return chosen.clone();
        }
        let used = |site: &&Site| !matches!(site.account, Account::SignedOut { .. });
        let used: Vec<SiteId> = self.sites.iter().filter(used).map(|s| s.id).collect();
        match used.is_empty() {
            true => vec![KOMIKDEX],
            false => used,
        }
    }

    /// In the order the sites are listed.
    pub fn destinations(&self, sites: &[SiteId]) -> Vec<Destination> {
        let wanted = self.sites.iter().filter(|site| sites.contains(&site.id));
        wanted
            .map(|site| Destination::new(site.id, site.default_group()))
            .collect()
    }

    pub fn set_site(&mut self, ids: &[engine::ChapterId], id: SiteId, on: bool) {
        let added = self.destinations(&[id]);
        let mut last = None;
        for index in 0..self.drafts.len() {
            let draft = &mut self.drafts[index];
            if !ids.contains(&draft.id) {
                continue;
            }
            if !on && draft.targets.len() > 1 {
                draft.targets.retain(|to| to.site != id);
            } else if on && draft.to(id).is_none() {
                draft.targets.extend(added.iter().cloned());
                let sites = &self.sites;
                draft
                    .targets
                    .sort_by_key(|to| sites.iter().position(|site| site.id == to.site));
            }
            last = Some(draft.targets.iter().map(|to| to.site).collect());
            self.find_manga(index, id);
            if let Some(manga) = self.drafts[index].to(id).and_then(|to| to.manga.as_ref()) {
                let manga = manga.id.clone();
                self.need_chapters(id, &manga);
            }
        }
        if last.is_some() {
            self.last_sites = last;
        }
    }

    /// The words for a site that cannot be reached.
    pub fn trouble(&self) -> Option<String> {
        let lost: Vec<&Site> = self.sites.iter().filter(|s| s.lost_connection).collect();
        let waits = |site: &&Site| site.offline_start && !site.lost_connection;
        let late: Vec<&Site> = self.sites.iter().filter(waits).collect();
        // Which one matters only when others do work.
        let named = |sites: &[&Site]| {
            let used = self.sites.iter().filter(|site| site.signed_in()).count();
            let names: Vec<&str> = sites.iter().map(|site| site.title.as_str()).collect();
            match sites.len() < used {
                true => names.join(" dan "),
                false => "situs".into(),
            }
        };
        if !lost.is_empty() {
            Some(format!(
                "Koneksi ke {} terputus. Unggahan dicoba lagi otomatis. Cek internet kamu, atau tekan Lanjutkan untuk coba sekarang.",
                named(&lost)
            ))
        } else if !late.is_empty() {
            Some(format!(
                "Belum bisa terhubung ke {}. Cek internet kamu. Aplikasi akan mencoba lagi sendiri.",
                named(&late)
            ))
        } else {
            None
        }
    }

    pub fn stop_running_on(&mut self, id: SiteId) {
        if self.running.as_ref().is_some_and(|r| r.site == id) {
            self.stop_running(Stop::Keep);
        }
    }
}
