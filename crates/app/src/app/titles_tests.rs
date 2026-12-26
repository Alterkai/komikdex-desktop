//! The dialog that adds a title, driven by key presses.

use komikdex_core::engine::{
    AccessState, AddingTitle, Lookup, NewTitle, SaveProblem, TitleInfo, ViewAs,
};
use slint::platform::Key;

use super::*;
use crate::when::Clock;
use crate::{TitleStep, view};

fn found() -> TitleInfo {
    TitleInfo {
        anilist_id: Some(7),
        title: "Frieren".into(),
        alternative_titles: vec!["Sousou no Frieren".into(), "Frieren, the Slayer".into()],
        genres: vec!["Drama".into(), "Fantasy".into()],
        status: Some("COMPLETED".into()),
        authors: vec!["Yamada".into(), "Abe".into()],
        synopsis: "Seorang elf.".into(),
        ..Default::default()
    }
}

fn leader() -> AccessState {
    AccessState::Groups(vec![GroupRef {
        id: 1,
        name: "Tim".into(),
    }])
}

/// What the engine says to the dialog that was opened first.
fn answer(access: AccessState, results: Vec<TitleInfo>) -> Snapshot {
    let mut snapshot = signed_in(vec![draft(1)]);
    snapshot.adding_title = AddingTitle {
        round: 1,
        access,
        lookup: Lookup {
            query: "A".into(),
            results,
            ..Default::default()
        },
        ..Default::default()
    };
    snapshot
}

/// The dialog open over a search, with the engine's answer.
fn opened(snapshot: Snapshot) -> Harness {
    let harness = Harness::new(signed_in(vec![draft(1)]));
    let key = state(&harness).get_drafts().row_data(0).unwrap().key;
    harness.controller.pick_manga(&key);
    harness.draw();
    assert!(state(&harness).get_search_can_add());
    harness.take();
    harness.controller.open_new_title();
    harness.draw();
    assert_eq!(harness.take(), [Command::OpenNewTitle(1, "A".into())]);
    assert_eq!(state(&harness).get_title_step(), TitleStep::Checking);
    harness.apply(snapshot);
    harness
}

fn state(harness: &Harness) -> State<'_> {
    harness.controller.window().global::<State>()
}

#[test]
fn two_presses_of_enter_add_the_title_from_anilist() {
    let harness = opened(answer(leader(), vec![found()]));
    assert_eq!(state(&harness).get_title_step(), TitleStep::Search);
    harness.key(Key::Return);
    assert_eq!(state(&harness).get_title_step(), TitleStep::Form);
    harness.key(Key::Return);
    harness.key(Key::Return);
    let title = NewTitle {
        title: "Frieren".into(),
        group_id: Some(1),
        author_name: "Yamada".into(),
        alternative_titles: vec!["Sousou no Frieren".into(), "Frieren, the Slayer".into()],
        description: "Seorang elf.".into(),
        genres: vec!["Drama".into(), "Fantasy".into()],
        status: Some("COMPLETED".into()),
        anilist_id: Some(7),
        mal_id: None,
    };
    assert_eq!(
        harness.take(),
        [Command::AddTitle(vec![1], Box::new(title))]
    );

    // While it is on its way Esc does nothing.
    let mut snapshot = answer(leader(), vec![found()]);
    snapshot.adding_title.saving = true;
    harness.apply(snapshot.clone());
    harness.key(Key::Escape);
    assert!(state(&harness).get_title_saving());
    assert!(harness.controller.local.borrow().adding.is_some());

    snapshot.adding_title.saving = false;
    snapshot.adding_title.added = true;
    harness.apply(snapshot);
    assert!(harness.controller.local.borrow().adding.is_none());
    // The keyboard is back in the window.
    let mut reached = false;
    for _ in 0..12 {
        harness.key(Key::Tab);
        reached |= harness.editing().is_some();
    }
    assert!(reached);
}

#[test]
fn another_text_is_looked_up_before_anything_is_chosen() {
    let harness = opened(answer(leader(), vec![found()]));
    harness.press("x");
    harness.key(Key::Return);
    // The field had all of the text marked.
    assert_eq!(harness.take(), [Command::LookUpTitle("x".into())]);
    assert_eq!(state(&harness).get_title_step(), TitleStep::Search);
}

#[test]
fn a_title_that_is_there_is_used_instead() {
    let mut there = found();
    there.existing = Some(MangaRef {
        id: "m".into(),
        title: "Frieren".into(),
    });
    let harness = opened(answer(leader(), vec![there]));
    harness.key(Key::Return);
    assert_eq!(state(&harness).get_title_step(), TitleStep::Existing);
    harness.key(Key::Return);
    let manga = MangaRef {
        id: "m".into(),
        title: "Frieren".into(),
    };
    assert_eq!(
        harness.take(),
        [Command::SetManga(vec![1], KOMIKDEX, manga)]
    );
}

#[test]
fn staff_add_by_hand_without_a_group() {
    let harness = opened(answer(AccessState::Direct, Vec::new()));
    harness.controller.fill_title();
    harness.draw();
    assert_eq!(
        state(&harness).get_title_note(),
        "Judul langsung tampil di website."
    );
    harness.key(Key::Return);
    let title = NewTitle {
        title: "A".into(),
        status: Some("ONGOING".into()),
        ..Default::default()
    };
    assert_eq!(
        harness.take(),
        [Command::AddTitle(vec![1], Box::new(title))]
    );
}

#[test]
fn someone_who_may_not_add_reads_why_and_leaves() {
    let harness = opened(answer(AccessState::No, vec![found()]));
    assert_eq!(state(&harness).get_title_step(), TitleStep::Refused);
    assert!(
        state(&harness)
            .get_title_message()
            .contains("pemimpin grup")
    );
    harness.key(Key::Return);
    assert!(harness.take().is_empty());
}

#[test]
fn the_keyboard_stays_inside_the_form_and_escape_closes_it() {
    let harness = opened(answer(leader(), vec![found()]));
    harness.key(Key::Return);
    for _ in 0..20 {
        harness.key(Key::Tab);
        assert_eq!(harness.editing(), None, "Tab left the popup");
    }
    // The synopsis takes no tabs.
    assert_eq!(state(&harness).get_title_synopsis(), "Seorang elf.");
    harness.key(Key::Escape);
    let mut reached = false;
    for _ in 0..12 {
        harness.key(Key::Tab);
        reached |= harness.editing().is_some();
    }
    assert!(reached);
}

#[test]
fn after_a_lost_answer_the_search_is_offered_and_not_another_try() {
    let harness = opened(answer(leader(), vec![found()]));
    harness.key(Key::Return);
    let mut snapshot = answer(leader(), vec![found()]);
    snapshot.adding_title.problem = Some(SaveProblem {
        message: "Belum pasti.".into(),
        unsure: true,
    });
    harness.apply(snapshot);
    assert!(!state(&harness).get_title_ready());
    harness.controller.add_title();
    assert!(harness.take().is_empty());
    harness.key(Key::Return);
    assert_eq!(
        harness.take(),
        [Command::SearchManga(KOMIKDEX, "Frieren".into())]
    );
    assert_eq!(state(&harness).get_search_initial(), "Frieren");
}

#[test]
fn what_the_form_takes_apart() {
    assert_eq!(view::split(" a ; ; b, c ", ';'), ["a", "b, c"]);
    assert_eq!(
        view::status_name(view::status_index(Some("HIATUS"))).as_deref(),
        Some("HIATUS")
    );
    assert_eq!(view::status_name(view::status_index(None)), None);
    assert_eq!(view::manual_name(" Judul ", "Seri"), "Judul");
    assert_eq!(
        view::manual_name("https://anilist.co/manga/7", "Seri"),
        "Seri"
    );
    assert_eq!(view::manual_name("118586", "Seri"), "Seri");
    assert_eq!(view::title_note(&found()), "Yamada");
    let failed = Lookup {
        query: "a".into(),
        error: Some("Terlalu sering.".into()),
        ..Default::default()
    };
    let shown = view::titles(Some(&failed), "a");
    assert_eq!(
        (shown.status.as_str(), shown.failed),
        ("Terlalu sering.", true)
    );
    assert!(
        view::titles(Some(&Lookup::default()), "")
            .results
            .is_empty()
    );
}

#[test]
fn viewing_as_another_role_shows_one_line() {
    let harness = Harness::new(signed_in(vec![draft(1)]));
    assert_eq!(state(&harness).get_viewing_as(), "");
    let mut snapshot = signed_in(vec![draft(1)]);
    snapshot.sites[0].view_as = Some(ViewAs {
        label: "Uploader".into(),
        until: None,
    });
    harness.apply(snapshot.clone());
    assert_eq!(
        state(&harness).get_viewing_as(),
        "Kamu melihat sebagai Uploader. Kembali ke Admin lewat website."
    );
    // 12.05 UTC, seven hours ahead.
    snapshot.sites[0].view_as = Some(ViewAs {
        label: "Uploader".into(),
        until: Some(12 * 3600 + 5 * 60),
    });
    let clock = Clock {
        zone: Zone(|_| 7 * 3600),
        now: 0,
    };
    assert_eq!(
        view::viewing_as(&snapshot, clock),
        "Kamu melihat sebagai Uploader sampai 19.05. Kembali ke Admin lewat website."
    );
    harness.apply(signed_in(vec![draft(1)]));
    assert_eq!(state(&harness).get_viewing_as(), "");

    harness.controller.focused(false);
    assert!(harness.take().is_empty());
    harness.controller.focused(true);
    assert_eq!(harness.take(), [Command::CheckAccount]);
}
