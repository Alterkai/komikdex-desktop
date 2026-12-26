//! Several sites in the real window.

use komikdex_core::engine::{JobSteps, LibraryJob, LibraryJobKind, LibraryJobState};

use super::*;

const BLOG: SiteId = 1;

fn two(drafts: Vec<Draft>, blog: Account) -> Snapshot {
    let mut snapshot = signed_in(drafts);
    snapshot.sites.push(Site {
        id: BLOG,
        name: "Blogku".into(),
        address: "blog.com".into(),
        wordpress: true,
        account: blog,
        ..Site::komikdex()
    });
    snapshot
}

fn inside() -> Account {
    Account::SignedIn { name: "b".into() }
}

fn both(id: ChapterId) -> Draft {
    let mut both = draft(id);
    both.targets.push(target(BLOG));
    both
}

fn state(harness: &Harness) -> State<'_> {
    harness.controller.window().global::<State>()
}

fn actions(harness: &Harness) -> Actions<'_> {
    harness.controller.window().global::<Actions>()
}

#[test]
fn a_site_is_added_by_typing_its_address() {
    let harness = Harness::new(signed_in(Vec::new()));
    actions(&harness).invoke_open_sites();
    harness.draw();
    assert_eq!(harness.take(), [Command::CloseAddSite]);
    actions(&harness).invoke_download_plugin();
    let browsed = std::mem::take(&mut harness.controller.local.borrow_mut().browsed);
    assert!(
        browsed[0].ends_with("/komikdex-uploader.zip"),
        "{browsed:?}"
    );
    harness.type_in("blog.com");
    harness.key(Key::Return);
    assert_eq!(harness.take(), [Command::AddSite("blog.com".into())]);

    // The address can be corrected after a mistake.
    let mut wrong = signed_in(Vec::new());
    wrong.adding.error = Some("Salah.".into());
    harness.apply(wrong);
    harness.type_in("/id");
    harness.key(Key::Return);
    assert_eq!(harness.take(), [Command::AddSite("blog.com/id".into())]);

    let code = Account::SigningIn {
        code: "K".into(),
        url: "https://blog.com/izin".into(),
    };
    let mut added = two(Vec::new(), code);
    added.adding.added = Some(BLOG);
    harness.apply(added);
    actions(&harness).invoke_open_browser("1".into());
    let browsed = harness.controller.local.borrow().browsed.clone();
    assert_eq!(browsed, ["https://blog.com/izin"]);
    // The field is empty again.
    harness.key(Key::Return);
    assert!(harness.take().is_empty());
}

#[test]
fn removing_a_site_says_what_happens_first() {
    let mut snapshot = two(Vec::new(), inside());
    snapshot.queue = vec![
        queued(1, 1, KOMIKDEX, QueuedState::Waiting),
        queued(2, 1, BLOG, QueuedState::Waiting),
    ];
    let harness = Harness::new(snapshot);
    actions(&harness).invoke_open_sites();
    harness.draw();
    harness.take();
    actions(&harness).invoke_remove_site("1".into());
    harness.draw();
    assert!(harness.take().is_empty());
    let body = state(&harness).get_confirm_body();
    assert!(body.contains("1 chapter yang belum selesai"), "{body}");
    // "Batal" has the keyboard, and leads back to the list.
    harness.key(Key::Return);
    assert!(harness.take().is_empty());
    harness.type_in("x");
    harness.key(Key::Return);
    assert_eq!(harness.take(), [Command::AddSite("x".into())]);

    actions(&harness).invoke_remove_site("1".into());
    harness.draw();
    harness.key(Key::Tab);
    harness.key(Key::Return);
    assert_eq!(harness.take(), [Command::RemoveSite(BLOG)]);
}

#[test]
fn every_site_has_its_own_manga_and_box() {
    let harness = Harness::new(two(vec![both(1), both(2)], inside()));
    let rows = state(&harness).get_drafts();
    let blog = rows.row_data(2).unwrap();
    assert_eq!(blog.series, "Blogku");
    actions(&harness).invoke_toggle_site(blog.key.clone());
    assert_eq!(harness.take(), [Command::SetSite(vec![1, 2], BLOG, false)]);

    harness.controller.pick_manga(&blog.key);
    harness.draw();
    assert_eq!(state(&harness).get_search_title(), "Pilih manga di Blogku");
    assert_eq!(harness.take(), [Command::SearchManga(BLOG, "A".into())]);
    // Titles of such a site are made there.
    assert!(!state(&harness).get_search_can_add());
    // An answer from the other site is not for this question.
    let mut found = two(vec![both(1), both(2)], inside());
    let manga = |id: &str| MangaRef {
        id: id.into(),
        title: id.into(),
    };
    found.search.query = "A".into();
    found.search.results = vec![manga("komikdex")];
    harness.apply(found.clone());
    harness.key(Key::Return);
    assert!(harness.take().is_empty());
    found.search.site = BLOG;
    found.search.results = vec![manga("blog")];
    harness.apply(found);
    harness.key(Key::Return);
    let chosen = Command::SetManga(vec![1, 2], BLOG, manga("blog"));
    assert_eq!(harness.take(), [chosen]);
}

#[test]
fn the_box_of_a_site_keeps_the_keyboard() {
    let toggled = |commands: Vec<Command>| match commands[..] {
        [Command::SetSite(_, site, on)] => Some((site, on)),
        _ => None,
    };
    let press = move |tabs: usize| {
        let harness = Harness::new(two(vec![both(1)], inside()));
        for _ in 0..tabs {
            harness.key(Key::Tab);
        }
        harness.press(" ");
        let found = toggled(harness.take()) == Some((KOMIKDEX, false));
        (harness, found)
    };
    // Pressing the buttons before it leads elsewhere, so every try starts anew,
    // on a thread of its own as there is one window for each.
    let tabs = (1..12).find(|&tabs| std::thread::spawn(move || press(tabs).1).join().unwrap());
    let (harness, _) = press(tabs.expect("the box cannot be reached"));
    let mut without = both(1);
    without.targets.remove(0);
    harness.apply(two(vec![without], inside()));
    harness.press(" ");
    assert_eq!(toggled(harness.take()), Some((KOMIKDEX, true)));
}

#[test]
fn any_site_can_be_backed_up_but_only_komikdex_has_smaller_images() {
    let mut snapshot = two(Vec::new(), inside());
    let komikdex = std::mem::replace(
        &mut snapshot.sites[0].account,
        Account::SignedOut { reason: None },
    );
    let harness = Harness::new(snapshot.clone());
    assert!(state(&harness).get_has_library() && !state(&harness).get_can_optimize());
    harness.take();
    actions(&harness).invoke_open_page(2);
    assert_eq!(state(&harness).get_page(), 0);
    actions(&harness).invoke_open_page(1);
    assert_eq!(state(&harness).get_page(), 1);
    assert_eq!(harness.take(), [Command::LoadLibrary]);

    // Signing out of KomikDex leaves the images, but not the backups.
    snapshot.sites[0].account = komikdex;
    snapshot.library.can_optimize = true;
    harness.apply(snapshot.clone());
    actions(&harness).invoke_open_page(2);
    assert_eq!(state(&harness).get_page(), 2);
    snapshot.sites[0].account = Account::SignedOut { reason: None };
    snapshot.library.can_optimize = false;
    harness.apply(snapshot.clone());
    assert_eq!(state(&harness).get_page(), 0);
    actions(&harness).invoke_open_page(1);
    snapshot.sites[1].account = Account::SignedOut { reason: None };
    harness.apply(snapshot);
    assert_eq!(state(&harness).get_page(), 0);
    assert!(!state(&harness).get_has_library());
}

#[test]
fn leaving_a_site_asks_only_about_its_own_backup() {
    let mut snapshot = two(Vec::new(), inside());
    snapshot.library.job = Some(LibraryJob {
        kind: LibraryJobKind::Backup,
        sites: vec![BLOG],
        state: LibraryJobState::Running,
        chapters_done: 0,
        chapters_total: 1,
        current: String::new(),
        pages_done: 0,
        pages_total: 0,
        bytes: 0,
        steps: JobSteps::default(),
        failures: Vec::new(),
    });
    let harness = Harness::new(snapshot);
    harness.take();
    harness.controller.sign_out("1", false);
    assert_eq!(harness.take(), []);
    assert_eq!(state(&harness).get_confirm_title(), "Keluar dari Blogku?");
    harness.controller.sign_out("0", false);
    assert_eq!(harness.take(), [Command::SignOut(KOMIKDEX)]);
}

#[test]
fn an_old_version_for_one_site_does_not_stop_the_other() {
    let mut snapshot = two(vec![both(1)], inside());
    snapshot.sites[0].outdated = Some(Default::default());
    let harness = Harness::new(snapshot.clone());
    assert!(state(&harness).get_outdated() && !state(&harness).get_blocked());
    snapshot.sites[1].account = Account::SignedOut { reason: None };
    harness.apply(snapshot);
    assert!(state(&harness).get_blocked());
}

#[test]
fn removing_a_site_is_marked_as_dangerous_and_other_questions_are_not() {
    let harness = Harness::new(two(Vec::new(), inside()));
    actions(&harness).invoke_remove_site(BLOG.to_string().into());
    harness.draw();
    assert!(state(&harness).get_confirm_danger());
    // "Batal" has the keyboard.
    harness.key(Key::Return);
    assert_eq!(harness.take(), []);

    let mut snapshot = two(Vec::new(), inside());
    snapshot.queue = vec![queued(9, 9, KOMIKDEX, QueuedState::Waiting)];
    harness.apply(snapshot);
    actions(&harness).invoke_sign_out(KOMIKDEX.to_string().into());
    harness.draw();
    assert!(!state(&harness).get_confirm_danger());
}

#[test]
fn an_ended_session_offers_to_sign_in() {
    let ended = Account::SignedOut {
        reason: Some("Sesi kamu sudah berakhir.".into()),
    };
    let harness = Harness::new(two(Vec::new(), ended));
    assert!(state(&harness).get_notice_sign_in());
    let mut other = two(Vec::new(), inside());
    other.notice = Some("Lain.".into());
    harness.apply(other);
    assert!(!state(&harness).get_notice_sign_in());
}
