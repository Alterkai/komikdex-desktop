//! Connects the window to the engine: commands go out, snapshots come in.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use komikdex_core::engine::{
    Account, ChapterId, Command, Engine, KOMIKDEX, LibraryJobState, MangaMatch, MangaRef, OnChange,
    QueuedState, Sends, SiteId, Snapshot, UpdateState,
};
use komikdex_core::schedule;
use slint::winit_030::{EventResult, WinitWindowAccessor, winit};
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};

use crate::eta::Estimator;
use crate::geometry::{self, Geometry, Placed};
use crate::library::{self, Choices};
use crate::news;
use crate::tour;
use crate::view::{self, Memory, parse_chapter_key};
use crate::whats_new;
use crate::{
    Actions, AppWindow, DraftItem, MangaRow, PresetRow, ProjectChapter, ProjectHit, ProjectTitle,
    PromoRow, QueueItem, RecentRow, Screen, SearchItem, SiteItem, State, Tour, WhatsNew, sync,
};

/// Files of one drop arrive as separate events within this time.
const DROP_SETTLES: Duration = Duration::from_millis(100);
/// Before the tour opens by itself.
const TOUR_WAITS: Duration = Duration::from_millis(200);
/// The newest one, for people who are about to add a WordPress site.
const PLUGIN: &str =
    "https://github.com/Alterkai/komikdex-desktop/releases/latest/download/komikdex-uploader.zip";

#[path = "app/auto.rs"]
mod auto_actions;
#[path = "app/library.rs"]
mod library_actions;
#[path = "app/whats_new.rs"]
mod news_actions;
#[path = "app/project.rs"]
mod project_actions;
#[path = "app/sites.rs"]
mod site_actions;
#[path = "app/titles.rs"]
mod title_actions;
#[path = "app/update.rs"]
mod update_actions;
#[path = "app/viewer.rs"]
mod viewer_actions;
#[path = "app/when.rs"]
mod when_actions;

/// Why there is no engine, shown in place of the app.
pub struct Failure {
    pub message: String,
    /// A newer version of the app helps.
    pub needs_newer: bool,
}

impl From<&str> for Failure {
    fn from(message: &str) -> Self {
        Self {
            message: message.into(),
            needs_newer: false,
        }
    }
}

enum Confirm {
    /// And whether the list of sites asked, which a question closes.
    SignOut(SiteId, bool),
    RemoveSite(SiteId),
    Close,
    /// Chapter id.
    RestoreImages(String),
    /// While something is at work; "no" means afterwards.
    Update,
    /// The backup network; "no" is an answer, closing the question is none.
    Network,
    /// Whether to send images whenever an admin asks; anything but yes is to
    /// ask each time.
    Sends,
    /// Chapter ids an admin wants images of; closing the question is no answer.
    Requests(Vec<String>),
}

enum Menu {
    Account,
    Group(Vec<ChapterId>),
    /// Key of the header row.
    Publish(String),
    /// Which version of a step of a project counts.
    Versions(project_actions::Versions),
    /// The title whose translations are searched.
    SearchTitle,
}

/// The manga search that is open.
struct Picking {
    site: SiteId,
    ids: Vec<ChapterId>,
    suggestions: Vec<MangaRef>,
    typed: String,
    /// The guessed name of the series, which may be empty.
    series: String,
    shown: Vec<MangaRef>,
}

impl Local {
    /// A dialog that a question must not land on.
    fn looking_at_something(&self) -> bool {
        self.picking.is_some()
            || self.editing.is_some()
            || self.adding.is_some()
            || self.planning.is_some()
            || self.project.editing.is_some()
            || self.looking.busy()
    }
}

#[derive(Default)]
struct Local {
    snapshot: Snapshot,
    memory: Memory,
    /// Which draft field has the keyboard.
    editing: Option<String>,
    groups: HashMap<String, Vec<ChapterId>>,
    start: Vec<ChapterId>,
    first_problem: Option<(usize, String)>,
    estimator: Estimator,
    job_estimator: Estimator,
    dismissed_notice: Option<String>,
    picking: Option<Picking>,
    adding: Option<title_actions::Adding>,
    /// Of the last title dialog.
    round: u64,
    planning: Option<when_actions::Planning>,
    menu: Option<Menu>,
    confirm: Option<Confirm>,
    choosing_folder: bool,
    dropped: Vec<PathBuf>,
    geometry: Option<Geometry>,
    choices: Choices,
    looking: viewer_actions::Looking,
    project: project_actions::Showing,
    /// The question about the backup network was put in this run.
    asked_network: bool,
    /// Chapters whose request was put in this run.
    asked_requests: HashSet<String>,
    auto: auto_actions::Settings,
    /// Manga ids being analysed, and which page of them is shown.
    preview_from: Vec<String>,
    preview_nth: usize,
    /// A page was asked for since the dialog opened.
    previewed: bool,
    /// The dialog still has to show a page once the analysis is there.
    awaiting_analysis: bool,
    /// A method was picked by hand, so the recommended one does not replace it.
    method_chosen: bool,
    /// The page of an earlier analysis.
    old_sample: Option<Arc<komikdex_core::engine::Sample>>,
    shown_sample: Option<Arc<komikdex_core::engine::Sample>>,
    /// The library was asked for since signing in, so the tabs can be right.
    asked_library: bool,
    modifiers: winit::keyboard::ModifiersState,
    /// The tour was never seen and starts once someone is signed in.
    tour_due: bool,
    /// What the update brought was not told yet.
    news_due: bool,
    /// Another window has the keyboard.
    away: bool,
    /// Tests look here for what was told outside the window.
    #[cfg(test)]
    told: Vec<news::News>,
    /// "Nanti": the update bar stays away until the next start.
    update_hidden: bool,
    /// Install the downloaded version once nothing is at work.
    update_after: bool,
    /// Tests look here instead of opening a browser.
    #[cfg(test)]
    browsed: Vec<String>,
}

pub struct Controller {
    window: AppWindow,
    engine: Option<Arc<dyn Engine>>,
    local: RefCell<Local>,
    sites: Rc<VecModel<SiteItem>>,
    drafts: Rc<VecModel<DraftItem>>,
    queue: Rc<VecModel<QueueItem>>,
    backup_rows: Rc<VecModel<MangaRow>>,
    slim_rows: Rc<VecModel<MangaRow>>,
    auto_rows: Rc<VecModel<MangaRow>>,
    project_titles: Rc<VecModel<ProjectTitle>>,
    project_chapters: Rc<VecModel<ProjectChapter>>,
    project_hits: Rc<VecModel<ProjectHit>>,
    promo_rows: Rc<VecModel<PromoRow>>,
    promo_titles: Rc<VecModel<MangaRow>>,
    recent: Rc<VecModel<RecentRow>>,
    presets: Rc<VecModel<PresetRow>>,
    drop_timer: Timer,
    tour_timer: Timer,
    news_timer: Timer,
    /// The newest snapshot the engine pushed and the window has not drawn.
    inbox: Arc<Mutex<Option<Snapshot>>>,
}

impl Controller {
    /// `create` makes the engine; its error is shown in place of the app.
    pub fn new(
        create: impl FnOnce(OnChange) -> Result<Arc<dyn Engine>, Failure>,
    ) -> Result<Rc<Self>, slint::PlatformError> {
        let window = AppWindow::new()?;
        let inbox: Arc<Mutex<Option<Snapshot>>> = Arc::default();
        let on_change: OnChange = {
            let inbox = inbox.clone();
            let window = window.as_weak();
            Arc::new(move |snapshot| {
                let was_empty = inbox
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .replace(snapshot)
                    .is_none();
                if was_empty
                    && window
                        .upgrade_in_event_loop(|window| window.invoke_engine_changed())
                        .is_err()
                {
                    // Nothing will collect it, so the next one has to try again.
                    inbox.lock().unwrap_or_else(PoisonError::into_inner).take();
                }
            })
        };
        let (engine, failure) = match create(on_change) {
            Ok(engine) => (Some(engine), None),
            Err(failure) => (None, Some(failure)),
        };
        let controller = Rc::new(Self {
            engine,
            window,
            local: RefCell::default(),
            sites: Rc::default(),
            drafts: Rc::default(),
            queue: Rc::default(),
            backup_rows: Rc::default(),
            slim_rows: Rc::default(),
            auto_rows: Rc::default(),
            project_titles: Rc::default(),
            project_chapters: Rc::default(),
            project_hits: Rc::default(),
            promo_rows: Rc::default(),
            promo_titles: Rc::default(),
            recent: Rc::default(),
            presets: Rc::default(),
            drop_timer: Timer::default(),
            tour_timer: Timer::default(),
            news_timer: Timer::default(),
            inbox,
        });

        let state = controller.window.global::<State>();
        state.set_sites(ModelRc::from(controller.sites.clone()));
        state.set_drafts(ModelRc::from(controller.drafts.clone()));
        state.set_queue(ModelRc::from(controller.queue.clone()));
        state.set_backup_rows(ModelRc::from(controller.backup_rows.clone()));
        state.set_slim_rows(ModelRc::from(controller.slim_rows.clone()));
        state.set_recent(ModelRc::from(controller.recent.clone()));
        state.set_opt_presets(ModelRc::from(controller.presets.clone()));
        state.set_version(env!("CARGO_PKG_VERSION").into());
        if cfg!(windows) {
            state.set_font("Segoe UI".into());
        }
        controller.bind();
        controller.bind_auto();
        controller.bind_viewer();
        controller.bind_project();
        match (&controller.engine, failure) {
            (Some(engine), _) => controller.apply(engine.snapshot(), Instant::now()),
            (None, failure) => {
                if let Some(failure) = failure {
                    state.set_needs_newer(failure.needs_newer);
                    state.set_reason(failure.message.into());
                }
                state.set_screen(Screen::Broken);
            }
        }
        Ok(controller)
    }

    pub fn window(&self) -> &AppWindow {
        &self.window
    }

    fn send(&self, command: Command) {
        if let Some(engine) = &self.engine {
            engine.send(command);
        }
    }

    /// Draws `snapshot`; `now` feeds the time estimate.
    pub fn apply(&self, snapshot: Snapshot, now: Instant) {
        let was_ready = self.update_state() == Some(UpdateState::Ready);
        let (signed_out, no_images, news);
        {
            let mut local = self.local.borrow_mut();
            let away = local.away;
            news = away.then(|| news::between(&local.snapshot, &snapshot, schedule::now()));
            let was_in = site_actions::signed_in(&local.snapshot);
            signed_out = was_in && !site_actions::signed_in(&snapshot);
            no_images = local.snapshot.komikdex().signed_in() && !snapshot.komikdex().signed_in();
            local.snapshot = snapshot;

            let busy = !local.snapshot.paused && view::moving(&local.snapshot).next().is_some();
            if busy {
                let (done, _) = view::work(view::moving(&local.snapshot));
                let finished = local.snapshot.queue.iter();
                let finished = finished.filter(|c| c.state == QueuedState::Done);
                let done = done + view::work(finished).0;
                local.estimator.record(now, done);
            } else {
                local.estimator.reset();
            }
            let job = local.snapshot.library.job.as_ref();
            match job.filter(|job| job.state == LibraryJobState::Running) {
                Some(job) => {
                    let done = library::work(job).0;
                    local.job_estimator.record(now, done);
                }
                None => local.job_estimator.reset(),
            }
        }
        if signed_out {
            self.window.invoke_close_popups();
            self.forget_looking();
            let mut local = self.local.borrow_mut();
            local.memory = Memory::default();
            local.editing = None;
            local.picking = None;
            local.adding = None;
            local.planning = None;
            local.project.editing = None;
            local.confirm = None;
            local.choices = Choices::default();
            local.asked_library = false;
            local.asked_network = false;
            local.asked_requests.clear();
            self.window.global::<State>().set_page(0);
        }
        if no_images {
            let restoring = {
                let mut local = self.local.borrow_mut();
                let images = |confirm: &mut Confirm| matches!(confirm, Confirm::RestoreImages(_));
                local.confirm.take_if(images).is_some()
            };
            self.window.invoke_close_library(restoring);
        }
        self.refresh();
        self.refresh_viewer();
        self.maybe_ask_network();
        self.maybe_ask_requests();
        if let Some(news) = news.flatten() {
            self.tell(news);
        }

        let ask = {
            let mut local = self.local.borrow_mut();
            let ask = !local.asked_library
                && !local.snapshot.library.loaded
                && site_actions::signed_in(&local.snapshot);
            local.asked_library |= ask;
            ask
        };
        self.follow_analysis();
        if ask {
            self.load_library();
        }
        self.follow_update(was_ready);
        self.offer_tour();
        self.offer_news();
    }

    fn offer_tour(&self) {
        if !self.local.borrow().tour_due || self.tour_timer.running() {
            return;
        }
        let window = self.window.as_weak();
        // A page that just came up takes the keyboard first.
        self.tour_timer
            .start(TimerMode::SingleShot, TOUR_WAITS, move || {
                let Some(window) = window.upgrade() else {
                    return;
                };
                let state = window.global::<State>();
                let ready = state.get_screen() == Screen::Main && !state.get_blocked();
                if ready && !window.global::<Tour>().get_running() {
                    window.invoke_open_tour();
                }
            });
    }

    /// Outside the window, as nobody looks at it now.
    fn tell(&self, news: news::News) {
        #[cfg(test)]
        self.local.borrow_mut().told.push(news.clone());
        self.window.window().with_winit_window(|window| {
            window.request_user_attention(Some(winit::window::UserAttentionType::Informational));
            news::tell(news, window);
        });
    }

    /// Writes everything derived from the snapshot into the window.
    fn refresh(&self) {
        let state = self.window.global::<State>();
        let mut local = self.local.borrow_mut();
        let local = &mut *local;
        let snapshot = &local.snapshot;

        self.refresh_sites(local);
        let notice = view::notice(snapshot);
        if notice.is_none() {
            local.dismissed_notice = None;
        }
        let (notice, sign_in) = notice
            .filter(|(notice, _)| local.dismissed_notice.as_ref() != Some(notice))
            .unwrap_or_default();
        state.set_notice(notice.into());
        state.set_notice_sign_in(sign_in);
        update_actions::show(&state, local);
        let snapshot = &local.snapshot;

        // A field whose chapter is gone cannot report losing the keyboard.
        if local.editing.as_deref().is_some_and(|field| {
            let chapter = parse_chapter_key(&field[..field.len() - 1]);
            !snapshot.drafts.iter().any(|d| Some(d.id) == chapter)
        }) {
            local.editing = None;
        }
        local.memory.editing = local.editing.is_some();
        local.memory.clock.now = schedule::now();
        let banner = view::viewing_as(snapshot, local.memory.clock);
        state.set_viewing_as(banner.into());
        let list = view::drafts(snapshot, &mut local.memory);
        state.set_draft_count(snapshot.drafts.len() as i32);
        state.set_start_count(list.start.len() as i32);
        state.set_check_count(list.check as i32);
        state.set_scanning(snapshot.scanning);
        state.set_no_group(list.no_group);
        local.groups = list.groups;
        local.start = list.start;
        local.first_problem = list.first_problem;
        sync::sync(&*self.drafts, list.rows, |row| &row.key);

        let rows = view::queue(snapshot, &local.memory);
        state.set_retry_count(rows.iter().filter(|row| row.can_retry).count() as i32);
        state.set_failed_count(view::failed(snapshot) as i32);
        state.set_undo_text(view::removed(snapshot).into());
        sync::sync(&*self.queue, rows, |row| &row.key);
        let chapters = snapshot.queue.chunk_by(|a, b| a.chapter == b.chapter);
        state.set_queue_count(chapters.count() as i32);
        let (_, left) = view::work(view::moving(snapshot));
        let remaining = local.estimator.remaining(left);
        let overall = view::overall(snapshot, remaining, local.memory.clock.now);
        state.set_overall(overall.into());
        state.set_paused(snapshot.paused);
        state.set_can_pause(view::can_pause(snapshot));
        state.set_has_finished(snapshot.queue.iter().any(|c| c.state == QueuedState::Done));
        self.refresh_library(local);
        self.refresh_auto(local);
        self.refresh_project(local);
        self.refresh_new_title(local);
        let snapshot = &local.snapshot;

        if let Some(picking) = &mut local.picking {
            let found = view::search(
                &snapshot.search,
                picking.site,
                &picking.typed,
                &picking.suggestions,
            );
            state.set_search_caption(found.caption.into());
            state.set_search_status(found.status.into());
            state.set_search_failed(found.failed);
            if picking.shown != found.results {
                let items: Vec<SearchItem> = found
                    .results
                    .iter()
                    .map(|manga| SearchItem {
                        title: manga.title.as_str().into(),
                        waiting: picking.site == KOMIKDEX
                            && snapshot.unreviewed.contains(&manga.id),
                    })
                    .collect();
                state.set_search_results(ModelRc::new(VecModel::from(items)));
                picking.shown = found.results;
            }
        }
    }

    /// The chapters behind a row: one, or a whole group for a header and its sites.
    fn chapters(&self, key: &str) -> Vec<ChapterId> {
        let key = key.split('\u{2}').next().unwrap_or_default();
        match parse_chapter_key(key) {
            Some(id) => vec![id],
            None => self
                .local
                .borrow()
                .groups
                .get(key)
                .cloned()
                .unwrap_or_default(),
        }
    }

    fn pick_manga(&self, key: &str) {
        self.pick(self.chapters(key), view::site_of_key(key), None);
    }

    /// Opens the manga search for chapters, with `search` in its field if given.
    fn pick(&self, ids: Vec<ChapterId>, site: SiteId, search: Option<String>) {
        let (series, suggestions, at) = {
            let local = self.local.borrow();
            let members: Vec<_> = local
                .snapshot
                .drafts
                .iter()
                .filter(|d| ids.contains(&d.id))
                .collect();
            let Some(first) = members.first() else { return };
            let suggestions = members
                .iter()
                .find_map(|d| match &d.target(site)?.manga {
                    MangaMatch::Unsure(list) if !list.is_empty() => Some(list.clone()),
                    _ => None,
                })
                .unwrap_or_default();
            let named = local.snapshot.site(site);
            let named = named.filter(|_| local.snapshot.sites.len() > 1);
            let at = named.map_or_else(String::new, |site| format!(" di {}", site.name));
            (first.guessed_series.trim().to_string(), suggestions, at)
        };
        let state = self.window.global::<State>();
        state.set_search_title(format!("Pilih manga{at}").into());
        state.set_search_series(view::picking_subject(&series, ids.len()).into());
        state.set_search_can_add(site == KOMIKDEX);
        // With suggestions to show, the field starts empty.
        let typed = match search {
            Some(search) => search,
            None if suggestions.is_empty() => series.clone(),
            None => String::new(),
        };
        state.set_search_initial(typed.as_str().into());
        state.set_search_results(ModelRc::default());
        self.local.borrow_mut().picking = Some(Picking {
            site,
            ids,
            suggestions,
            typed: typed.clone(),
            series,
            shown: Vec::new(),
        });
        if !typed.is_empty() {
            self.send(Command::SearchManga(site, typed));
        }
        self.refresh();
        self.window.invoke_open_search();
    }

    /// The engine waits for a pause in typing before it asks the server.
    fn search_edited(&self, text: SharedString) {
        let typed = text.trim().to_string();
        let site = match &mut self.local.borrow_mut().picking {
            Some(picking) => {
                picking.typed = typed.clone();
                picking.site
            }
            None => return,
        };
        self.refresh();
        if !typed.is_empty() {
            self.send(Command::SearchManga(site, typed));
        }
    }

    fn choose_manga(&self, index: i32) {
        let chosen = self.local.borrow().picking.as_ref().and_then(|picking| {
            let manga = picking.shown.get(usize::try_from(index).ok()?)?;
            Some((picking.ids.clone(), picking.site, manga.clone()))
        });
        if let Some((ids, site, manga)) = chosen {
            self.local.borrow_mut().picking = None;
            self.window.invoke_close_search();
            self.send(Command::SetManga(ids, site, manga));
        }
    }

    fn open_menu(&self, menu: Menu, items: Vec<SharedString>, current: i32, x: f32, y: f32) {
        let state = self.window.global::<State>();
        state.set_menu_items(ModelRc::new(VecModel::from(items)));
        state.set_menu_current(current);
        self.local.borrow_mut().menu = Some(menu);
        self.window.invoke_open_menu(x, y);
    }

    fn open_group_menu(&self, key: &str, x: f32, y: f32) {
        let ids = self.chapters(key);
        let (items, current) = {
            let local = self.local.borrow();
            let snapshot = &local.snapshot;
            let of_site = &snapshot.komikdex().groups;
            let items: Vec<SharedString> = of_site.iter().map(|g| g.name.as_str().into()).collect();
            let mut groups = snapshot
                .drafts
                .iter()
                .filter(|d| ids.contains(&d.id))
                .filter_map(|d| Some(d.target(KOMIKDEX)?.group));
            let first = groups.next().flatten();
            let same = groups.all(|g| g == first);
            let current = of_site
                .iter()
                .position(|g| same && Some(g.id) == first)
                .map_or(-1, |at| at as i32);
            (items, current)
        };
        self.open_menu(Menu::Group(ids), items, current, x, y);
    }

    fn menu_chosen(&self, index: i32) {
        let menu = self.local.borrow_mut().menu.take();
        let index = usize::try_from(index).ok();
        match (menu, index) {
            (Some(Menu::Account), Some(index)) => match index {
                0 => self.open_sites(),
                1 => self.window.invoke_open_tour(),
                2 => self.open_news(),
                3 => self.window.invoke_open_about(),
                4 => {
                    let hidden = self.local.borrow().snapshot.project.hidden;
                    self.hide_project(!hidden);
                }
                _ => self.sign_out(&KOMIKDEX.to_string(), false),
            },
            (Some(Menu::Group(ids)), Some(index)) => {
                let group = {
                    let local = self.local.borrow();
                    local.snapshot.komikdex().groups.get(index).map(|g| g.id)
                };
                if let Some(group) = group {
                    self.send(Command::SetGroup(ids, group));
                }
            }
            (Some(Menu::Versions(versions)), Some(index)) => self.version_chosen(versions, index),
            (Some(Menu::SearchTitle), Some(index)) => self.search_title_chosen(index),
            (Some(Menu::Publish(key)), Some(index)) => self.publish_chosen(&key, index),
            _ => {}
        }
    }

    fn open_account_menu(&self, x: f32, y: f32) {
        let (alone, hidden) = {
            let snapshot = &self.local.borrow().snapshot;
            (snapshot.sites.len() == 1, snapshot.project.hidden)
        };
        let project = match hidden {
            true => "Tampilkan halaman Proyek",
            false => "Sembunyikan halaman Proyek",
        };
        let items = match alone {
            true => vec![
                "Tambah situs WordPress…".into(),
                "Tur singkat".into(),
                "Yang baru".into(),
                "Tentang".into(),
                project.into(),
                // Not first: that is what Enter chooses.
                "Keluar".into(),
            ],
            false => vec![
                "Situs dan akun…".into(),
                "Tur singkat".into(),
                "Yang baru".into(),
                "Tentang".into(),
                project.into(),
            ],
        };
        self.open_menu(Menu::Account, items, -1, x, y);
    }

    fn ask(&self, kind: Confirm, title: &str, body: &str, yes: &str, no: &str) {
        let state = self.window.global::<State>();
        state.set_confirm_title(title.into());
        state.set_confirm_body(body.into());
        state.set_confirm_yes(yes.into());
        state.set_confirm_no(no.into());
        state.set_confirm_danger(matches!(kind, Confirm::RemoveSite(_)));
        self.local.borrow_mut().confirm = Some(kind);
        self.window.invoke_open_confirm();
    }

    fn confirmed(&self) {
        let kind = self.local.borrow_mut().confirm.take();
        match kind {
            Some(Confirm::SignOut(site, listed)) => {
                self.send(Command::SignOut(site));
                self.back_to_sites(listed);
            }
            Some(Confirm::RemoveSite(site)) => {
                self.send(Command::RemoveSite(site));
                self.back_to_sites(true);
            }
            Some(Confirm::Close) => self.quit(),
            Some(Confirm::Update) => self.install(),
            Some(Confirm::RestoreImages(id)) => self.send(Command::RestoreImages(id)),
            Some(Confirm::Network) => self.send(Command::AnswerNetwork(true)),
            Some(Confirm::Sends) => self.send(Command::SetSends(Sends::Auto)),
            Some(Confirm::Requests(ids)) => self.send(Command::AnswerRequests(ids, true)),
            None => {}
        }
    }

    /// Closes the app the way the close button does: what runs is stopped and
    /// kept when the engine is dropped.
    fn quit(&self) {
        self.save_geometry();
        let _ = self.window.hide();
        let _ = slint::quit_event_loop();
    }

    /// Shows one folder dialog at a time and hands over what was chosen.
    fn dialog<F: Future + 'static>(
        self: &Rc<Self>,
        title: &str,
        pick: impl FnOnce(rfd::AsyncFileDialog) -> F,
        then: impl FnOnce(&Rc<Self>, F::Output) + 'static,
    ) {
        if std::mem::replace(&mut self.local.borrow_mut().choosing_folder, true) {
            return;
        }
        let mut dialog = rfd::AsyncFileDialog::new().set_title(title);
        if let Some(parented) = self
            .window
            .window()
            .with_winit_window(|window| dialog.clone().set_parent(window))
        {
            dialog = parented;
        }
        let this = Rc::downgrade(self);
        let chosen = pick(dialog);
        let spawned = slint::spawn_local(async move {
            let chosen = chosen.await;
            let Some(this) = this.upgrade() else { return };
            this.local.borrow_mut().choosing_folder = false;
            then(&this, chosen);
        });
        if spawned.is_err() {
            self.local.borrow_mut().choosing_folder = false;
        }
    }

    fn pick_folder(self: &Rc<Self>, title: &str, then: impl FnOnce(&Rc<Self>, PathBuf) + 'static) {
        self.dialog(title, rfd::AsyncFileDialog::pick_folder, |this, folder| {
            if let Some(folder) = folder {
                then(this, folder.path().to_path_buf());
            }
        });
    }

    fn add_folder(self: &Rc<Self>) {
        self.dialog(
            "Pilih folder chapter atau manga",
            rfd::AsyncFileDialog::pick_folders,
            |this, folders| {
                if let Some(folders) = folders {
                    let paths = folders.iter().map(|f| f.path().to_path_buf()).collect();
                    this.send(Command::AddPaths(paths));
                }
            },
        );
    }

    fn browse(&self, url: String) {
        #[cfg(test)]
        self.local.borrow_mut().browsed.push(url);
        // Starting a browser can take a while.
        #[cfg(not(test))]
        std::thread::spawn(move || {
            let _ = webbrowser::open(&url);
        });
    }

    fn jump_to_problem(&self) {
        let target = self.local.borrow().first_problem.clone();
        if let Some((row, key)) = target {
            let state = self.window.global::<State>();
            state.set_tab(0);
            state.set_jump_row(row as i32);
            state.set_focus_key(key.into());
        }
    }

    fn bind(self: &Rc<Self>) {
        macro_rules! on {
            ($register:ident, |$this:ident $(, $arg:ident)*| $body:expr) => {{
                let weak = Rc::downgrade(self);
                self.window.global::<Actions>().$register(move |$($arg),*| {
                    if let Some($this) = weak.upgrade() {
                        $body;
                    }
                });
            }};
        }

        on!(on_sign_in, |this, site| this.sign_in(&site));
        on!(on_sign_out, |this, site| this.sign_out(&site, true));
        on!(on_open_sites, |this| this.open_sites());
        on!(on_add_site, |this, address| this.add_site(&address));
        on!(on_download_plugin, |this| this.browse(PLUGIN.into()));
        on!(on_use_all_threads, |this, all| this
            .send(Command::SetAllThreads(all)));
        on!(on_set_upload_quality, |this, quality| {
            let usual = this.window.global::<State>().get_upload_quality_usual();
            let quality = (quality != usual).then_some(quality as u8);
            this.send(Command::SetUploadQuality(quality));
        });
        on!(on_remove_site, |this, site| this.remove_site(&site));
        on!(on_toggle_site, |this, key| this.toggle_site(&key));
        on!(on_check_version, |this| this.send(Command::CheckVersion));
        on!(on_cancel_sign_in, |this, site| this.cancel_sign_in(&site));
        on!(on_open_browser, |this, site| this.open_browser(&site));
        on!(on_add_folder, |this| this.add_folder());
        on!(on_dismiss_notice, |this| {
            {
                let mut local = this.local.borrow_mut();
                local.dismissed_notice = view::notice(&local.snapshot).map(|(notice, _)| notice);
            }
            this.refresh();
        });
        on!(on_toggle, |this, key| {
            let ids = this.chapters(&key);
            {
                let mut local = this.local.borrow_mut();
                let local = &mut *local;
                // Of a series, those that cannot start yet keep what was chosen.
                let ready = |id: &ChapterId| {
                    let mut drafts = local.snapshot.drafts.iter();
                    drafts.any(|d| d.id == *id && d.problems.is_empty())
                };
                let ids: Vec<ChapterId> = ids.into_iter().filter(ready).collect();
                let unticked = &mut local.memory.unticked;
                if ids.iter().any(|id| unticked.contains(id)) {
                    unticked.retain(|id| !ids.contains(id));
                } else {
                    unticked.extend(ids);
                }
            }
            this.refresh();
        });
        on!(on_set_number, |this, key, text| {
            if let Some(id) = parse_chapter_key(&key) {
                this.send(Command::SetNumber(id, text.into()));
            }
        });
        on!(on_set_title, |this, key, text| {
            if let Some(id) = parse_chapter_key(&key) {
                this.send(Command::SetTitle(id, text.into()));
            }
        });
        on!(on_field_focus, |this, field, focused| {
            let mut local = this.local.borrow_mut();
            if focused {
                local.editing = Some(field.into());
            } else if local.editing.as_deref() == Some(field.as_str()) {
                local.editing = None;
            }
        });
        on!(on_remove_draft, |this, key| {
            let ids = this.chapters(&key);
            this.send(Command::Remove(ids));
        });
        on!(on_start, |this| {
            let ids = this.local.borrow().start.clone();
            if !ids.is_empty() {
                this.window.global::<State>().set_tab(1);
                this.send(Command::Start(ids));
            }
        });
        on!(on_jump_to_problem, |this| this.jump_to_problem());
        on!(on_pick_manga, |this, key| this.pick_manga(&key));
        on!(on_search_edited, |this, text| this.search_edited(text));
        on!(on_choose_manga, |this, index| this.choose_manga(index));
        on!(on_open_new_title, |this| this.open_new_title());
        on!(on_retry_titles, |this| this.retry_titles());
        on!(on_look_up_title, |this| this.look_up_title());
        on!(on_choose_title, |this, index| this.choose_title(index));
        on!(on_fill_title, |this| this.fill_title());
        on!(on_back_to_titles, |this| this.back_to_titles());
        on!(on_title_edited, |this| this.refresh());
        on!(on_open_anilist, |this| this.open_anilist());
        on!(on_add_title, |this| this.add_title());
        on!(on_use_existing_title, |this| this.use_existing_title());
        on!(on_find_title, |this| this.find_title());
        on!(on_pause_resume, |this| {
            let paused = this.local.borrow().snapshot.paused;
            this.send(if paused {
                Command::Resume
            } else {
                Command::Pause
            });
        });
        on!(on_clear_finished, |this| this.send(Command::ClearFinished));
        on!(on_retry, |this, key| {
            let ids = parse_chapter_key(&key).into_iter().collect();
            this.send(Command::Retry(ids));
        });
        on!(on_retry_all, |this| {
            let failed = this.queue.iter().filter(|row| row.can_retry);
            let ids = failed.filter_map(|row| parse_chapter_key(&row.key));
            this.send(Command::Retry(ids.collect()));
        });
        on!(on_undo_remove, |this| this.send(Command::UndoRemove));
        on!(on_remove_queued, |this, key| {
            let ids = view::queued_behind(&this.local.borrow().snapshot, &key);
            this.send(Command::Remove(ids));
        });
        on!(on_toggle_pages, |this, key| {
            if let Some(id) = parse_chapter_key(&key) {
                let expanded = &mut this.local.borrow_mut().memory.expanded;
                if !expanded.remove(&id) {
                    expanded.insert(id);
                }
            }
            this.refresh();
        });
        on!(on_open_group_menu, |this, key, x, y| this
            .open_group_menu(&key, x, y));
        on!(on_open_publish_menu, |this, key, x, y| this
            .open_publish_menu(&key, x, y));
        on!(on_edit_time, |this, key| this.edit_time(&key));
        on!(on_when_edited, |this| this.refresh_when());
        on!(on_when_step, |this, days| this.when_step(days));
        on!(on_save_when, |this| this.save_when());
        on!(on_follow_plan, |this| this.follow_plan());
        on!(on_open_uploads, |this| this.open_uploads());
        on!(on_open_download, |this| this.open_download());
        on!(on_open_account_menu, |this, x, y| this
            .open_account_menu(x, y));
        on!(on_tour_ended, |this| {
            this.tour_timer.stop();
            if std::mem::take(&mut this.local.borrow_mut().tour_due) {
                tour::remember();
            }
        });
        let weak = Rc::downgrade(self);
        let whats_new = self.window.global::<WhatsNew>();
        whats_new.on_closed(move || {
            if let Some(this) = weak.upgrade() {
                this.news_closed();
            }
        });
        let weak = Rc::downgrade(self);
        whats_new.on_open_notes(move || {
            if let Some(this) = weak.upgrade() {
                this.open_notes();
            }
        });
        on!(on_menu_chosen, |this, index| this.menu_chosen(index));
        on!(on_confirmed, |this| this.confirmed());
        on!(on_confirm_closed, |this, declined| this
            .confirm_closed(declined));
        on!(on_install_update, |this| this.update_clicked());
        on!(on_cancel_update, |this| this.send(Command::CancelUpdate));
        on!(on_later_update, |this| this.later_update());
        on!(on_open_release, |this| this.open_release());
        on!(on_open_page, |this, page| this.open_page(page));
        on!(on_reload_library, |this| this.load_library());
        on!(on_choose_backup_folder, |this| this.choose_backup_folder());
        on!(on_open_backup_folder, |this| this.open_backup_folder());
        on!(on_search_mangas, |this, page, text| this
            .search_mangas(page, &text));
        on!(on_tick_manga, |this, page, key| this.tick_manga(page, &key));
        on!(on_tick_all, |this, page| this.tick_all(page));
        on!(on_start_job, |this, page| this.start_job(page));
        on!(on_stop_job, |this| this.send(Command::StopLibraryJob));
        on!(on_retry_job, |this, page| this.retry_job(page));
        on!(on_toggle_failures, |this, page| this.toggle_failures(page));
        on!(on_set_backup_scope, |this, at| this.set_backup_scope(at));
        on!(on_join_network, |this| this.ask_network());
        on!(on_leave_network, |this| this
            .send(Command::AnswerNetwork(false)));
        on!(on_set_sends, |this, at| this.send(Command::SetSends(
            library::SENDS[at.clamp(0, 2) as usize]
        )));
        on!(on_answer_request, |this| this.ask_request());
        on!(on_save_uncopied, |this| this.save_uncopied());
        on!(on_check_missing, |this| this.check_missing());
        on!(on_repair_missing, |this| this.send(Command::RepairMissing));
        on!(on_close_analysis, |this| this.close_analysis());
        on!(on_optimize, |this| this.optimize());
        on!(on_try_stronger, |this| this.try_stronger());
        on!(on_settings_edited, |this| this.refresh());
        on!(on_set_auto, |this, auto| this.set_auto(auto));
        on!(on_choose_preset, |this, index| this.choose_preset(index));
        on!(on_preview_settings, |this, another| this
            .preview_settings(another));
        on!(on_restore_backup, |this, choose| this
            .restore_backup(choose));
        on!(on_restore_images, |this, key| this.restore_images(&key));

        let weak = Rc::downgrade(self);
        self.window.on_engine_changed(move || {
            let Some(this) = weak.upgrade() else { return };
            let snapshot = this
                .inbox
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            if let Some(snapshot) = snapshot {
                this.apply(snapshot, Instant::now());
            }
        });
    }

    fn save_geometry(&self) {
        if let Some(mut geometry) = self.local.borrow().geometry {
            geometry.maximized = self.window.window().is_maximized();
            geometry::save(geometry);
        }
    }

    /// Restores the window, watches drops, moves and the close button.
    pub fn attach_desktop(self: &Rc<Self>) {
        let window = self.window.window();
        let saved = geometry::load();
        let (width, height) = saved.map_or(geometry::DEFAULT_SIZE, |g| (g.width, g.height));
        window.set_size(slint::LogicalSize::new(width, height));
        if let Some(saved) = saved {
            window.set_position(slint::PhysicalPosition::new(saved.x, saved.y));
            window.set_maximized(saved.maximized);
            self.local.borrow_mut().geometry = Some(saved);
        }

        let weak = Rc::downgrade(self);
        window.on_close_requested(move || {
            let Some(this) = weak.upgrade() else {
                return slint::CloseRequestResponse::HideWindow;
            };
            let question = {
                let local = this.local.borrow();
                library::close_question(
                    view::running(&local.snapshot),
                    library::at_work(&local.snapshot.library),
                )
            };
            if let Some(question) = question {
                this.ask(
                    Confirm::Close,
                    "Tutup aplikasi?",
                    &question,
                    "Tutup",
                    "Tetap buka",
                );
                slint::CloseRequestResponse::KeepWindowShown
            } else {
                this.save_geometry();
                slint::CloseRequestResponse::HideWindow
            }
        });

        let weak = Rc::downgrade(self);
        let mut placed = false;
        window.on_winit_window_event(move |window, event| {
            use winit::event::WindowEvent;
            let Some(this) = weak.upgrade() else {
                return EventResult::Propagate;
            };
            if !std::mem::replace(&mut placed, true) {
                window.with_winit_window(keep_on_screen);
                if let Some(size) = window.with_winit_window(fit_on_screen).flatten() {
                    window.set_size(size);
                }
                if !tour::seen() {
                    this.local.borrow_mut().tour_due = true;
                    this.offer_tour();
                }
                this.set_news(whats_new::due());
            }
            match event {
                WindowEvent::HoveredFile(_) => this.window.global::<State>().set_drop_hover(true),
                WindowEvent::HoveredFileCancelled => {
                    this.window.global::<State>().set_drop_hover(false)
                }
                WindowEvent::DroppedFile(path) => this.dropped(path.clone()),
                WindowEvent::Focused(focused) => this.focused(*focused),
                WindowEvent::ModifiersChanged(modifiers) => {
                    this.local.borrow_mut().modifiers = modifiers.state();
                }
                WindowEvent::KeyboardInput { event, .. } if event.state.is_pressed() => {
                    let held = this.local.borrow().modifiers;
                    // AltGr types characters and reports Ctrl too.
                    if held.control_key()
                        && !held.alt_key()
                        && let Some(page) = page_of(event.physical_key)
                    {
                        this.shortcut(page);
                        return EventResult::PreventDefault;
                    }
                }
                WindowEvent::Moved(_) | WindowEvent::Resized(_) => {
                    window.with_winit_window(|w| this.track_geometry(w));
                }
                _ => {}
            }
            EventResult::Propagate
        });
    }

    fn focused(&self, focused: bool) {
        self.local.borrow_mut().away = !focused;
        if focused {
            self.send(Command::CheckAccount);
            self.freshen_project();
        }
    }

    fn dropped(self: &Rc<Self>, path: PathBuf) {
        self.local.borrow_mut().dropped.push(path);
        let weak = Rc::downgrade(self);
        self.drop_timer
            .start(TimerMode::SingleShot, DROP_SETTLES, move || {
                let Some(this) = weak.upgrade() else { return };
                this.window.global::<State>().set_drop_hover(false);
                let mut paths = std::mem::take(&mut this.local.borrow_mut().dropped);
                let signed_in = site_actions::signed_in(&this.local.borrow().snapshot);
                if signed_in && !this.dropped_on_project(&mut paths) {
                    this.window.global::<State>().set_tab(0);
                    this.open_page(0);
                    this.send(Command::AddPaths(paths));
                }
            });
    }

    fn track_geometry(&self, window: &winit::window::Window) {
        if window.is_maximized() || window.is_minimized() == Some(true) {
            return;
        }
        let size = window.inner_size().to_logical::<f32>(window.scale_factor());
        // Wayland does not tell where a window is.
        let position = window.outer_position().unwrap_or_default();
        self.local.borrow_mut().geometry = Some(Geometry {
            width: size.width,
            height: size.height,
            x: position.x,
            y: position.y,
            maximized: false,
        });
    }
}

fn page_of(key: winit::keyboard::PhysicalKey) -> Option<i32> {
    use winit::keyboard::{KeyCode, PhysicalKey};
    match key {
        PhysicalKey::Code(KeyCode::Digit1 | KeyCode::Numpad1) => Some(0),
        PhysicalKey::Code(KeyCode::Digit2 | KeyCode::Numpad2) => Some(1),
        PhysicalKey::Code(KeyCode::Digit3 | KeyCode::Numpad3) => Some(2),
        PhysicalKey::Code(KeyCode::Digit4 | KeyCode::Numpad4) => Some(3),
        _ => None,
    }
}

#[cfg(test)]
mod tests;

/// Moves a window that was restored onto a screen which is no longer there.
fn keep_on_screen(window: &winit::window::Window) {
    let Ok(position) = window.outer_position() else {
        return;
    };
    let screens: Vec<_> = window
        .available_monitors()
        .map(|m| {
            (
                m.position().x,
                m.position().y,
                m.size().width,
                m.size().height,
            )
        })
        .collect();
    let here = Geometry {
        width: 0.0,
        height: 0.0,
        x: position.x,
        y: position.y,
        maximized: false,
    };
    if let (false, Some(&(x, y, ..))) = (here.visible_on(&screens), screens.first()) {
        window.set_outer_position(winit::dpi::PhysicalPosition::new(x + 60, y + 60));
    }
}

/// Moves a window that reaches past the bottom of its screen, and returns the size
/// it should get when it is too large for it.
fn fit_on_screen(window: &winit::window::Window) -> Option<slint::PhysicalSize> {
    let screen = window.current_monitor()?;
    let at = window.outer_position().ok()?;
    if window.is_maximized() {
        return None;
    }
    let (outer, inner) = (window.outer_size(), window.inner_size());
    let now = Placed {
        at: (at.x, at.y),
        outer: (outer.width, outer.height),
        inner: (inner.width, inner.height),
    };
    let (from, size) = (screen.position(), screen.size());
    let screen = (from.x, from.y, size.width, size.height);
    let fitted = now.fitted(screen, window.scale_factor() as f32);
    if fitted.at != now.at {
        let (x, y) = fitted.at;
        window.set_outer_position(winit::dpi::PhysicalPosition::new(x, y));
    }
    (fitted.inner != now.inner).then(|| slint::PhysicalSize::new(fitted.inner.0, fitted.inner.1))
}
