use komikdex_core::engine::{Outdated, Queued, QueuedState, Update, UpdateState};

use super::*;
use crate::Actions;

fn update(state: UpdateState) -> Option<Update> {
    Some(Update {
        version: "1.2.0".into(),
        page: "https://github.com/Alterkai/komikdex-desktop/releases/tag/v1.2.0".into(),
        installable: true,
        state,
    })
}

fn chapter(state: QueuedState) -> Queued {
    Queued {
        id: 9,
        chapter: 9,
        site: KOMIKDEX,
        folder: PathBuf::from("/a/9"),
        manga: MangaRef {
            id: "a".into(),
            title: "A".into(),
        },
        number: "9".into(),
        title: String::new(),
        group: "Tim".into(),
        pages: 10,
        state,
        publish: Publish::Now,
        late: false,
        exists: false,
    }
}

fn with(state: UpdateState, queue: Vec<Queued>) -> Snapshot {
    Snapshot {
        update: update(state),
        queue,
        ..signed_in(Vec::new())
    }
}

fn uploading() -> Vec<Queued> {
    vec![chapter(QueuedState::Uploading { done: 1, total: 10 })]
}

fn done() -> Vec<Queued> {
    vec![chapter(QueuedState::Done)]
}

fn actions(harness: &Harness) -> Actions<'_> {
    harness.controller.window().global::<Actions>()
}

#[test]
fn one_click_downloads_and_installs() {
    let harness = Harness::new(with(UpdateState::Available, Vec::new()));
    let state = harness.controller.window().global::<State>();
    assert!(state.get_update_bar());
    assert_eq!(state.get_update_text(), "Versi 1.2.0 sudah ada");
    actions(&harness).invoke_install_update();
    assert_eq!(harness.take(), [Command::DownloadUpdate]);

    harness.apply(with(UpdateState::Downloading { percent: 42 }, Vec::new()));
    assert!(state.get_update_downloading());
    assert_eq!(state.get_update_text(), "Mengunduh versi 1.2.0… 42%");

    harness.apply(with(UpdateState::Ready, Vec::new()));
    assert_eq!(harness.take(), [Command::InstallUpdate]);

    harness.apply(with(UpdateState::Launched, Vec::new()));
    assert!(!harness.controller.window().window().is_visible());
}

#[test]
fn waiting_until_the_uploads_are_done() {
    let harness = Harness::new(with(UpdateState::Downloading { percent: 99 }, uploading()));
    let state = harness.controller.window().global::<State>();
    harness.apply(with(UpdateState::Ready, uploading()));
    assert_eq!(harness.take(), []);
    assert_eq!(state.get_confirm_no(), "Setelah selesai");
    assert!(
        state
            .get_confirm_body()
            .starts_with("Upload sedang berjalan.")
    );

    actions(&harness).invoke_confirm_closed(true);
    assert_eq!(harness.take(), []);
    assert_eq!(state.get_update_action(), "Perbarui sekarang");
    harness.apply(with(UpdateState::Ready, uploading()));
    assert_eq!(harness.take(), []);

    harness.apply(with(UpdateState::Ready, done()));
    assert_eq!(harness.take(), [Command::InstallUpdate]);
    harness.apply(with(UpdateState::Ready, done()));
    assert_eq!(harness.take(), [], "asked for once");
}

#[test]
fn installing_in_spite_of_an_upload() {
    let harness = Harness::new(with(UpdateState::Available, uploading()));
    harness.apply(with(UpdateState::Ready, uploading()));
    actions(&harness).invoke_confirmed();
    assert_eq!(harness.take(), [Command::InstallUpdate]);
}

#[test]
fn closing_the_question_with_esc_installs_nothing() {
    let harness = Harness::new(with(UpdateState::Available, uploading()));
    harness.apply(with(UpdateState::Ready, uploading()));
    actions(&harness).invoke_confirm_closed(false);
    harness.apply(with(UpdateState::Ready, done()));
    assert_eq!(harness.take(), []);
    actions(&harness).invoke_install_update();
    assert_eq!(harness.take(), [Command::InstallUpdate]);
}

#[test]
fn a_copy_that_cannot_install_opens_the_release_page() {
    let mut snapshot = with(UpdateState::Available, Vec::new());
    snapshot.update.as_mut().unwrap().installable = false;
    let harness = Harness::new(snapshot);
    actions(&harness).invoke_install_update();
    assert_eq!(harness.take(), []);
    assert_eq!(
        harness.controller.local.borrow().browsed,
        ["https://github.com/Alterkai/komikdex-desktop/releases/tag/v1.2.0"]
    );
}

#[test]
fn later_hides_the_bar_but_not_the_button_of_an_outdated_app() {
    let harness = Harness::new(with(UpdateState::Available, Vec::new()));
    let state = harness.controller.window().global::<State>();
    actions(&harness).invoke_later_update();
    harness.apply(with(UpdateState::Available, Vec::new()));
    assert!(!state.get_update_bar());

    let mut outdated = with(UpdateState::Available, Vec::new());
    outdated.sites[0].outdated = Some(Outdated { min_version: None });
    harness.apply(outdated.clone());
    assert_eq!(state.get_update_action(), "Perbarui");
    // Nothing published yet, nothing to press.
    outdated.update = None;
    harness.apply(outdated);
    assert_eq!(state.get_update_action(), "");
}
