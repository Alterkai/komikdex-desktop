//! The project page in the real window.

use komikdex_core::project::{
    Chapter, Hit, Placement, Project, Promo, PromoItem, Stage, StageKind, Title, TranslationSearch,
    Version,
};

use super::*;
use crate::Projects;

const PAGE: i32 = 3;

fn stage(paths: &[&str]) -> Stage {
    let version = |path: &&str| Version {
        path: path.into(),
        name: path.to_string(),
        ..Default::default()
    };
    Stage {
        versions: paths.iter().map(version).collect(),
        chosen: None,
    }
}

fn title(name: &str) -> Title {
    let chapter = |number: u32, done: &[&str]| Chapter {
        key: number.to_string(),
        number: number.to_string(),
        name: format!("Chapter {number}"),
        folder: format!("/p/{name}/{number}").into(),
        raw: stage(&["/raw"]),
        translation: stage(&["/tl b.txt", "/tl a.txt"]),
        clean: stage(&[]),
        done: stage(done),
    };
    Title {
        name: name.into(),
        folder: format!("/p/{name}").into(),
        chapters: vec![chapter(3, &[]), chapter(2, &["/d2"]), chapter(1, &["/d1"])],
        notes: Vec::new(),
    }
}

fn promo(id: u64) -> Promo {
    Promo {
        id,
        name: format!("P{id}"),
        file: "x.png".into(),
        on: true,
        credit: false,
        titles: None,
        until: None,
    }
}

fn with(project: Project) -> Snapshot {
    Snapshot {
        project,
        ..signed_in(Vec::new())
    }
}

fn filled() -> Project {
    let hit = |file: &str, text: Option<&str>| Hit {
        path: format!("/p/A/{file}").into(),
        file: file.into(),
        title: "A".into(),
        chapter: "Chapter 1".into(),
        line: text.unwrap_or_default().into(),
        modified: 0,
        old: false,
        text: text.map(Into::into),
    };
    let item = |id| PromoItem {
        promo: promo(id),
        thumb: None,
    };
    Project {
        folder: Some("/p".into()),
        titles: Arc::new(vec![title("A"), title("B")]),
        search: TranslationSearch {
            total: 2,
            hits: Arc::new(vec![hit("1.txt", Some("Janji")), hit("2.doc", None)]),
            ..Default::default()
        },
        promos: vec![item(1), item(2)],
        ..Default::default()
    }
}

fn opened(project: Project) -> Harness {
    let harness = Harness::new(with(project));
    harness.controller.shortcut(PAGE);
    harness.draw();
    harness
}

fn projects(harness: &Harness) -> Projects<'_> {
    harness.controller.window().global::<Projects>()
}

fn page(harness: &Harness) -> i32 {
    harness.controller.window().global::<State>().get_page()
}

fn browsed(harness: &Harness) -> Vec<String> {
    std::mem::take(&mut harness.controller.local.borrow_mut().browsed)
}

#[test]
fn coming_to_the_page_reads_the_folder_again() {
    let harness = opened(filled());
    assert_eq!(harness.take(), [Command::ReadProject]);
    // Not at every visit.
    harness.controller.shortcut(0);
    harness.controller.shortcut(PAGE);
    harness.controller.focused(true);
    assert_eq!(harness.take(), [Command::CheckAccount]);
}

#[test]
fn a_title_is_chosen_and_its_steps_open_or_ask() {
    let harness = opened(filled());
    harness.take();
    let global = projects(&harness);
    assert_eq!(global.get_title_name(), "A");
    global.invoke_choose_title("/p/B".into());
    assert_eq!(global.get_title_name(), "B");
    // Typing leaves the title that is shown alone.
    global.invoke_filter_titles("a".into());
    harness.draw();
    assert_eq!(
        (global.get_titles().row_count(), &*global.get_title_name()),
        (1, "B")
    );

    global.invoke_step_clicked("3".into(), 0, 0.0, 0.0);
    global.invoke_step_clicked("3".into(), 2, 0.0, 0.0);
    assert_eq!(browsed(&harness), ["/raw"], "what is missing does nothing");
    global.invoke_step_clicked("3".into(), 1, 0.0, 0.0);
    harness.draw();
    let actions = harness.controller.window().global::<Actions>();
    actions.invoke_menu_chosen(1);
    assert_eq!(
        harness.take(),
        [Command::PickVersion {
            title: "/p/B".into(),
            chapter: "3".into(),
            kind: StageKind::Translation,
            path: "/tl a.txt".into(),
        }]
    );
    global.invoke_step_clicked("3".into(), 1, 0.0, 0.0);
    actions.invoke_menu_chosen(2);
    assert_eq!(browsed(&harness), ["/p/B/3"]);
}

#[test]
fn finished_chapters_go_to_the_drafts() {
    let harness = opened(filled());
    harness.take();
    let global = projects(&harness);
    assert_eq!(global.get_ready_count(), 2);
    global.invoke_prepare("3".into());
    assert_eq!(
        (harness.take(), page(&harness)),
        (vec![], PAGE),
        "it is not finished"
    );
    global.invoke_prepare("1".into());
    let one = |key: &str| ("/p/A".into(), key.to_string());
    assert_eq!(harness.take(), [Command::PrepareChapters(vec![one("1")])]);
    assert_eq!(page(&harness), 0);

    let mut listed = draft(1);
    listed.folder = "/d2".into();
    harness.apply(Snapshot {
        drafts: vec![listed],
        ..with(filled())
    });
    harness.controller.shortcut(PAGE);
    harness.draw();
    global.invoke_prepare_all();
    let prepared = Command::PrepareChapters(vec![one("1")]);
    assert!(
        harness.take().contains(&prepared),
        "the other one is listed already"
    );
}

#[test]
fn translations_are_searched_copied_and_opened() {
    let harness = opened(filled());
    harness.take();
    let global = projects(&harness);
    global.invoke_show(1);
    harness.draw();
    for letter in ["j", "a"] {
        harness.press(letter);
    }
    global.invoke_open_title_menu(0.0, 0.0);
    let actions = harness.controller.window().global::<Actions>();
    actions.invoke_menu_chosen(2);
    let search = |query: &str, title: Option<&str>| Command::SearchTranslations {
        query: query.into(),
        title: title.map(Into::into),
    };
    let sent = harness.take();
    assert_eq!(sent[..2], [search("j", None), search("ja", None)]);
    assert_eq!(
        sent[2],
        search("", Some("B")),
        "with what the engine last knew"
    );

    global.invoke_copy_text("/p/A/1.txt".into());
    global.invoke_copy_text("/p/A/2.doc".into());
    let copied = |at| global.get_hits().row_data(at).unwrap().copied;
    assert!(copied(0) && !copied(1));
    global.invoke_open_file("/p/A/2.doc".into());
    global.invoke_open_file("/etc/passwd".into());
    assert_eq!(browsed(&harness), ["/p/A/2.doc"], "only what was found");
}

#[test]
fn a_promotion_is_edited_and_removed() {
    let harness = opened(filled());
    harness.take();
    let global = projects(&harness);
    global.invoke_show(2);
    harness.draw();
    global.invoke_toggle_promo("2".into());
    let off = Promo {
        on: false,
        ..promo(2)
    };
    assert_eq!(harness.take(), [Command::SetPromo(off)]);

    global.invoke_edit_promo("1".into());
    harness.draw();
    assert!(global.get_edit_ready());
    global.set_edit_for(1);
    global.invoke_edited();
    assert!(!global.get_edit_ready(), "for no title at all");
    global.invoke_tick_title("B".into());
    global.set_edit_until("31/12/2020".into());
    global.invoke_edited();
    assert!(!global.get_edit_ready() && !global.get_edit_note().is_empty());
    global.invoke_save_promo();
    assert_eq!(harness.take(), []);
    global.set_edit_until("".into());
    global.set_edit_kind(1);
    global.set_edit_name(" Kredit ".into());
    global.invoke_save_promo();
    let saved = Promo {
        name: "Kredit".into(),
        credit: true,
        titles: Some(vec!["B".into()]),
        ..promo(1)
    };
    assert_eq!(harness.take(), [Command::SetPromo(saved)]);

    global.invoke_edit_promo("1".into());
    harness.draw();
    harness.key(Key::Escape);
    global.invoke_remove_promo();
    assert_eq!(harness.take(), [], "closed without an answer");
    global.invoke_edit_promo("1".into());
    global.invoke_remove_promo();
    assert_eq!(harness.take(), [Command::RemovePromo(1)]);
}

#[test]
fn the_placement_is_changed_and_says_when_nothing_is_left() {
    let harness = opened(filled());
    harness.take();
    let global = projects(&harness);
    global.invoke_show(2);
    harness.draw();
    assert_eq!(global.get_samples().row_count(), 2);
    let standard = Placement::default();
    global.invoke_toggle_spot(0);
    global.invoke_set_inside(2);
    global.invoke_shuffle();
    let sent = [
        Placement {
            before: true,
            ..standard
        },
        Placement {
            inside: 2,
            ..standard
        },
        Placement {
            salt: 1,
            ..standard
        },
    ];
    assert_eq!(harness.take(), sent.map(Command::SetPlacement));
    assert_eq!(global.get_placement_hint(), "");
    let nowhere = Placement {
        early: false,
        late: false,
        after: false,
        ..standard
    };
    harness.apply(with(Project {
        placement: nowhere,
        ..filled()
    }));
    assert_ne!(global.get_placement_hint(), "");
}

#[test]
fn drops_belong_to_what_is_open() {
    let harness = opened(filled());
    harness.take();
    let drop = |path: &str| {
        harness
            .controller
            .dropped_on_project(&mut vec![path.into()])
    };
    assert!(!drop("/x.png"), "a chapter to upload");
    projects(&harness).invoke_show(2);
    assert!(drop("/x.png"));
    assert_eq!(harness.take(), [Command::AddPromos(vec!["/x.png".into()])]);
    harness.controller.shortcut(0);
    assert!(!drop("/x.png"));
}

#[test]
fn without_a_folder_one_can_be_dropped() {
    let harness = opened(Project::default());
    assert_eq!(harness.take(), [], "there is nothing to read yet");
    assert_eq!(projects(&harness).get_folder(), "");
    let folder = std::env::temp_dir();
    let mut paths = vec![folder.clone()];
    assert!(harness.controller.dropped_on_project(&mut paths));
    assert_eq!(harness.take(), [Command::SetProjectFolder(folder)]);
}

#[test]
fn the_page_can_be_hidden_and_shown_again() {
    let harness = opened(filled());
    harness.take();
    let actions = harness.controller.window().global::<Actions>();
    let choose = || {
        actions.invoke_open_account_menu(0.0, 0.0);
        actions.invoke_menu_chosen(4);
    };
    choose();
    assert_eq!(
        (harness.take(), page(&harness)),
        (vec![Command::HideProject(true)], 0)
    );
    harness.apply(with(Project {
        hidden: true,
        ..filled()
    }));
    let state = harness.controller.window().global::<State>();
    assert!(!state.get_has_project());
    harness.controller.shortcut(PAGE);
    assert_eq!(page(&harness), 0);
    choose();
    assert_eq!(harness.take(), [Command::HideProject(false)]);
}
