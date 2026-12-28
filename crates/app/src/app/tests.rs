//! The real window, driven by key presses without a display.

use std::path::PathBuf;

use komikdex_core::engine::{Draft, DraftTarget, GroupRef, Problem, Queued, Site};
use komikdex_core::schedule::{Gap, Plan, Publish, Schedule, WallTime, Zone};
use slint::platform::{Key, WindowEvent};
use slint::{Model, SharedString};

use super::*;
use crate::headless;

#[path = "auto_tests.rs"]
mod auto;
#[path = "library_tests.rs"]
mod library;
#[path = "project_tests.rs"]
mod project;
#[path = "sites_tests.rs"]
mod sites;
#[path = "titles_tests.rs"]
mod titles;
#[path = "update_tests.rs"]
mod update;
#[path = "viewer_tests.rs"]
mod viewer;

#[derive(Default)]
struct Recorder {
    snapshot: Mutex<Snapshot>,
    commands: Mutex<Vec<Command>>,
}

impl Engine for Recorder {
    fn send(&self, command: Command) {
        self.commands.lock().unwrap().push(command);
    }
    fn snapshot(&self) -> Snapshot {
        self.snapshot.lock().unwrap().clone()
    }
}

fn target(site: SiteId) -> DraftTarget {
    DraftTarget {
        site,
        manga: MangaMatch::Found(MangaRef {
            id: "a".into(),
            title: "A".into(),
        }),
        group: Some(1),
        problems: Vec::new(),
    }
}

/// Only KomikDex, with one group.
fn komikdex(account: Account) -> Vec<Site> {
    vec![Site {
        account,
        groups: vec![GroupRef {
            id: 1,
            name: "Tim".into(),
        }],
        ..Site::komikdex()
    }]
}

fn draft(id: ChapterId) -> Draft {
    Draft {
        id,
        folder: PathBuf::from(format!("/a/{id:03}")),
        guessed_series: "A".into(),
        targets: vec![target(KOMIKDEX)],
        number: id.to_string(),
        title: String::new(),
        pages: 10,
        extras: 0,
        bytes: 1000,
        plan: Plan::Now,
        publish: Some(Publish::Now),
        own_time: false,
        thumb: None,
        problems: Vec::new(),
        warnings: Vec::new(),
    }
}

fn queued(id: ChapterId, chapter: ChapterId, site: SiteId, state: QueuedState) -> Queued {
    Queued {
        id,
        chapter,
        site,
        folder: "/q".into(),
        manga: MangaRef {
            id: "a".into(),
            title: "A".into(),
        },
        number: "1".into(),
        title: String::new(),
        group: "Tim".into(),
        pages: 10,
        state,
        publish: Publish::Now,
        late: false,
        exists: false,
    }
}

fn signed_in(drafts: Vec<Draft>) -> Snapshot {
    Snapshot {
        sites: komikdex(Account::SignedIn { name: "a".into() }),
        drafts,
        ..Default::default()
    }
}

struct Harness {
    controller: Rc<Controller>,
    engine: Arc<Recorder>,
}

impl Harness {
    fn new(snapshot: Snapshot) -> Self {
        headless::install().unwrap();
        let engine = Arc::new(Recorder::default());
        *engine.snapshot.lock().unwrap() = snapshot;
        let shared = engine.clone();
        let controller = Controller::new(|_| Ok(shared as Arc<dyn Engine>)).unwrap();
        let window = controller.window();
        window
            .window()
            .set_size(slint::PhysicalSize::new(1080, 720));
        window.show().unwrap();
        headless::settle();
        let harness = Self { controller, engine };
        harness.draw();
        // Signing in already asked for the library.
        harness.take();
        harness
    }

    /// Rows only exist once the list has been laid out for drawing.
    fn draw(&self) {
        headless::settle();
        self.controller.window().window().take_snapshot().unwrap();
        headless::settle();
    }

    fn apply(&self, snapshot: Snapshot) {
        self.controller.apply(snapshot, Instant::now());
        self.draw();
    }

    fn press(&self, text: impl Into<SharedString>) {
        let text = text.into();
        let window = self.controller.window().window();
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
        self.draw();
    }

    fn key(&self, key: Key) {
        self.press(SharedString::from(key));
    }

    fn take(&self) -> Vec<Command> {
        std::mem::take(&mut self.engine.commands.lock().unwrap())
    }

    fn editing(&self) -> Option<String> {
        self.controller.local.borrow().editing.clone()
    }
}

#[test]
fn typing_survives_updates_from_the_engine() {
    let mut bad = draft(1);
    bad.number = String::new();
    bad.problems = vec![Problem::NoNumber];
    let harness = Harness::new(signed_in(vec![bad.clone(), draft(2)]));

    harness.controller.jump_to_problem();
    harness.draw();
    assert_eq!(harness.editing().as_deref(), Some("c1n"));

    harness.press("1");
    // The engine has not caught up, and another folder arrives.
    harness.apply(signed_in(vec![bad.clone(), draft(2), draft(3)]));
    harness.press("2");
    assert_eq!(
        harness.take(),
        [
            Command::SetNumber(1, "1".into()),
            Command::SetNumber(1, "12".into())
        ]
    );
}

#[test]
fn jumping_reaches_a_chapter_far_down_a_long_list() {
    let mut drafts: Vec<Draft> = (1..=500).map(draft).collect();
    let harness = Harness::new(signed_in(drafts.clone()));
    drafts[399].problems = vec![Problem::AlreadyExists];
    // A field in use keeps the order, so the problem stays far down.
    harness.controller.local.borrow_mut().editing = Some("c1n".into());
    harness.apply(signed_in(drafts));
    harness.controller.jump_to_problem();
    harness.draw();
    assert_eq!(harness.editing().as_deref(), Some("c400n"));
    harness.press("9");
    assert_eq!(harness.take(), [Command::SetNumber(400, "9".into())]);
}

#[test]
fn tab_reaches_rows_below_the_visible_ones() {
    let harness = Harness::new(signed_in((1..=40).map(draft).collect()));
    let mut reached = std::collections::HashSet::new();
    for _ in 0..300 {
        harness.key(Key::Tab);
        reached.extend(harness.editing());
    }
    assert!(reached.contains("c40n"), "got {} fields", reached.len());
}

#[test]
fn a_manga_is_chosen_with_the_keyboard() {
    let harness = Harness::new(signed_in(vec![draft(1), draft(2)]));
    let header = harness.controller.window().global::<State>().get_drafts();
    let key = header.row_data(0).unwrap().key;
    harness.controller.pick_manga(&key);
    harness.draw();
    assert_eq!(harness.take(), [Command::SearchManga(KOMIKDEX, "A".into())]);

    let found = |id: &str| MangaRef {
        id: id.into(),
        title: id.into(),
    };
    let mut snapshot = signed_in(vec![draft(1), draft(2)]);
    snapshot.search.query = "A".into();
    snapshot.search.results = vec![found("x"), found("y")];
    harness.apply(snapshot);
    harness.key(Key::DownArrow);
    harness.key(Key::Return);
    assert_eq!(
        harness.take(),
        [Command::SetManga(vec![1, 2], KOMIKDEX, found("y"))]
    );
}

#[test]
fn escape_closes_the_search_and_the_keyboard_stays_inside_it() {
    let harness = Harness::new(signed_in(vec![draft(1)]));
    let key = harness
        .controller
        .window()
        .global::<State>()
        .get_drafts()
        .row_data(0)
        .unwrap()
        .key;
    harness.controller.pick_manga(&key);
    harness.draw();
    for _ in 0..12 {
        harness.key(Key::Tab);
        assert_eq!(harness.editing(), None, "Tab left the popup");
    }
    harness.key(Key::Escape);
    harness.take();
    // With the popup gone, Tab walks the window again.
    let mut reached = false;
    for _ in 0..12 {
        harness.key(Key::Tab);
        reached |= harness.editing().is_some();
    }
    assert!(reached);
}

#[test]
fn one_drop_of_several_folders_is_one_command() {
    let harness = Harness::new(signed_in(Vec::new()));
    harness.controller.dropped(PathBuf::from("/a"));
    harness.controller.dropped(PathBuf::from("/b"));
    assert!(harness.take().is_empty());
    std::thread::sleep(DROP_SETTLES * 2);
    harness.draw();
    assert_eq!(
        harness.take(),
        [Command::AddPaths(vec!["/a".into(), "/b".into()])]
    );
}

#[test]
fn closing_asks_first_only_while_something_uploads() {
    let mut snapshot = signed_in(Vec::new());
    snapshot.queue = vec![queued(9, 9, KOMIKDEX, QueuedState::Waiting)];
    let harness = Harness::new(snapshot);
    harness.controller.attach_desktop();
    let window = harness.controller.window();
    window.window().dispatch_event(WindowEvent::CloseRequested);
    harness.draw();
    assert!(window.window().is_visible());
    assert_eq!(
        window.global::<State>().get_confirm_title(),
        "Tutup aplikasi?"
    );
}

#[test]
fn suggested_titles_can_be_chosen_right_away() {
    let mut unsure = draft(1);
    let suggestion = MangaRef {
        id: "b".into(),
        title: "B".into(),
    };
    unsure.targets[0].problems = vec![Problem::NoManga];
    unsure.targets[0].manga = MangaMatch::Unsure(vec![suggestion.clone()]);
    unsure.problems = vec![Problem::NoManga];
    let harness = Harness::new(signed_in(vec![unsure]));
    harness.controller.jump_to_problem();
    harness.draw();
    // The header's "Pilih manga" has the keyboard.
    harness.key(Key::Return);
    harness.key(Key::Return);
    assert_eq!(
        harness.take(),
        [Command::SetManga(vec![1], KOMIKDEX, suggestion)]
    );
}

#[test]
fn without_an_engine_the_window_says_why() {
    headless::install().unwrap();
    let controller = Controller::new(|_| Err("KomikDex sudah terbuka.".into())).unwrap();
    let state = controller.window().global::<State>();
    assert_eq!(state.get_screen(), Screen::Broken);
    assert_eq!(state.get_reason(), "KomikDex sudah terbuka.");
}

#[test]
fn a_row_can_grow_its_second_line_while_it_is_typed_in() {
    let clean: Vec<Draft> = (1..=40).map(draft).collect();
    let harness = Harness::new(signed_in(clean.clone()));
    while harness.editing().as_deref() != Some("c30n") {
        harness.key(Key::Tab);
    }
    harness.press("1");
    let mut bad = clean.clone();
    bad[29].problems = vec![Problem::Repeated];
    harness.apply(signed_in(bad));
    assert_eq!(harness.editing().as_deref(), Some("c30n"));
    harness.press("2");
    harness.apply(signed_in(clean));
    harness.press("3");
    let typed: Vec<String> = harness
        .take()
        .into_iter()
        .map(|command| match command {
            Command::SetNumber(30, text) => text,
            other => panic!("typed elsewhere: {other:?}"),
        })
        .collect();
    // Tabbing in selects the old number, and the typing then stays whole.
    assert_eq!(typed, ["1", "12", "123"]);
}

#[test]
fn the_folder_tooltip_does_not_swallow_clicks() {
    let harness = Harness::new(signed_in(vec![draft(1)]));
    let window = harness.controller.window().window();
    let position = slint::LogicalPosition::new(170.0, 180.0);
    let button = slint::platform::PointerEventButton::Left;
    window.dispatch_event(WindowEvent::PointerMoved { position });
    window.dispatch_event(WindowEvent::PointerPressed { position, button });
    window.dispatch_event(WindowEvent::PointerReleased { position, button });
    harness.draw();
    assert_eq!(harness.editing().as_deref(), Some("c1n"));
}

#[test]
fn signing_in_by_keyboard_never_lands_on_cancel() {
    let signing_in = |code: &str, url: &str| Snapshot {
        sites: komikdex(Account::SigningIn {
            code: code.into(),
            url: url.into(),
        }),
        ..Default::default()
    };
    let harness = Harness::new(Snapshot {
        sites: komikdex(Account::SignedOut { reason: None }),
        ..Default::default()
    });
    let opened = Rc::new(std::cell::Cell::new(0));
    let count = opened.clone();
    let window = harness.controller.window();
    window
        .global::<Actions>()
        .on_open_browser(move |_| count.set(count.get() + 1));

    harness.key(Key::Return);
    assert_eq!(harness.take(), [Command::SignIn(KOMIKDEX)]);

    harness.apply(signing_in("", ""));
    harness.key(Key::Return);
    assert_eq!(harness.take(), []);

    harness.apply(signing_in("KDX-1", "https://komikdex.net/masuk"));
    harness.key(Key::Return);
    assert_eq!(opened.get(), 1);
    assert_eq!(harness.take(), []);
}

/// UTC+7, and the time that is now there.
const ZONE: Zone = Zone(|_| 7 * 3600);

impl Harness {
    fn header(&self) -> SharedString {
        let rows = self.controller.window().global::<State>().get_drafts();
        rows.row_data(0).unwrap().key
    }

    /// Opens the menu of the first series and chooses with the keyboard.
    fn choose_plan(&self, downs: usize) {
        self.controller.local.borrow_mut().memory.clock.zone = ZONE;
        self.controller.open_publish_menu(&self.header(), 0.0, 0.0);
        self.draw();
        for _ in 0..downs {
            self.key(Key::DownArrow);
        }
        self.key(Key::Return);
    }

    fn type_in(&self, text: &str) {
        for letter in text.chars() {
            self.press(letter);
        }
    }
}

#[test]
fn a_draft_is_chosen_from_the_menu() {
    let harness = Harness::new(signed_in(vec![draft(1), draft(2)]));
    harness.choose_plan(1);
    assert_eq!(harness.take(), [Command::SetPlan(vec![1, 2], Plan::Draft)]);
}

#[test]
fn a_schedule_is_filled_in_with_the_keyboard() {
    let harness = Harness::new(signed_in(vec![draft(1), draft(2)]));
    harness.choose_plan(2);
    assert!(harness.take().is_empty());
    // The date is selected, so typing replaces it. This one cannot be kept.
    harness.type_in("31/2");
    harness.key(Key::Return);
    assert!(harness.take().is_empty());
    let state = harness.controller.window().global::<State>();
    assert!(state.get_when_warning() && !state.get_when_ready());

    // A step from there starts at today again, and shows in the field being used.
    harness.key(Key::UpArrow);
    let today = ZONE.to_wall(schedule::now());
    assert_eq!(state.get_when_date(), crate::when::date_text(today));
    harness.key(Key::UpArrow);
    harness.key(Key::UpArrow);
    harness.key(Key::Return);
    let first = WallTime {
        hour: 19,
        minute: 0,
        ..today.plus_days(2)
    };
    let gap = Gap::Days(1);
    let plan = Plan::Schedule(Schedule { first, gap });
    assert_eq!(harness.take(), [Command::SetPlan(vec![1, 2], plan)]);
    // The dialog is gone.
    harness.key(Key::Return);
    assert!(harness.take().is_empty());
}

#[test]
fn one_chapter_gets_its_own_time_and_gives_it_up_again() {
    let first = ZONE.to_wall(schedule::now()).plus_days(3);
    let gap = Gap::Days(1);
    let mut chapter = draft(7);
    chapter.plan = Plan::Schedule(Schedule { first, gap });
    chapter.publish = Some(Publish::At(ZONE.to_unix(first)));
    chapter.own_time = true;
    let harness = Harness::new(signed_in(vec![chapter]));
    harness.controller.local.borrow_mut().memory.clock.zone = ZONE;
    let open = || {
        harness.controller.edit_time("c7");
        harness.draw();
    };
    open();
    let state = harness.controller.window().global::<State>();
    assert!(state.get_when_single() && state.get_when_own());
    harness.key(Key::DownArrow);
    harness.key(Key::Return);
    let earlier = ZONE.to_unix(first.plus_days(-1));
    assert_eq!(harness.take(), [Command::SetTime(7, Some(earlier))]);

    open();
    harness.controller.follow_plan();
    assert_eq!(harness.take(), [Command::SetTime(7, None)]);
}

#[test]
fn a_chapter_added_while_choosing_takes_part() {
    let harness = Harness::new(signed_in(vec![draft(1)]));
    harness.choose_plan(2);
    harness.apply(signed_in(vec![draft(1), draft(2)]));
    harness.key(Key::Return);
    let commands = harness.take();
    assert!(
        matches!(&commands[..], [Command::SetPlan(ids, Plan::Schedule(_))] if *ids == [1, 2]),
        "{commands:?}"
    );
}

#[test]
fn data_of_a_newer_version_leads_to_the_download() {
    headless::install().unwrap();
    let controller = Controller::new(|_| {
        Err(Failure {
            message: "Lebih baru.".into(),
            needs_newer: true,
        })
    })
    .unwrap();
    let state = controller.window().global::<State>();
    assert!(state.get_needs_newer());
    controller
        .window()
        .global::<Actions>()
        .invoke_open_download();
    let browsed = controller.local.borrow().browsed.clone();
    assert!(browsed[0].ends_with("/releases/latest"), "{browsed:?}");
}

fn failed_state(can_retry: bool) -> QueuedState {
    QueuedState::Failed {
        message: "x".into(),
        pages: Vec::new(),
        can_retry,
    }
}

#[test]
fn every_failed_chapter_is_tried_again_at_once() {
    let mut snapshot = signed_in(Vec::new());
    snapshot.queue = vec![
        queued(1, 1, KOMIKDEX, failed_state(true)),
        queued(2, 2, KOMIKDEX, failed_state(false)),
        queued(3, 3, KOMIKDEX, QueuedState::Done),
        queued(4, 4, KOMIKDEX, failed_state(true)),
    ];
    let harness = Harness::new(snapshot);
    let state = harness.controller.window().global::<State>();
    assert_eq!((state.get_failed_count(), state.get_retry_count()), (3, 2));
    let actions = harness.controller.window().global::<Actions>();
    actions.invoke_retry_all();
    assert_eq!(harness.take(), [Command::Retry(vec![1, 4])]);
}

#[test]
fn what_was_removed_can_be_put_back_with_the_keyboard() {
    let harness = Harness::new(signed_in(Vec::new()));
    let window = harness.controller.window();
    // The folder dialog must not open.
    window.global::<Actions>().on_add_folder(|| {});
    assert_eq!(window.global::<State>().get_undo_text(), "");
    let mut snapshot = signed_in(Vec::new());
    snapshot.removed = Some(komikdex_core::engine::Removed {
        chapters: 1,
        name: "A chapter 1".into(),
        site: None,
    });
    harness.apply(snapshot);
    assert_eq!(
        window.global::<State>().get_undo_text(),
        "Dibuang: A chapter 1"
    );
    for _ in 0..15 {
        harness.key(Key::Tab);
        // Not on what opens something of its own.
        harness.key(Key::Return);
        harness.key(Key::Escape);
        if harness.take().contains(&Command::UndoRemove) {
            return;
        }
    }
    panic!("Tab never reached it");
}

#[test]
fn a_whole_series_is_ticked_and_removed() {
    let mut bad = draft(3);
    bad.problems = vec![Problem::NoNumber];
    let harness = Harness::new(signed_in(vec![draft(1), draft(2), bad]));
    let state = harness.controller.window().global::<State>();
    let actions = harness.controller.window().global::<Actions>();
    let header = || state.get_drafts().row_data(0).unwrap();
    let key = header().key;
    assert!(header().several && header().can_tick && header().ticked);
    actions.invoke_toggle(key.clone());
    assert!(!header().ticked);
    let unticked = harness.controller.local.borrow().memory.unticked.clone();
    assert!(unticked.contains(&1) && unticked.contains(&2) && !unticked.contains(&3));
    // With some of them ticked, the box ticks the others.
    let first = state.get_drafts().row_data(2).unwrap().key;
    actions.invoke_toggle(first);
    assert!(!header().ticked);
    actions.invoke_toggle(key.clone());
    assert!(header().ticked);
    actions.invoke_remove_draft(key);
    // In the order of the list, where problems come first.
    assert_eq!(harness.take(), [Command::Remove(vec![3, 1, 2])]);
}

#[test]
fn signing_out_is_the_last_thing_in_the_menu() {
    let harness = Harness::new(signed_in(Vec::new()));
    let window = harness.controller.window();
    window
        .global::<Actions>()
        .invoke_open_account_menu(0.0, 0.0);
    harness.draw();
    let items = window.global::<State>().get_menu_items();
    assert_eq!(items.row_data(items.row_count() - 1).unwrap(), "Keluar");
    assert_eq!(items.row_data(1).unwrap(), "Tur singkat");
    assert_eq!(items.row_data(2).unwrap(), "Yang baru");
    // Return on what is chosen first does no harm.
    harness.key(Key::Return);
    assert!(!harness.take().contains(&Command::SignOut(KOMIKDEX)));
}

#[test]
fn the_end_is_told_only_to_someone_who_is_elsewhere() {
    let at = |state| {
        let mut snapshot = signed_in(Vec::new());
        snapshot.queue = vec![queued(1, 1, KOMIKDEX, state)];
        snapshot
    };
    let harness = Harness::new(at(QueuedState::Finishing));
    let told = || harness.controller.local.borrow().told.len();
    harness.apply(at(QueuedState::Done));
    assert_eq!(told(), 0);
    harness.apply(at(QueuedState::Finishing));
    harness.controller.local.borrow_mut().away = true;
    harness.apply(at(QueuedState::Done));
    harness.apply(at(QueuedState::Done));
    assert_eq!(told(), 1);
}

/// Signed in to KomikDex, whose library is there.
fn with_library(can_optimize: bool) -> Snapshot {
    let mut snapshot = signed_in(Vec::new());
    snapshot.library.loaded = true;
    snapshot.library.can_optimize = can_optimize;
    snapshot
}

#[test]
fn the_tour_starts_once_someone_is_signed_in_and_can_be_skipped() {
    let harness = Harness::new(Snapshot {
        sites: komikdex(Account::SignedOut { reason: None }),
        ..Default::default()
    });
    let tour = harness.controller.window().global::<Tour>();
    let wait = || {
        std::thread::sleep(TOUR_WAITS * 2);
        harness.draw();
    };
    harness.controller.offer_tour();
    wait();
    assert!(!tour.get_running(), "only when it was never seen");
    harness.controller.local.borrow_mut().tour_due = true;
    harness.controller.offer_tour();
    wait();
    assert!(!tour.get_running(), "nothing to show before signing in");
    harness.apply(with_library(true));
    wait();
    assert!(tour.get_running());
    // It is still wanted when it was cut short by signing out.
    harness.apply(Snapshot {
        sites: komikdex(Account::SignedOut { reason: None }),
        ..Default::default()
    });
    assert!(!tour.get_running());
    harness.apply(with_library(true));
    wait();
    assert!(tour.get_running());

    harness.key(Key::Return);
    assert_eq!(tour.get_step(), 1);
    // From "Lanjut" round to "Lewati tur".
    harness.key(Key::Tab);
    harness.key(Key::Return);
    assert!(!tour.get_running());
    assert!(!harness.controller.local.borrow().tour_due);
    harness.apply(with_library(true));
    wait();
    assert!(!tour.get_running());
}

#[test]
fn news_is_told_once_and_waits_for_the_main_page() {
    let signed_out = || Snapshot {
        sites: komikdex(Account::SignedOut { reason: None }),
        ..Default::default()
    };
    let harness = Harness::new(signed_out());
    let controller = &harness.controller;
    let news = controller.window().global::<WhatsNew>();
    let wait = || {
        std::thread::sleep(TOUR_WAITS * 2);
        harness.draw();
    };
    controller.set_news(whats_new::since(Some("1.4.0")));
    wait();
    assert!(!news.get_showing(), "nothing to show before signing in");
    harness.apply(with_library(true));
    wait();
    assert!(news.get_showing());
    let things: Vec<_> = news.get_things().iter().collect();
    assert_eq!(things[0].version, env!("CARGO_PKG_VERSION"));
    assert!(things.iter().any(|thing| thing.version == "1.5.0"));
    harness.key(Key::Escape);
    assert!(!news.get_showing());
    harness.apply(with_library(true));
    wait();
    assert!(!news.get_showing(), "only once");

    // Nothing new is not told at all.
    controller.set_news(Vec::new());
    wait();
    assert!(!news.get_showing());
    controller.open_news();
    assert!(news.get_showing());
    assert_eq!(news.get_things().row_data(0).unwrap().version, "");
    controller.open_notes();
    let browsed = controller.local.borrow().browsed.clone();
    assert!(browsed[0].ends_with(env!("CARGO_PKG_VERSION")));
}

#[test]
fn the_tour_shows_every_page_that_is_there() {
    let harness = Harness::new(with_library(true));
    let window = harness.controller.window();
    let (tour, state) = (window.global::<Tour>(), window.global::<State>());
    let walk = || {
        let mut seen = Vec::new();
        window.invoke_open_tour();
        harness.draw();
        while tour.get_running() {
            assert_eq!(tour.get_number() as usize, seen.len() + 1);
            seen.push((tour.get_step(), state.get_page()));
            assert!(tour.get_at_width() > 0.0);
            harness.key(Key::Return);
        }
        assert_eq!(tour.get_total() as usize, seen.len());
        assert_eq!(state.get_page(), 0);
        seen
    };
    assert_eq!(walk(), [(0, 0), (1, 0), (2, 1), (3, 2), (4, 3), (5, 0)]);
    harness.apply(with_library(false));
    assert_eq!(walk(), [(0, 0), (1, 0), (2, 1), (4, 3), (5, 0)]);
    let mut hidden = with_library(false);
    hidden.project.hidden = true;
    harness.apply(hidden);
    assert_eq!(walk(), [(0, 0), (1, 0), (2, 1), (5, 0)]);

    // Back leaves out the same page, and Esc ends it anywhere.
    window.invoke_open_tour();
    tour.invoke_go(5);
    tour.invoke_back();
    harness.draw();
    assert_eq!(tour.get_step(), 2);
    harness.key(Key::Escape);
    assert!(!tour.get_running());
}
