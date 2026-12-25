use komikdex_core::engine::{
    JobSteps, Library, LibraryFailure, LibraryJob, LibraryJobKind, LibraryJobState, LibraryManga,
    OptimizedChapter,
};

use super::*;

fn manga(id: &str, chapters: usize, backed_up: usize, heavy_pages: usize) -> LibraryManga {
    LibraryManga {
        site: KOMIKDEX,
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
    rows.iter()
        .map(|row| row.key.strip_prefix("0/").unwrap())
        .collect()
}

fn ids(view: &PageView) -> Vec<&str> {
    view.start.iter().map(|manga| manga.id.as_str()).collect()
}

#[test]
fn incomplete_mangas_come_first_with_their_state_in_words() {
    let lib = library(vec![
        manga("a", 10, 10, 0),
        manga("b", 5, 2, 0),
        manga("c", 4, 0, 0),
    ]);
    let view = backup(&lib, &Choices::default(), &[]);
    assert_eq!(keys(&view.rows), ["b", "c", "a"]);
    let notes: Vec<_> = view.rows.iter().map(|row| row.note.as_str()).collect();
    assert_eq!(
        notes,
        ["3 chapter belum tersimpan", "Belum tersimpan", "Lengkap"]
    );
    assert!(view.rows.iter().all(|row| row.ticked));
    assert_eq!(view.summary, "12 dari 19 chapter sudah tersimpan");
    assert_eq!(view.button, "Simpan 7 chapter");
    assert_eq!(ids(&view), ["b", "c"]);
    assert!(view.all && !view.searchable);
}

#[test]
fn unticked_mangas_are_not_saved() {
    let lib = library(vec![manga("a", 10, 0, 0), manga("b", 5, 2, 0)]);
    let mut choices = Choices::default();
    choices.toggle(1, "0/a");
    let view = backup(&lib, &choices, &[]);
    assert_eq!(view.button, "Simpan 3 chapter");
    assert_eq!(ids(&view), ["b"]);
    assert!(!view.all);

    choices.toggle(1, "0/b");
    let view = backup(&lib, &choices, &[]);
    assert_eq!((view.button.as_str(), view.start.len()), ("Simpan", 0));
    assert_eq!(view.hint, "Centang dulu manga yang mau disimpan.");
}

#[test]
fn a_complete_backup_has_nothing_to_do() {
    let view = backup(
        &library(vec![manga("a", 3, 3, 0)]),
        &Choices::default(),
        &[],
    );
    assert_eq!(view.button, "Semua sudah tersimpan");
    assert!(view.start.is_empty());

    let view = backup(&library(Vec::new()), &Choices::default(), &[]);
    assert_eq!(view.empty, "Belum ada chapter di situs.");
}

#[test]
fn a_long_list_can_be_searched_and_ticking_all_applies_to_what_shows() {
    let lib = library((0..13).map(|n| manga(&n.to_string(), 1, 0, 0)).collect());
    let mut choices = Choices::default();
    assert!(backup(&lib, &choices, &[]).searchable);

    choices.search[0] = " judul 1".into();
    let view = backup(&lib, &choices, &[]);
    assert_eq!(keys(&view.rows), ["1", "10", "11", "12"]);
    choices.toggle_all(1, &view.rows);
    let view = backup(&lib, &choices, &[]);
    assert!(view.rows.iter().all(|row| !row.ticked));
    // What the search hides stays ticked.
    assert_eq!(view.button, "Simpan 9 chapter");
    choices.toggle_all(1, &view.rows);
    assert!(backup(&lib, &choices, &[]).all);

    choices.search[0] = "zzz".into();
    let view = backup(&lib, &choices, &[]);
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
    assert_eq!(view.button, "Analisis gambar");
    assert!(view.start.is_empty() && !view.all);

    choices.toggle(2, "0/c");
    let view = slim(&lib, &choices);
    assert_eq!(view.button, "Analisis 812 gambar");
    assert_eq!((view.images, ids(&view)), (812, vec!["c"]));

    let view = slim(&library(vec![manga("b", 1, 0, 0)]), &choices);
    assert_eq!(
        view.empty,
        "Semua gambar sudah WebP atau sudah pernah dicoba."
    );
    assert_eq!(view.light, "");
}

fn job(kind: LibraryJobKind, state: LibraryJobState) -> LibraryJob {
    LibraryJob {
        sites: vec![KOMIKDEX],
        kind,
        state,
        chapters_done: 4,
        chapters_total: 14,
        current: "Judul A chapter 12".into(),
        pages_done: 171,
        pages_total: 532,
        bytes: 1_288_490_189,
        steps: JobSteps::default(),
        failures: Vec::new(),
    }
}

#[test]
fn a_running_job_says_where_it_is() {
    let running = job(LibraryJobKind::Backup, LibraryJobState::Running);
    let view = job_view(&running, false, false, None);
    assert!(view.shown && view.running);
    assert_eq!(view.title, "Menyimpan 5 dari 14 chapter");
    assert_eq!(view.current, "Judul A chapter 12");
    assert_eq!(
        view.amount,
        "171 dari 532 halaman (32%), 1,2 GB disalin, menghitung sisa waktu…"
    );
    assert!((view.progress - 171.0 / 532.0).abs() < 1e-6);
    assert_eq!(view.waiting, "");

    let waiting = job(
        LibraryJobKind::Optimize,
        LibraryJobState::Waiting("Menunggu unggahan selesai".into()),
    );
    let view = job_view(&waiting, false, false, None);
    assert!(view.running);
    assert_eq!(view.title, "Mengoptimalkan 5 dari 14 chapter");
    assert_eq!(view.amount, "171 dari 532 halaman (32%), hemat 1,2 GB");
    assert_eq!(view.waiting, "Menunggu unggahan selesai");
}

#[test]
fn a_finished_job_counts_successes_and_keeps_the_failures_folded() {
    let mut done = job(LibraryJobKind::Backup, LibraryJobState::Finished);
    done.chapters_done = 14;
    done.failures = vec![LibraryFailure {
        site: false,
        chapter: "Judul A chapter 3".into(),
        message: "Halaman tidak bisa diunduh.".into(),
    }];
    let view = job_view(&done, false, true, None);
    assert_eq!(view.title, "Selesai. 13 chapter tersimpan.");
    assert!(!view.running && view.can_retry && !view.expanded);
    // Pages were missing, but nothing is left to do.
    assert_eq!(view.progress, 1.0);
    assert_eq!(view.amount, "1,2 GB disalin");
    done.kind = LibraryJobKind::Optimize;
    assert_eq!(job_view(&done, false, true, None).amount, "Hemat 1,2 GB");
    assert_eq!(view.failed, "1 chapter gagal");
    assert_eq!(view.current, "");
    assert_eq!(
        job_view(&done, true, true, None).failures,
        "Judul A chapter 3: Halaman tidak bisa diunduh."
    );

    let mut stopped = job(LibraryJobKind::Optimize, LibraryJobState::Stopped);
    stopped.bytes = 0;
    let view = job_view(&stopped, false, true, None);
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

/// An analysis of 100 MB; `methods` are what is left in MB and the likeness.
fn analysed(methods: [(u64, u16); 3]) -> Estimate {
    Estimate {
        mangas: vec!["a".into()],
        heavy_pages: 60,
        sampled: 4,
        before: 100 << 20,
        after: methods.iter().map(|m| m.0 << 20).collect(),
        likeness: methods.iter().map(|m| m.1).collect(),
        ..Default::default()
    }
}

#[test]
fn a_method_is_recommended_by_what_was_measured() {
    let best = |methods| recommended(&analysed(methods));
    // The smallest one, as long as it still looks right.
    assert_eq!(best([(30, 965), (45, 985), (60, 992)]), Some(0));
    assert_eq!(best([(30, 890), (45, 985), (60, 992)]), Some(1));
    // Not for a few percent.
    assert_eq!(best([(30, 965), (34, 985), (60, 992)]), Some(1));
    assert_eq!(best([(30, 965), (34, 985), (35, 992)]), Some(2));
    // Only the one that takes detail away saves anything, or none does.
    assert_eq!(best([(60, 861), (100, 1000), (100, 1000)]), None);
    assert_eq!(best([(99, 1000), (100, 1000), (100, 1000)]), None);
    assert_eq!(recommended(&Estimate::default()), None);
}

#[test]
fn methods_say_what_they_would_do() {
    let mut estimate = analysed([(20, 890), (45, 985), (100, 1000)]);
    let rows = preset_rows(&estimate);
    let said: Vec<_> = rows
        .iter()
        .map(|r| (r.gain.as_str(), r.size.as_str(), r.note.as_str()))
        .collect();
    assert_eq!(
        said,
        [
            (
                "Hemat 80%",
                "100,0 MB jadi 20,0 MB",
                "Arsir dan garis halus berkurang"
            ),
            (
                "Hemat 55%",
                "100,0 MB jadi 45,0 MB",
                "Nyaris sama dengan aslinya"
            ),
            ("Hampir tidak hemat", "", "Paling dekat dengan aslinya"),
        ]
    );
    assert!(rows[1].recommended && !rows[0].recommended);
    assert_eq!(
        advice(&estimate),
        "Seimbang paling cocok: Agresif memang lebih kecil, tetapi detail halusnya \
         ikut hilang. Dihitung dari 4 halaman contoh."
    );
    assert!(advice(&analysed([(30, 965), (45, 985), (60, 992)])).starts_with("Agresif paling"));
    assert!(
        advice(&analysed([(30, 965), (34, 985), (60, 992)])).contains("hampir sekecil Agresif")
    );
    assert!(advice(&analysed([(60, 861), (100, 1000), (100, 1000)])).contains("Periksa contohnya"));
    assert!(advice(&analysed([(99, 1000), (100, 1000), (100, 1000)])).contains("sudah kecil"));

    estimate.busy = true;
    assert_eq!(preset_rows(&estimate)[0].gain, "Menghitung…");
    estimate.busy = false;
    estimate.error = Some("Tidak ada internet.".into());
    assert_eq!(advice(&estimate), "Analisisnya gagal. Tidak ada internet.");
}

#[test]
fn an_analysis_of_other_mangas_does_not_count() {
    let library = Library {
        mangas: vec![manga("a", 3, 0, 60), manga("b", 3, 0, 40)],
        estimate: analysed([(20, 890), (45, 985), (100, 1000)]),
        ..Default::default()
    };
    let (a, b) = ("a".to_string(), "b".to_string());
    assert!(!analysis(&library, std::slice::from_ref(&a)).busy);
    assert!(analysis(&library, &[a.clone(), b.clone()]).busy);
    assert_eq!(
        subject(&library, std::slice::from_ref(&a)),
        "Judul a, 60 gambar"
    );
    assert_eq!(subject(&library, &[a, b]), "2 manga, 100 gambar");
}

#[test]
fn mangas_of_two_sites_say_whose_they_are() {
    let mut lib = library(vec![manga("a", 3, 0, 10), manga("a", 5, 5, 0)]);
    (lib.mangas[1].site, lib.mangas[1].backed_up) = (1, 1);
    let blog = Site {
        id: 1,
        name: "Blogku".into(),
        ..Site::komikdex()
    };
    let mut sites = [Site::komikdex(), blog];
    let mut choices = Choices::default();
    let view = backup(&lib, &choices, &sites);
    assert_eq!(view.rows[0].note, "KomikDex · Belum tersimpan");
    assert_eq!(view.rows[1].note, "Blogku · 4 chapter belum tersimpan");
    choices.toggle(BACKUP, "0/a");
    assert_eq!(
        backup(&lib, &choices, &sites).start,
        [MangaKey {
            site: 1,
            id: "a".into()
        }]
    );
    sites[1].outdated = Some(Default::default());
    assert!(backup(&lib, &choices, &sites).start.is_empty());
    // Images are made smaller on KomikDex only.
    let view = slim(&lib, &choices);
    assert_eq!((view.rows.len(), view.light.as_str()), (1, ""));
}

#[test]
fn a_site_that_failed_is_not_counted_as_a_chapter() {
    let mut done = LibraryJob {
        sites: vec![0, 1],
        kind: LibraryJobKind::Backup,
        state: LibraryJobState::Finished,
        chapters_done: 2,
        chapters_total: 2,
        current: String::new(),
        pages_done: 0,
        pages_total: 0,
        bytes: 0,
        steps: JobSteps::default(),
        failures: vec![LibraryFailure {
            site: true,
            chapter: "Blogku".into(),
            message: "Gagal.".into(),
        }],
    };
    let view = job_view(&done, false, true, None);
    assert_eq!(view.title, "Selesai. 2 chapter tersimpan.");
    assert_eq!(view.failed, "1 situs gagal");
    done.failures.push(LibraryFailure {
        site: false,
        chapter: "A chapter 1".into(),
        message: "Gagal.".into(),
    });
    let view = job_view(&done, false, true, None);
    assert_eq!(view.title, "Selesai. 1 chapter tersimpan.");
    assert_eq!(view.failed, "1 chapter dan 1 situs gagal");
}

#[test]
fn a_job_says_what_it_is_at_and_for_how_long() {
    let mut now = job(LibraryJobKind::Optimize, LibraryJobState::Running);
    (now.pages_done, now.pages_total) = (100, 200);
    now.steps = JobSteps {
        fetching: 4,
        converting: 7,
        ready: 50,
        sending: 0,
    };
    let view = job_view(&now, false, false, Some(Duration::from_secs(720)));
    // Pages that only have to be sent count for four fifths.
    assert_eq!(
        view.amount,
        "100 dari 200 halaman (70%), hemat 1,2 GB, sisa sekitar 12 menit"
    );
    assert_eq!(view.steps, "Sekarang mengunduh 4, memperkecil 7 halaman");
    assert_eq!(work(&now), (700, 300));
    let view = job_view(&now, false, false, None);
    assert!(view.amount.ends_with("menghitung sisa waktu…"));
    now.state = LibraryJobState::Waiting("Menunggu unggahan selesai".into());
    let view = job_view(&now, false, false, None);
    assert!(view.steps.is_empty() && !view.amount.contains("sisa"));
}
