//! The two library pages, driven through the real window.

use komikdex_core::engine::{
    BackupScope, Estimate, JobSteps, Library, LibraryJob, LibraryJobKind, LibraryJobState,
    LibraryManga, MangaKey, OptimizeFormat, OptimizeSettings, OptimizedChapter, Outdated, Queued,
    RepairState, Request, Sample, SampleSide, Sends,
};

use super::*;

fn library() -> Library {
    Library {
        loaded: true,
        can_optimize: true,
        backup_folder: Some("/cadangan".into()),
        mangas: vec![LibraryManga {
            site: KOMIKDEX,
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
        sites: vec![KOMIKDEX],
        state,
        chapters_done: 1,
        chapters_total: 2,
        current: String::new(),
        pages_done: 0,
        pages_total: 0,
        bytes: 0,
        steps: JobSteps::default(),
        failures: Vec::new(),
    }
}

fn queued(id: ChapterId, state: QueuedState) -> Queued {
    Queued {
        id,
        chapter: id,
        site: KOMIKDEX,
        folder: "/x".into(),
        manga: MangaRef {
            id: "a".into(),
            title: "A".into(),
        },
        number: id.to_string(),
        title: String::new(),
        group: "Tim".into(),
        pages: 10,
        state,
        publish: Publish::Now,
        late: false,
        exists: false,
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
    assert_eq!(
        harness.take(),
        [Command::StartBackup(vec![MangaKey {
            site: KOMIKDEX,
            id: "a".into(),
        }])]
    );

    let mut failed = library();
    failed.mangas[0].backed_up = 3;
    let mut done = job(LibraryJobKind::Backup, LibraryJobState::Finished);
    done.failures = vec![komikdex_core::engine::LibraryFailure {
        site: false,
        chapter: "A chapter 2".into(),
        message: "Gagal.".into(),
    }];
    failed.job = Some(done);
    harness.apply(with(failed));
    assert!(state(&harness).get_backup_job().can_retry);
    actions(&harness).invoke_retry_job(1);
    assert_eq!(
        harness.take(),
        [Command::StartBackup(vec![MangaKey {
            site: KOMIKDEX,
            id: "a".into(),
        }])]
    );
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

    harness.controller.sign_out("0", false);
    assert_eq!(harness.take(), []);
    assert_eq!(state(&harness).get_confirm_title(), "Keluar dari akun?");
    actions(&harness).invoke_confirmed();
    assert_eq!(harness.take(), [Command::SignOut(KOMIKDEX)]);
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
            site: KOMIKDEX,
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

fn sample(settings: OptimizeSettings) -> Arc<Sample> {
    let side = |bytes| SampleSide {
        bytes,
        width: 1,
        height: 1,
        crop_width: 1,
        crop_height: 1,
        crop: vec![0; 3],
    };
    Arc::new(Sample {
        page: "A chapter 1, halaman 2".into(),
        settings,
        before: side(100),
        after: side(40),
        replaces: true,
        slices: 1,
        middle: (0, 0),
    })
}

/// What an analysis of the manga finds: the strongest method takes detail away.
fn analysed(mut library: Library) -> Library {
    library.estimate = Estimate {
        mangas: vec!["a".into()],
        tries: crate::library::PRESETS.iter().map(|p| p.1).collect(),
        heavy_pages: 40,
        sampled: 4,
        before: 1000,
        after: vec![200, 400, 600],
        likeness: vec![880, 985, 995],
        ..Default::default()
    };
    library
}

fn preview(settings: OptimizeSettings, nth: usize) -> Command {
    Command::PreviewOptimize {
        mangas: vec!["a".into()],
        settings,
        nth,
    }
}

/// The optimising page with its manga ticked and the analysis asked for.
fn analysing() -> Harness {
    let harness = Harness::new(with(library()));
    harness.controller.shortcut(2);
    actions(&harness).invoke_tick_manga(2, "0/a".into());
    harness.take();
    actions(&harness).invoke_start_job(2);
    harness
}

#[test]
fn images_are_analysed_before_they_can_be_optimised() {
    let harness = analysing();
    let [_, balanced, quality] = crate::library::PRESETS.map(|p| p.1);
    let tries = crate::library::PRESETS.iter().map(|p| p.1).collect();
    let mangas = vec!["a".into()];
    assert_eq!(
        harness.take(),
        [Command::EstimateOptimize { mangas, tries }]
    );
    let state = state(&harness);
    assert_eq!(state.get_analysis_subject(), "A, 40 gambar");
    // Nothing to choose by yet.
    actions(&harness).invoke_optimize();
    assert!(!state.get_optimize_ready());
    assert_eq!(harness.take(), []);

    // The recommended method shows a page by itself, once.
    let mut lib = analysed(library());
    harness.controller.apply(with(lib.clone()), Instant::now());
    harness.controller.apply(with(lib.clone()), Instant::now());
    assert_eq!(harness.take(), [preview(balanced, 0)]);
    assert_eq!(state.get_opt_preset(), 1);
    assert_eq!(state.get_optimize_button(), "Optimalkan dengan Seimbang");

    // Choosing another one shows the same page under it.
    lib.preview.sample = Some(sample(balanced));
    harness.controller.apply(with(lib), Instant::now());
    assert!(state.get_preview_shown() && state.get_preview_current());
    assert_eq!(state.get_preview_after_name(), "Sesudah, Seimbang");
    actions(&harness).invoke_choose_preset(1);
    assert_eq!(harness.take(), []);
    actions(&harness).invoke_preview_settings(true);
    actions(&harness).invoke_choose_preset(2);
    assert_eq!(harness.take(), [preview(balanced, 1), preview(quality, 1)]);

    actions(&harness).invoke_optimize();
    assert_eq!(
        harness.take(),
        [
            Command::SetOptimizeSettings(quality),
            Command::StartOptimize(vec!["a".into()])
        ]
    );
}

#[test]
fn a_method_chosen_early_and_a_failed_analysis_are_respected() {
    let harness = analysing();
    harness.take();
    actions(&harness).invoke_choose_preset(0);
    assert_eq!(harness.take(), []);
    let mut failed = library();
    failed.estimate = Estimate {
        mangas: vec!["a".into()],
        error: Some("Tidak ada internet.".into()),
        ..Default::default()
    };
    harness.controller.apply(with(failed), Instant::now());
    let strongest = crate::library::PRESETS[0].1;
    assert_eq!(harness.take(), [preview(strongest, 0)]);
    // The person may still go on.
    assert!(state(&harness).get_optimize_ready());
}

#[test]
fn a_closed_analysis_downloads_no_page() {
    let harness = analysing();
    harness.take();
    actions(&harness).invoke_close_analysis();
    harness
        .controller
        .apply(with(analysed(library())), Instant::now());
    assert_eq!(harness.take(), []);
}

#[test]
fn settings_made_by_hand_are_looked_at_first() {
    let harness = analysing();
    let mut lib = analysed(library());
    harness.controller.apply(with(lib.clone()), Instant::now());
    harness.take();
    let state = state(&harness);
    let balanced = crate::library::PRESETS[1].1;
    lib.preview.sample = Some(sample(balanced));
    harness.controller.apply(with(lib.clone()), Instant::now());

    // The controls start from the choice made.
    actions(&harness).invoke_set_auto(false);
    assert_eq!((state.get_opt_quality(), state.get_opt_width()), (82, 0));
    assert!(state.get_optimize_ready());
    state.set_opt_format(1);
    state.set_opt_quality(60);
    state.set_opt_width(2);
    state.set_opt_gray(3);
    actions(&harness).invoke_settings_edited();
    assert!(!state.get_optimize_ready() && !state.get_preview_current());
    actions(&harness).invoke_optimize();
    assert_eq!(harness.take(), []);

    let settings = OptimizeSettings {
        format: OptimizeFormat::WebpLossless,
        quality: 60,
        max_width: 1600,
        grays: 16,
        ..Default::default()
    };
    actions(&harness).invoke_preview_settings(false);
    lib.preview.sample = Some(sample(settings));
    lib.settings = settings;
    harness.controller.apply(with(lib), Instant::now());
    assert!(state.get_optimize_ready());
    actions(&harness).invoke_optimize();
    assert_eq!(
        harness.take(),
        [
            preview(settings, 0),
            Command::SetOptimizeSettings(settings),
            Command::StartOptimize(vec!["a".into()])
        ]
    );

    // Back to the ready-made ones, and to what was set by hand the last time.
    actions(&harness).invoke_set_auto(true);
    assert_eq!((state.get_opt_quality(), state.get_opt_preset()), (82, 1));
    actions(&harness).invoke_set_auto(false);
    assert_eq!((state.get_opt_quality(), state.get_opt_width()), (60, 2));
}

#[test]
fn a_stronger_method_is_offered_when_nothing_is_left() {
    let mut lib = library();
    lib.mangas[0].heavy_pages = 0;
    let harness = Harness::new(with(lib.clone()));
    harness.controller.shortcut(2);
    harness.take();
    assert!(state(&harness).get_slim_stronger());
    actions(&harness).invoke_try_stronger();
    let strongest = crate::library::PRESETS[0].1;
    assert_eq!(harness.take(), [Command::SetOptimizeSettings(strongest)]);
    lib.settings = strongest;
    harness.controller.apply(with(lib), Instant::now());
    assert!(!state(&harness).get_slim_stronger());
}

#[test]
fn an_old_version_shows_on_every_page_and_holds_what_needs_the_website() {
    let mut library = library();
    library.optimized = vec![OptimizedChapter {
        id: "c".into(),
        manga: "A".into(),
        number: "1".into(),
        pages: 1,
        saved: 1,
        restorable_until: u64::MAX,
        restoring: false,
    }];
    let mut snapshot = with(library);
    snapshot.queue = vec![queued(1, QueuedState::Waiting)];
    let harness = Harness::new(snapshot.clone());
    actions(&harness).invoke_tick_manga(2, "0/a".into());
    harness.draw();
    let state = state(&harness);
    assert!(!state.get_outdated());
    assert!(state.get_backup_ready() && state.get_slim_ready());

    snapshot.sites[0].outdated = Some(Outdated {
        min_version: Some("1.2.0".into()),
    });
    harness.apply(snapshot.clone());
    assert!(state.get_outdated());
    let detail = state.get_outdated_detail();
    assert!(detail.contains(env!("CARGO_PKG_VERSION")), "{detail}");
    assert!(detail.contains("minimal 1.2.0"), "{detail}");
    assert!(!state.get_backup_ready() && !state.get_slim_ready());
    assert!(!state.get_recent().row_data(0).unwrap().can_restore);
    assert!(!state.get_can_pause());
    assert_eq!(state.get_upload_badge(), "");
    assert!(state.get_overall().starts_with("Menunggu pembaruan"));
    assert_eq!(
        state.get_queue().row_data(0).unwrap().state,
        "Menunggu pembaruan"
    );

    snapshot.sites[0].account = Account::SignedOut { reason: None };
    harness.apply(snapshot.clone());
    assert!(state.get_outdated());

    actions(&harness).invoke_check_version();
    assert_eq!(harness.take(), [Command::CheckVersion]);
    snapshot.sites[0].outdated = None;
    harness.apply(snapshot);
    assert!(!state.get_outdated());
}

#[test]
fn ones_own_groups_are_counted_and_saved_without_ticking() {
    let chapter = |number: u32, mine: bool, backed_up: bool| komikdex_core::engine::LibraryEntry {
        site: KOMIKDEX,
        manga: "a".into(),
        id: format!("a-{number}"),
        number: number.into(),
        group: String::new(),
        pages: 20,
        backed_up,
        mine,
    };
    let mut lib = library();
    lib.chapters = Arc::new(vec![
        chapter(1, true, true),
        chapter(2, true, false),
        chapter(3, false, false),
    ]);
    let harness = Harness::new(with(lib));
    harness.controller.shortcut(1);
    harness.take();
    assert_eq!(state(&harness).get_backup_button(), "Simpan 2 chapter");

    actions(&harness).invoke_set_backup_scope(0);
    assert_eq!(state(&harness).get_backup_button(), "Simpan 1 chapter");
    assert_eq!(
        state(&harness).get_backup_summary(),
        "1 dari 2 chapter sudah tersimpan"
    );
    actions(&harness).invoke_start_job(1);
    assert_eq!(harness.take(), [Command::StartBackupOf(BackupScope::Mine)]);

    actions(&harness).invoke_set_backup_scope(1);
    actions(&harness).invoke_start_job(1);
    assert_eq!(harness.take(), [Command::StartBackupOf(BackupScope::All)]);
}

/// One saved chapter, and nobody asked about the network yet.
fn unanswered() -> Library {
    let mut lib = library();
    lib.chapters = Arc::new(vec![komikdex_core::engine::LibraryEntry {
        site: KOMIKDEX,
        manga: "a".into(),
        id: "a-1".into(),
        number: 1.0,
        group: String::new(),
        pages: 20,
        backed_up: true,
        mine: true,
    }]);
    lib.network = Some(komikdex_core::engine::Network {
        without_copy: vec!["a".into()],
        ..Default::default()
    });
    lib
}

/// A window has room for one of these per test.
fn answering(answer: Option<bool>) {
    let harness = Harness::new(with(unanswered()));
    harness.controller.shortcut(1);
    let sent = harness.take();
    assert!(sent.contains(&Command::NetworkAsked), "{sent:?}");
    assert_eq!(
        state(&harness).get_confirm_title(),
        "Ikut jaringan cadangan?"
    );
    match answer {
        Some(true) => actions(&harness).invoke_confirmed(),
        Some(false) => actions(&harness).invoke_confirm_closed(true),
        None => actions(&harness).invoke_confirm_closed(false),
    }
    let wanted = answer.map(Command::AnswerNetwork);
    assert_eq!(harness.take(), wanted.into_iter().collect::<Vec<_>>());
    harness.apply(with(unanswered()));
    assert_eq!(harness.take(), []);
}

#[test]
fn yes_to_the_backup_network_is_an_answer() {
    answering(Some(true));
}

#[test]
fn no_to_the_backup_network_is_an_answer_too() {
    answering(Some(false));
}

#[test]
fn closing_the_question_about_the_network_answers_nothing() {
    answering(None);
}

/// A member of the network who was asked nothing else yet.
fn member(sends: Option<Sends>, requests: &[&str]) -> Library {
    let mut lib = unanswered();
    let network = lib.network.as_mut().unwrap();
    (network.joined, network.asked, network.sends) = (Some(true), true, sends);
    network.requests = requests
        .iter()
        .map(|id| Request {
            chapter: (*id).into(),
            name: format!("Judul chapter {id}"),
            images: 4,
        })
        .collect();
    lib
}

#[test]
fn a_member_is_asked_once_whether_to_send_what_admins_want() {
    let harness = Harness::new(with(member(None, &[])));
    assert_eq!(state(&harness).get_confirm_title(), "", "not on this page");
    harness.controller.shortcut(1);
    let title = state(&harness).get_confirm_title();
    assert_eq!(title, "Kirim gambar kalau admin meminta?");
    harness.take();
    // Closing it is the careful answer.
    actions(&harness).invoke_confirm_closed(false);
    assert_eq!(harness.take(), [Command::SetSends(Sends::Ask)]);
    actions(&harness).invoke_set_sends(0);
    assert_eq!(harness.take(), [Command::SetSends(Sends::Auto)]);
}

#[test]
fn a_request_is_put_once_and_can_be_answered_later() {
    let harness = Harness::new(with(member(Some(Sends::Ask), &["1", "2"])));
    harness.apply(with(member(Some(Sends::Ask), &["1", "2"])));
    let state = state(&harness);
    assert_eq!(state.get_confirm_title(), "Admin meminta gambar");
    let words = "Admin meminta 8 gambar dari 2 chapter.";
    assert!(state.get_confirm_body().starts_with(words));
    actions(&harness).invoke_confirm_closed(false);
    harness.take();
    state.set_confirm_title("".into());
    harness.apply(with(member(Some(Sends::Ask), &["1", "2"])));
    assert_eq!(state.get_confirm_title(), "", "not again in this run");
    assert_eq!(state.get_network_request(), words);

    actions(&harness).invoke_answer_request();
    actions(&harness).invoke_confirmed();
    let ids = vec!["1".to_string(), "2".to_string()];
    assert_eq!(harness.take(), [Command::AnswerRequests(ids, true)]);
    harness.apply(with(member(Some(Sends::Ask), &["3"])));
    actions(&harness).invoke_confirm_closed(true);
    let sent = harness.take();
    assert_eq!(sent, [Command::AnswerRequests(vec!["3".into()], false)]);
}

#[test]
fn titles_nobody_holds_can_be_saved_from_the_panel() {
    let harness = Harness::new(with(unanswered()));
    harness.controller.shortcut(1);
    actions(&harness).invoke_confirm_closed(false);
    harness.take();
    assert!(state(&harness).get_network_shown() && state(&harness).get_network_can_save());
    actions(&harness).invoke_save_uncopied();
    assert_eq!(
        harness.take(),
        [Command::StartBackup(vec![MangaKey {
            site: KOMIKDEX,
            id: "a".into(),
        }])]
    );

    let mut without = unanswered();
    without.network = None;
    harness.apply(with(without));
    assert!(!state(&harness).get_network_shown(), "an old website");
}

#[test]
fn missing_images_are_checked_for_the_listed_and_put_back() {
    let harness = Harness::new(with(library()));
    let state = harness.controller.window().global::<State>();
    let actions = harness.controller.window().global::<Actions>();
    // A website without the routes shows nothing of it.
    assert!(!state.get_repair_shown());

    let mut library = library();
    library.repair = Some(RepairState::default());
    harness.apply(with(library.clone()));
    assert!(state.get_repair_shown() && state.get_repair_check_ready());
    assert_eq!(state.get_repair_result(), "");
    assert!(!state.get_repair_ready());
    harness.take();
    actions.invoke_check_missing();
    assert_eq!(harness.take(), [Command::CheckMissing(vec!["a".into()])]);

    library.repair = Some(RepairState {
        checked: true,
        chapters: 3,
        images: 12,
        usable: 10,
    });
    harness.apply(with(library.clone()));
    assert_eq!(
        state.get_repair_result(),
        "3 chapter kehilangan 12 gambar. 2 tidak ada di cadangan."
    );
    assert!(state.get_repair_ready());
    actions.invoke_repair_missing();
    assert_eq!(harness.take(), [Command::RepairMissing]);

    library.job = Some(job(LibraryJobKind::Check, LibraryJobState::Running));
    harness.apply(with(library));
    assert!(!state.get_repair_check_ready() && !state.get_repair_ready());
    let panel = state.get_backup_job();
    assert!(panel.shown && !panel.can_retry);
    assert_eq!(panel.title, "Memeriksa 2 dari 2 chapter");
}
