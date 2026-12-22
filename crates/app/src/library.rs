//! The backup page and the smaller-images page: from the engine's [`Library`]
//! to rows and words. Pure, like [`crate::view`].

use std::collections::HashSet;

use komikdex_core::engine::{
    Library, LibraryJob, LibraryJobKind, LibraryJobState, LibraryManga, OptimizedChapter,
};

use crate::view::size_words;
use crate::{JobView, LibraryState, MangaRow, RecentRow};

pub const BACKUP: i32 = 1;
pub const SLIM: i32 = 2;

/// A list longer than this gets a search field.
const SEARCHABLE: usize = 12;

/// What was chosen on the two pages, kept while the app runs.
#[derive(Default)]
pub struct Choices {
    /// Backup starts with every manga ticked.
    unticked: HashSet<String>,
    /// Making images smaller starts with none ticked.
    ticked: HashSet<String>,
    /// Backup, then smaller images.
    pub search: [String; 2],
    pub failures_open: [bool; 2],
    /// The mangas of the last job of each page, for trying again.
    pub last: [Vec<String>; 2],
    /// Making images smaller was confirmed once.
    pub confirmed: bool,
}

pub fn index(page: i32) -> usize {
    usize::from(page == SLIM)
}

impl Choices {
    fn is_ticked(&self, page: i32, id: &str) -> bool {
        if page == BACKUP {
            !self.unticked.contains(id)
        } else {
            self.ticked.contains(id)
        }
    }

    fn set(&mut self, page: i32, id: &str, ticked: bool) {
        let (set, member) = if page == BACKUP {
            (&mut self.unticked, !ticked)
        } else {
            (&mut self.ticked, ticked)
        };
        if member {
            set.insert(id.to_string());
        } else {
            set.remove(id);
        }
    }

    pub fn toggle(&mut self, page: i32, id: &str) {
        let ticked = self.is_ticked(page, id);
        self.set(page, id, !ticked);
    }

    /// Ticks every row that shows, or unticks them when all already are.
    pub fn toggle_all(&mut self, page: i32, rows: &[MangaRow]) {
        let tick = !rows.iter().all(|row| row.ticked);
        for row in rows {
            self.set(page, &row.key, tick);
        }
    }

    fn shown(&self, page: i32, manga: &LibraryManga) -> bool {
        let typed = self.search[index(page)].trim().to_lowercase();
        manga.title.to_lowercase().contains(&typed)
    }
}

/// The list and the main button of one page.
#[derive(Default)]
pub struct PageView {
    pub rows: Vec<MangaRow>,
    pub searchable: bool,
    /// Every row that shows is ticked.
    pub all: bool,
    /// Shown instead of rows; empty while there are some.
    pub empty: &'static str,
    pub button: String,
    pub hint: &'static str,
    /// Backup: "120 dari 134 chapter sudah tersimpan".
    pub summary: String,
    /// Smaller images: "56 manga sudah ringan".
    pub light: String,
    /// What the main button starts.
    pub start: Vec<String>,
    /// Images behind the main button.
    pub images: usize,
}

fn missing(manga: &LibraryManga) -> usize {
    manga.chapters.saturating_sub(manga.backed_up)
}

fn fill_rows(
    view: &mut PageView,
    page: i32,
    mangas: &[&LibraryManga],
    choices: &Choices,
    note: impl Fn(&LibraryManga) -> String,
) {
    view.searchable = mangas.len() > SEARCHABLE;
    view.rows = mangas
        .iter()
        .filter(|manga| !view.searchable || choices.shown(page, manga))
        .map(|manga| MangaRow {
            key: manga.id.as_str().into(),
            title: manga.title.as_str().into(),
            note: note(manga).into(),
            done: page == BACKUP && missing(manga) == 0,
            ticked: choices.is_ticked(page, &manga.id),
        })
        .collect();
    view.all = !view.rows.is_empty() && view.rows.iter().all(|row| row.ticked);
    if view.rows.is_empty() && !mangas.is_empty() {
        view.empty = "Tidak ketemu. Coba kata lain.";
    }
}

pub fn backup(library: &Library, choices: &Choices) -> PageView {
    let mut view = PageView::default();
    // Incomplete ones first; the titles are already in order.
    let mut mangas: Vec<&LibraryManga> = library.mangas.iter().collect();
    mangas.sort_by_key(|manga| missing(manga) == 0);
    fill_rows(&mut view, BACKUP, &mangas, choices, |manga| {
        match missing(manga) {
            0 => "Lengkap".to_string(),
            n if n == manga.chapters => "Belum tersimpan".to_string(),
            n => format!("{n} chapter belum tersimpan"),
        }
    });

    let total: usize = mangas.iter().map(|manga| manga.chapters).sum();
    let left: usize = mangas.iter().map(|manga| missing(manga)).sum();
    if total == 0 {
        view.empty = "Belum ada chapter di situs.";
        view.button = "Simpan".into();
        return view;
    }
    view.summary = format!("{} dari {total} chapter sudah tersimpan", total - left);
    let wanted: Vec<&&LibraryManga> = mangas
        .iter()
        .filter(|m| missing(m) > 0 && choices.is_ticked(BACKUP, &m.id))
        .collect();
    let count: usize = wanted.iter().map(|manga| missing(manga)).sum();
    view.start = wanted.iter().map(|manga| manga.id.clone()).collect();
    view.button = if left == 0 {
        "Semua sudah tersimpan".into()
    } else if count == 0 {
        view.hint = "Centang dulu manga yang mau disimpan.";
        "Simpan".into()
    } else {
        format!("Simpan {count} chapter")
    };
    view
}

pub fn slim(library: &Library, choices: &Choices) -> PageView {
    let mut view = PageView::default();
    let mut mangas: Vec<&LibraryManga> = library
        .mangas
        .iter()
        .filter(|manga| manga.heavy_pages > 0)
        .collect();
    mangas.sort_by_key(|manga| std::cmp::Reverse(manga.heavy_pages));
    fill_rows(&mut view, SLIM, &mangas, choices, |manga| {
        format!("{} gambar bisa diperkecil", manga.heavy_pages)
    });

    view.button = "Perkecil gambar".into();
    if mangas.is_empty() {
        view.empty = if library.mangas.is_empty() {
            "Belum ada chapter di situs."
        } else {
            "Semua gambar sudah ringan."
        };
        return view;
    }
    let light = library.mangas.len() - mangas.len();
    if light > 0 {
        view.light = format!("{light} manga sudah ringan");
    }
    for manga in &mangas {
        if choices.is_ticked(SLIM, &manga.id) {
            view.images += manga.heavy_pages;
            view.start.push(manga.id.clone());
        }
    }
    if view.images > 0 {
        view.button = format!("Perkecil {} gambar", view.images);
    } else {
        view.hint = "Centang dulu manga yang mau diperkecil.";
    }
    view
}

pub fn running(job: &LibraryJob) -> bool {
    matches!(
        job.state,
        LibraryJobState::Running | LibraryJobState::Waiting(_)
    )
}

/// How much of a job is done. Pages that could not be had are never counted,
/// so finished chapters say more when they are ahead.
pub fn progress(job: &LibraryJob) -> f32 {
    let share = |done: usize, total: usize| done as f32 / total.max(1) as f32;
    // The last page may still be waiting for the others of its chapter.
    let pages = share(job.pages_done, job.pages_total);
    pages.min(1.0).max(share(
        job.chapters_done.min(job.chapters_total),
        job.chapters_total,
    ))
}

pub fn job_view(job: &LibraryJob, expanded: bool, can_retry: bool) -> JobView {
    let (doing, done_word) = match job.kind {
        LibraryJobKind::Backup => ("Menyimpan", "tersimpan"),
        LibraryJobKind::Optimize => ("Memperkecil", "diperkecil"),
    };
    let running = running(job);
    // Right whether or not the engine counts failed chapters as done.
    let succeeded = job
        .chapters_done
        .min(job.chapters_total.saturating_sub(job.failures.len()));
    let title = match job.state {
        LibraryJobState::Running | LibraryJobState::Waiting(_) => format!(
            "{doing} {} dari {} chapter",
            (job.chapters_done + 1).min(job.chapters_total),
            job.chapters_total
        ),
        LibraryJobState::Finished => format!("Selesai. {succeeded} chapter {done_word}."),
        LibraryJobState::Stopped => format!("Dihentikan. {succeeded} chapter {done_word}."),
    };
    let current = if running { &*job.current } else { "" };
    let waiting = match &job.state {
        LibraryJobState::Waiting(what) if what.is_empty() => "Menunggu sebentar",
        LibraryJobState::Waiting(what) => what,
        _ => "",
    };
    let mut amount = Vec::new();
    if running && job.pages_total > 0 {
        amount.push(format!(
            "{} dari {} halaman",
            job.pages_done, job.pages_total
        ));
    }
    if job.bytes > 0 {
        let size = size_words(job.bytes);
        amount.push(match job.kind {
            LibraryJobKind::Backup => format!("Sudah disalin {size}"),
            LibraryJobKind::Optimize => format!("Sudah menghemat {size}"),
        });
    }
    let failed = match job.failures.len() {
        0 => String::new(),
        n => format!("{n} chapter gagal"),
    };
    let failures = if expanded {
        let lines: Vec<String> = job
            .failures
            .iter()
            .map(|failure| format!("{}: {}", failure.chapter, failure.message))
            .collect();
        lines.join("\n")
    } else {
        String::new()
    };
    JobView {
        shown: true,
        running,
        title: title.into(),
        current: current.into(),
        waiting: waiting.into(),
        amount: amount.join(" · ").into(),
        progress: progress(job),
        can_retry: can_retry && !running && !job.failures.is_empty(),
        expanded: expanded && !job.failures.is_empty(),
        failed: failed.into(),
        failures: failures.into(),
    }
}

/// The day of a Unix time, such as "21 Januari". The date is that of UTC, which
/// east of Greenwich is never later than the local one, so it promises no more
/// than there is.
pub fn date_words(seconds: u64) -> String {
    const MONTHS: [&str; 12] = [
        "Januari",
        "Februari",
        "Maret",
        "April",
        "Mei",
        "Juni",
        "Juli",
        "Agustus",
        "September",
        "Oktober",
        "November",
        "Desember",
    ];
    // Howard Hinnant's civil-from-days, with years that start in March.
    let days = seconds / 86_400 + 719_468;
    let of_era = days % 146_097;
    let year = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year + year / 4 - year / 100);
    let shifted = (5 * of_year + 2) / 153;
    let day = of_year - (153 * shifted + 2) / 5 + 1;
    let month = (shifted + 2) % 12;
    format!("{day} {}", MONTHS[month as usize])
}

/// `now` is in Unix seconds.
pub fn recent(chapters: &[OptimizedChapter], now: u64) -> Vec<RecentRow> {
    chapters
        .iter()
        .map(|chapter| {
            let expired = chapter.restorable_until < now;
            let note = if chapter.restoring {
                "Mengembalikan…".to_string()
            } else if expired {
                "Sudah tidak bisa dikembalikan".to_string()
            } else {
                format!(
                    "Bisa dikembalikan sampai {}",
                    date_words(chapter.restorable_until)
                )
            };
            RecentRow {
                key: chapter.id.as_str().into(),
                heading: format!("{} · Chapter {}", chapter.manga, chapter.number).into(),
                sub: format!(
                    "{} halaman · hemat {}",
                    chapter.pages,
                    size_words(chapter.saved)
                )
                .into(),
                note: note.into(),
                can_restore: !chapter.restoring && !expired,
            }
        })
        .collect()
}

pub fn page_state(library: &Library) -> LibraryState {
    if library.loaded {
        LibraryState::Ready
    } else if library.error.is_some() && !library.busy {
        LibraryState::Failed
    } else {
        LibraryState::Loading
    }
}

/// A path cut in the middle to at most `max` characters.
pub fn middle(text: &str, max: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max {
        return text.to_string();
    }
    let kept = max.saturating_sub(1);
    let head: String = chars[..kept.div_ceil(2)].iter().collect();
    let tail: String = chars[chars.len() - kept / 2..].iter().collect();
    format!("{head}…{tail}")
}

/// The library work that leaving would interrupt, in words.
pub fn at_work(library: &Library) -> Option<&'static str> {
    match &library.job {
        Some(job) if running(job) => Some(match job.kind {
            LibraryJobKind::Backup => "cadangan yang sedang disimpan",
            LibraryJobKind::Optimize => "gambar yang sedang diperkecil",
        }),
        _ if library.optimized.iter().any(|c| c.restoring) => {
            Some("gambar lama yang sedang dikembalikan")
        }
        _ => None,
    }
}

/// What to ask before the window closes; `None` when nothing is interrupted.
pub fn close_question(uploading: bool, job: Option<&str>) -> Option<String> {
    Some(match (uploading, job) {
        (false, None) => return None,
        (true, None) => "Masih ada yang diunggah. Kalau ditutup sekarang, unggahannya \
                         dilanjutkan lain kali kamu membuka aplikasi."
            .to_string(),
        (false, Some(job)) => format!(
            "Masih ada {job}. Kalau ditutup sekarang, pekerjaan itu berhenti. \
             Yang sudah selesai tetap aman."
        ),
        (true, Some(job)) => format!(
            "Masih ada yang diunggah dan {job}. Kalau ditutup sekarang, unggahannya \
             dilanjutkan lain kali, tetapi pekerjaan lainnya berhenti."
        ),
    })
}

#[cfg(test)]
mod tests;
