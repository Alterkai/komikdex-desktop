use komikdex_core::engine::{
    Library, LibraryFailure, LibraryJob, LibraryJobKind, LibraryJobState, LibraryManga,
    OptimizedChapter,
};

use super::*;

fn manga(id: &str, chapters: usize, backed_up: usize, heavy_pages: usize) -> LibraryManga {
    LibraryManga {
        id: id.into(),
        title: format!("Judul {id}"),
        chapters,
        pages: chapters * 20,
        backed_up,
        heavy_pages,
    }
}

fn library(mangas: Vec<LibraryManga>) -> Library {
    Library {
        loaded: true,
        mangas,
        ..Default::default()
    }
}

fn keys(rows: &[MangaRow]) -> Vec<&str> {
    rows.iter().map(|row| row.key.as_str()).collect()
}

#[test]
fn incomplete_mangas_come_first_with_their_state_in_words() {
    let lib = library(vec![
        manga("a", 10, 10, 0),
        manga("b", 5, 2, 0),
        manga("c", 4, 0, 0),
    ]);
    let view = backup(&lib, &Choices::default());
    assert_eq!(keys(&view.rows), ["b", "c", "a"]);
    let notes: Vec<_> = view.rows.iter().map(|row| row.note.as_str()).collect();
    assert_eq!(
        notes,
        ["3 chapter belum tersimpan", "Belum tersimpan", "Lengkap"]
    );
    assert!(view.rows.iter().all(|row| row.ticked));
    assert_eq!(view.summary, "12 dari 19 chapter sudah tersimpan");
    assert_eq!(view.button, "Simpan 7 chapter");
    assert_eq!(view.start, ["b", "c"]);
    assert!(view.all && !view.searchable);
}

#[test]
fn unticked_mangas_are_not_saved() {
    let lib = library(vec![manga("a", 10, 0, 0), manga("b", 5, 2, 0)]);
    let mut choices = Choices::default();
    choices.toggle(1, "a");
    let view = backup(&lib, &choices);
    assert_eq!(view.button, "Simpan 3 chapter");
    assert_eq!(view.start, ["b"]);
    assert!(!view.all);

    choices.toggle(1, "b");
    let view = backup(&lib, &choices);
    assert_eq!((view.button.as_str(), view.start.len()), ("Simpan", 0));
    assert_eq!(view.hint, "Centang dulu manga yang mau disimpan.");
}

#[test]
fn a_complete_backup_has_nothing_to_do() {
    let view = backup(&library(vec![manga("a", 3, 3, 0)]), &Choices::default());
    assert_eq!(view.button, "Semua sudah tersimpan");
    assert!(view.start.is_empty());

    let view = backup(&library(Vec::new()), &Choices::default());
    assert_eq!(view.empty, "Belum ada chapter di situs.");
}

#[test]
fn a_long_list_can_be_searched_and_ticking_all_applies_to_what_shows() {
    let lib = library((0..13).map(|n| manga(&n.to_string(), 1, 0, 0)).collect());
    let mut choices = Choices::default();
    assert!(backup(&lib, &choices).searchable);

    choices.search[0] = " judul 1".into();
    let view = backup(&lib, &choices);
    assert_eq!(keys(&view.rows), ["1", "10", "11", "12"]);
    choices.toggle_all(1, &view.rows);
    let view = backup(&lib, &choices);
    assert!(view.rows.iter().all(|row| !row.ticked));
    // What the search hides stays ticked.
    assert_eq!(view.button, "Simpan 9 chapter");
    choices.toggle_all(1, &view.rows);
    assert!(backup(&lib, &choices).all);

    choices.search[0] = "zzz".into();
    let view = backup(&lib, &choices);
    assert_eq!(view.empty, "Tidak ketemu. Coba kata lain.");
    assert!(view.searchable && !view.all);
}

#[test]
fn heavy_mangas_are_listed_most_first_and_none_is_ticked() {
    let lib = library(vec![
        manga("a", 1, 0, 30),
        manga("b", 1, 0, 0),
        manga("c", 1, 0, 812),
    ]);
    let mut choices = Choices::default();
    let view = slim(&lib, &choices);
    assert_eq!(keys(&view.rows), ["c", "a"]);
    assert_eq!(view.rows[0].note, "812 gambar JPG/PNG");
    assert_eq!(
        view.light,
        "1 manga lain tidak punya gambar yang perlu dioptimalkan"
    );
    assert_eq!(view.button, "Optimalkan gambar");
    assert!(view.start.is_empty() && !view.all);

    choices.toggle(2, "c");
    let view = slim(&lib, &choices);
    assert_eq!(view.button, "Optimalkan 812 gambar");
    assert_eq!((view.images, view.start), (812, vec!["c".to_string()]));

    let view = slim(&library(vec![manga("b", 1, 0, 0)]), &choices);
    assert_eq!(
        view.empty,
        "Semua gambar sudah WebP atau sudah pernah dicoba."
    );
    assert_eq!(view.light, "");
}

fn job(kind: LibraryJobKind, state: LibraryJobState) -> LibraryJob {
    LibraryJob {
        kind,
        state,
        chapters_done: 4,
        chapters_total: 14,
        current: "Judul A chapter 12".into(),
        pages_done: 171,
        pages_total: 532,
        bytes: 1_288_490_189,
        failures: Vec::new(),
    }
}

#[test]
fn a_running_job_says_where_it_is() {
    let running = job(LibraryJobKind::Backup, LibraryJobState::Running);
    let view = job_view(&running, false, false);
    assert!(view.shown && view.running);
    assert_eq!(view.title, "Menyimpan 5 dari 14 chapter");
    assert_eq!(view.current, "Judul A chapter 12");
    assert_eq!(view.amount, "171 dari 532 halaman, 1,2 GB disalin");
    assert!((view.progress - 171.0 / 532.0).abs() < 1e-6);
    assert_eq!(view.waiting, "");

    let waiting = job(
        LibraryJobKind::Optimize,
        LibraryJobState::Waiting("Menunggu unggahan selesai".into()),
    );
    let view = job_view(&waiting, false, false);
    assert!(view.running);
    assert_eq!(view.title, "Mengoptimalkan 5 dari 14 chapter");
    assert_eq!(view.amount, "171 dari 532 halaman, hemat 1,2 GB");
    assert_eq!(view.waiting, "Menunggu unggahan selesai");
}

#[test]
fn a_finished_job_counts_successes_and_keeps_the_failures_folded() {
    let mut done = job(LibraryJobKind::Backup, LibraryJobState::Finished);
    done.chapters_done = 14;
    done.failures = vec![LibraryFailure {
        chapter: "Judul A chapter 3".into(),
        message: "Halaman tidak bisa diunduh.".into(),
    }];
    let view = job_view(&done, false, true);
    assert_eq!(view.title, "Selesai. 13 chapter tersimpan.");
    assert!(!view.running && view.can_retry && !view.expanded);
    // Pages were missing, but nothing is left to do.
    assert_eq!(view.progress, 1.0);
    assert_eq!(view.amount, "1,2 GB disalin");
    done.kind = LibraryJobKind::Optimize;
    assert_eq!(job_view(&done, false, true).amount, "Hemat 1,2 GB");
    assert_eq!(view.failed, "1 chapter gagal");
    assert_eq!(view.current, "");
    assert_eq!(
        job_view(&done, true, true).failures,
        "Judul A chapter 3: Halaman tidak bisa diunduh."
    );

    let mut stopped = job(LibraryJobKind::Optimize, LibraryJobState::Stopped);
    stopped.bytes = 0;
    let view = job_view(&stopped, false, true);
    assert_eq!(view.title, "Dihentikan. 4 chapter dioptimalkan.");
    assert_eq!(view.amount, "");
    assert!(!view.can_retry);
}

#[test]
fn old_pages_can_be_put_back_until_the_date() {
    let chapter = |until: u64, restoring| OptimizedChapter {
        id: "judul-12".into(),
        manga: "Judul".into(),
        number: "12".into(),
        pages: 38,
        saved: 12 * 1024 * 1024,
        restorable_until: until,
        restoring,
    };
    // 2027-01-21 12:00 UTC.
    let until = 1_800_532_800;
    let rows = recent(
        &[
            chapter(until, false),
            chapter(until, true),
            chapter(5, false),
        ],
        1_000,
    );
    assert_eq!(rows[0].heading, "Judul");
    assert_eq!(rows[0].sub, "Chapter 12, hemat 12,0 MB");
    assert_eq!(rows[0].note, "Bisa dikembalikan sampai 21 Januari");
    assert!(rows[0].can_restore);
    assert_eq!(rows[1].note, "Mengembalikan…");
    assert!(!rows[1].can_restore);
    assert_eq!(rows[2].note, "Sudah tidak bisa dikembalikan");
    assert!(!rows[2].can_restore);
}

#[test]
fn dates_are_said_with_indonesian_months() {
    assert_eq!(date_words(0), "1 Januari");
    assert_eq!(date_words(951_782_400), "29 Februari");
    assert_eq!(date_words(1_798_761_599), "31 Desember");
}

#[test]
fn long_paths_lose_their_middle() {
    assert_eq!(middle("C:\\a\\b", 10), "C:\\a\\b");
    assert_eq!(middle("abcdefghijklmnop", 9), "abcd…mnop");
    assert_eq!(middle("éééééééééééé", 5), "éé…éé");
}

#[test]
fn the_page_waits_for_the_first_answer_only() {
    let mut lib = Library::default();
    assert_eq!(page_state(&lib), LibraryState::Loading);
    lib.error = Some("Situs tidak bisa dihubungi.".into());
    assert_eq!(page_state(&lib), LibraryState::Failed);
    lib.busy = true;
    assert_eq!(page_state(&lib), LibraryState::Loading);
    lib.loaded = true;
    assert_eq!(page_state(&lib), LibraryState::Ready);
}

#[test]
fn leaving_asks_about_uploads_and_jobs_together() {
    let mut lib = Library::default();
    assert_eq!(at_work(&lib), None);
    lib.job = Some(job(LibraryJobKind::Backup, LibraryJobState::Finished));
    assert_eq!(at_work(&lib), None);
    lib.job = Some(job(
        LibraryJobKind::Backup,
        LibraryJobState::Waiting(String::new()),
    ));
    assert_eq!(at_work(&lib), Some("cadangan yang sedang disimpan"));
    lib.job = Some(job(LibraryJobKind::Optimize, LibraryJobState::Running));
    assert_eq!(at_work(&lib), Some("gambar yang sedang dioptimalkan"));
    lib.job = None;
    lib.optimized = vec![OptimizedChapter {
        id: "a".into(),
        manga: "A".into(),
        number: "1".into(),
        pages: 1,
        saved: 1,
        restorable_until: 1,
        restoring: true,
    }];
    assert_eq!(at_work(&lib), Some("gambar lama yang sedang dikembalikan"));

    assert_eq!(close_question(false, None), None);
    assert_eq!(
        close_question(true, None).unwrap(),
        "Masih ada yang diunggah. Kalau ditutup sekarang, unggahannya dilanjutkan lain kali kamu membuka aplikasi."
    );
    assert_eq!(
        close_question(false, Some("cadangan yang sedang disimpan")).unwrap(),
        "Masih ada cadangan yang sedang disimpan. Kalau ditutup sekarang, pekerjaan itu berhenti. Yang sudah selesai tetap aman."
    );
    assert_eq!(
        close_question(true, Some("cadangan yang sedang disimpan")).unwrap(),
        "Masih ada yang diunggah dan cadangan yang sedang disimpan. Kalau ditutup sekarang, unggahannya dilanjutkan lain kali, tetapi pekerjaan lainnya berhenti."
    );
}

#[test]
fn presets_say_what_they_would_save() {
    assert_eq!(preset_of(&OptimizeSettings::default()), Some(1));
    assert_eq!(
        settings_words(&PRESETS[2].1),
        "Kualitas: WebP kualitas 90, lebar asli, ganti kalau hemat minimal 25%"
    );
    let mut library = Library {
        mangas: vec![manga("a", 3, 0, 60)],
        ..Default::default()
    };
    assert_eq!(estimate_words(&library), "");
    library.estimate = Estimate {
        mangas: vec!["a".into()],
        heavy_pages: 60,
        busy: true,
        ..Default::default()
    };
    assert_eq!(
        estimate_words(&library),
        "Menghitung perkiraan untuk Judul a (60 gambar)."
    );
    assert_eq!(preset_rows(&library.estimate)[0].gain, "Menghitung…");
    library.estimate = Estimate {
        busy: false,
        sampled: 6,
        before: 100 << 20,
        after: vec![20 << 20, 45 << 20, 100 << 20],
        ..library.estimate
    };
    let gains: Vec<_> = preset_rows(&library.estimate)
        .into_iter()
        .map(|row| row.gain.to_string())
        .collect();
    assert_eq!(
        gains,
        [
            "Hemat sekitar 80%, 100,0 MB jadi 20,0 MB",
            "Hemat sekitar 55%, 100,0 MB jadi 45,0 MB",
            "Hampir tidak hemat"
        ]
    );
    assert!(estimate_words(&library).ends_with("dihitung dari 6 halaman contoh."));
}
