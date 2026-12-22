//! The two library pages, driven through the real window.

use komikdex_core::engine::{
    Library, LibraryJob, LibraryJobKind, LibraryJobState, LibraryManga, OptimizeFormat,
    OptimizeSettings, OptimizedChapter,
};

use super::*;

fn library() -> Library {
    Library {
        loaded: true,
        can_optimize: true,
        backup_folder: Some("/cadangan".into()),
        mangas: vec![LibraryManga {
            id: "a".into(),
            title: "A".into(),
            chapters: 3,
            pages: 60,
            backed_up: 1,
            heavy_pages: 40,
        }],
        ..Default::default()
    }
}

fn with(library: Library) -> Snapshot {
    Snapshot {
        library,
        ..signed_in(Vec::new())
    }
}

fn job(kind: LibraryJobKind, state: LibraryJobState) -> LibraryJob {
    LibraryJob {
        kind,
        state,
        chapters_done: 1,
        chapters_total: 2,
        current: String::new(),
        pages_done: 0,
        pages_total: 0,
        bytes: 0,
        failures: Vec::new(),
    }
}

fn state(harness: &Harness) -> State<'_> {
    harness.controller.window().global::<State>()
}

fn actions(harness: &Harness) -> Actions<'_> {
    harness.controller.window().global::<Actions>()
}

#[test]
fn signing_in_asks_for_the_library_once_so_the_tabs_are_right() {
    headless::install().unwrap();
    let engine = Arc::new(Recorder::default());
    *engine.snapshot.lock().unwrap() = signed_in(Vec::new());
    let shared = engine.clone();
    let controller = Controller::new(|_| Ok(shared as Arc<dyn Engine>)).unwrap();
    controller.apply(signed_in(Vec::new()), Instant::now());
    assert_eq!(*engine.commands.lock().unwrap(), [Command::LoadLibrary]);
}

#[test]
fn each_visit_to_a_library_page_loads_once() {
    let harness = Harness::new(with(library()));
    actions(&harness).invoke_open_page(1);
    harness.apply(with(library()));
    actions(&harness).invoke_open_page(1);
    assert_eq!(harness.take(), [Command::LoadLibrary]);
    actions(&harness).invoke_open_page(2);
    actions(&harness).invoke_open_page(0);
    assert_eq!(harness.take(), [Command::LoadLibrary]);
}

#[test]
fn the_smaller_images_page_goes_away_with_the_permission() {
    let harness = Harness::new(with(library()));
    harness.controller.shortcut(2);
    assert_eq!(state(&harness).get_page(), 2);
    let mut other = library();
    other.can_optimize = false;
    harness.apply(with(other));
    assert_eq!(state(&harness).get_page(), 0);
    harness.controller.shortcut(2);
    assert_eq!(state(&harness).get_page(), 0);
}

#[test]
fn a_backup_can_be_tried_again_with_the_same_mangas() {
    let harness = Harness::new(with(library()));
    harness.controller.shortcut(1);
    harness.take();
    actions(&harness).invoke_start_job(1);
    assert_eq!(harness.take(), [Command::StartBackup(vec!["a".into()])]);

    let mut failed = library();
    failed.mangas[0].backed_up = 3;
    let mut done = job(LibraryJobKind::Backup, LibraryJobState::Finished);
    done.failures = vec![komikdex_core::engine::LibraryFailure {
        chapter: "A chapter 2".into(),
        message: "Gagal.".into(),
    }];
    failed.job = Some(done);
    harness.apply(with(failed));
    assert!(state(&harness).get_backup_job().can_retry);
    actions(&harness).invoke_retry_job(1);
    assert_eq!(harness.take(), [Command::StartBackup(vec!["a".into()])]);
}

#[test]
fn making_images_smaller_is_confirmed_the_first_time_only() {
    let harness = Harness::new(with(library()));
    harness.controller.shortcut(2);
    harness.take();
    actions(&harness).invoke_tick_manga(2, "a".into());
    actions(&harness).invoke_start_job(2);
    assert_eq!(harness.take(), []);
    assert_eq!(state(&harness).get_confirm_title(), "Optimalkan 40 gambar?");
    actions(&harness).invoke_confirmed();
    let start = Command::StartOptimize(vec!["a".into()]);
    assert_eq!(harness.take(), std::slice::from_ref(&start));
    actions(&harness).invoke_start_job(2);
    assert_eq!(harness.take(), [start]);
}

#[test]
fn old_images_are_put_back_only_after_a_yes() {
    let mut lib = library();
    lib.optimized = vec![OptimizedChapter {
        id: "a-1".into(),
        manga: "A".into(),
        number: "1".into(),
        pages: 20,
        saved: 1000,
        restorable_until: u64::MAX / 2,
        restoring: false,
    }];
    let harness = Harness::new(with(lib));
    actions(&harness).invoke_restore_images("a-1".into());
    assert_eq!(harness.take(), []);
    actions(&harness).invoke_confirmed();
    assert_eq!(harness.take(), [Command::RestoreImages("a-1".into())]);
}

#[test]
fn restoring_from_the_backup_folder_goes_to_the_uploads() {
    let harness = Harness::new(with(library()));
    harness.controller.shortcut(1);
    harness.take();
    actions(&harness).invoke_restore_backup(false);
    assert_eq!(harness.take(), [Command::RestoreBackup("/cadangan".into())]);
    assert_eq!(state(&harness).get_page(), 0);
}

#[test]
fn dropped_folders_bring_the_upload_page_back() {
    let harness = Harness::new(with(library()));
    harness.controller.shortcut(1);
    harness.controller.dropped(PathBuf::from("/a"));
    std::thread::sleep(DROP_SETTLES * 2);
    harness.draw();
    assert_eq!(state(&harness).get_page(), 0);
}

#[test]
fn leaving_during_a_library_job_asks_first() {
    let mut lib = library();
    lib.job = Some(job(LibraryJobKind::Backup, LibraryJobState::Running));
    let harness = Harness::new(with(lib));
    assert_eq!(state(&harness).get_backup_badge(), "50%");
    harness.controller.attach_desktop();
    let window = harness.controller.window();
    window.window().dispatch_event(WindowEvent::CloseRequested);
    harness.draw();
    assert!(window.window().is_visible());
    assert_eq!(state(&harness).get_confirm_title(), "Tutup aplikasi?");

    harness.controller.sign_out();
    assert_eq!(harness.take(), []);
    assert_eq!(state(&harness).get_confirm_title(), "Keluar dari akun?");
    actions(&harness).invoke_confirmed();
    assert_eq!(harness.take(), [Command::SignOut]);
}

#[test]
fn tab_stays_on_the_page_that_shows() {
    let mut snapshot = with(library());
    snapshot.drafts = vec![draft(1), draft(2)];
    let harness = Harness::new(snapshot);
    harness.controller.shortcut(1);
    harness.draw();
    for _ in 0..30 {
        harness.key(Key::Tab);
        assert_eq!(harness.editing(), None);
    }
}

#[test]
fn a_thousand_mangas_are_listed_and_ticked_by_keyboard() {
    let mut lib = library();
    lib.mangas = (0..1000)
        .map(|n| LibraryManga {
            id: format!("m{n:04}"),
            title: format!("Manga {n:04}"),
            chapters: 2,
            pages: 40,
            backed_up: 0,
            heavy_pages: 1,
        })
        .collect();
    let harness = Harness::new(with(lib));
    harness.controller.shortcut(1);
    harness.draw();
    assert_eq!(state(&harness).get_backup_rows().row_count(), 1000);
    actions(&harness).invoke_tick_all(1);
    assert_eq!(state(&harness).get_backup_button(), "Simpan");
    actions(&harness).invoke_search_mangas(1, "0999".into());
    harness.draw();
    assert_eq!(state(&harness).get_backup_rows().row_count(), 1);
}

#[test]
fn settings_are_tried_and_saved_from_the_dialog() {
    let harness = Harness::new(with(library()));
    harness.controller.shortcut(2);
    harness.take();
    actions(&harness).invoke_open_settings();
    let state = state(&harness);
    assert_eq!((state.get_opt_quality(), state.get_opt_saving()), (82, 1));
    assert!(state.get_opt_auto() && state.get_opt_preset() == 1);
    let tries = crate::library::PRESETS.iter().map(|p| p.1).collect();
    let mangas = vec!["a".into()];
    assert_eq!(
        harness.take(),
        [Command::EstimateOptimize { mangas, tries }]
    );
    actions(&harness).invoke_choose_preset(0);
    assert_eq!((state.get_opt_quality(), state.get_opt_preset()), (65, 0));
    // The controls start from the choice made.
    actions(&harness).invoke_set_auto(false);
    assert_eq!((state.get_opt_quality(), state.get_opt_width()), (65, 2));
    state.set_opt_saving(1);
    state.set_opt_format(1);
    state.set_opt_quality(60);
    state.set_opt_width(2);
    state.set_opt_gray(3);
    actions(&harness).invoke_settings_edited();
    actions(&harness).invoke_preview_settings(false);
    actions(&harness).invoke_preview_settings(true);
    actions(&harness).invoke_save_settings();
    let settings = OptimizeSettings {
        format: OptimizeFormat::WebpLossless,
        quality: 60,
        max_width: 1600,
        grays: 16,
        ..Default::default()
    };
    // Nothing is ticked, so it looks at the manga with most to do.
    let preview = |nth| Command::PreviewOptimize {
        mangas: vec!["a".into()],
        settings,
        nth,
    };
    assert_eq!(
        harness.take(),
        [
            preview(0),
            preview(1),
            Command::SetOptimizeSettings(settings)
        ]
    );
    actions(&harness).invoke_reset_settings();
    assert_eq!((state.get_opt_quality(), state.get_opt_preset()), (82, 1));
}
