//! Turns an engine [`Snapshot`] into the rows and words the window shows.
//! Pure: everything the window remembers itself is passed in as [`Memory`].

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use komikdex_core::engine::{
    Account, ChapterId, Draft, MangaMatch, MangaRef, Outdated, Problem, Queued, QueuedState,
    Search, Snapshot, Update, UpdateState,
};

use komikdex_core::schedule::{Plan, Publish};

use crate::eta;
use crate::when::{self, Clock};
use crate::{DraftItem, MangaState, QueueItem, Tone};

/// What the window knows and the engine does not.
#[derive(Default)]
pub struct Memory {
    pub unticked: HashSet<ChapterId>,
    /// Failed chapters whose page list is open.
    pub expanded: HashSet<ChapterId>,
    /// The order the drafts were last shown in.
    pub order: Vec<ChapterId>,
    /// A draft field has the keyboard, so rows must not move under it.
    pub editing: bool,
    pub clock: Clock,
}

#[derive(Default)]
pub struct DraftList {
    pub rows: Vec<DraftItem>,
    /// What the main button uploads.
    pub start: Vec<ChapterId>,
    /// A chapter waits for a group and the account is in none.
    pub no_group: bool,
    pub check: usize,
    /// The chapters behind each group header row, by its key.
    pub groups: HashMap<String, Vec<ChapterId>>,
    /// Row to jump to for the first chapter that needs a look, and the row's key.
    pub first_problem: Option<(usize, String)>,
}

pub fn chapter_key(id: ChapterId) -> String {
    format!("c{id}")
}

pub fn parse_chapter_key(key: &str) -> Option<ChapterId> {
    key.strip_prefix('c')?.parse().ok()
}

pub fn series_name(draft: &Draft) -> &str {
    match draft.guessed_series.trim() {
        "" => "Tanpa nama",
        name => name,
    }
}

/// Series name and, once one is chosen, the manga.
type GroupKey = (String, Option<String>);

fn group_of(draft: &Draft) -> GroupKey {
    let manga = match &draft.manga {
        MangaMatch::Found(manga) => Some(manga.id.clone()),
        _ => None,
    };
    (series_name(draft).to_string(), manga)
}

/// The words for what blocks a chapter; empty when nothing does.
fn problem_words(draft: &Draft, groupless: bool) -> String {
    let searching = draft.manga == MangaMatch::Searching;
    let words: Vec<&str> = draft
        .problems
        .iter()
        .map(|problem| match problem {
            Problem::NoManga if searching => "Judul manga masih dicari",
            Problem::NoManga => "Manga belum dipilih",
            Problem::NoNumber => "Nomor chapter belum diisi",
            Problem::BadNumber => "Nomor chapter harus angka, misalnya 12 atau 12.5",
            Problem::NoGroup if groupless => "Akunmu belum tergabung di grup mana pun",
            Problem::NoGroup => "Grup belum dipilih",
            Problem::NoPages => "Tidak ada gambar di folder ini",
            Problem::Unreadable => "Folder tidak bisa dibaca",
            Problem::AlreadyExists => "Chapter ini sudah ada di situs",
            Problem::Repeated => "Nomor ini dobel dengan chapter lain",
            Problem::TimePassed => "Waktu terbitnya sudah lewat",
            Problem::TimeTooFar => "Waktu terbitnya lebih dari 90 hari lagi",
        })
        .collect();
    words.join(". ")
}

/// Something the person has to act on, not just wait for.
fn needs_a_look(draft: &Draft) -> bool {
    draft
        .problems
        .iter()
        .any(|&problem| problem != Problem::NoManga || draft.manga != MangaMatch::Searching)
}

fn can_start(draft: &Draft) -> bool {
    draft.problems.is_empty() && matches!(draft.manga, MangaMatch::Found(_))
}

pub(crate) fn number_value(number: &str) -> f64 {
    number.trim().replace(',', ".").parse().unwrap_or(f64::MAX)
}

pub(crate) fn size_words(bytes: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    let mb = bytes as f64 / MB;
    if mb >= 1024.0 {
        format!("{:.1} GB", mb / 1024.0).replace('.', ",")
    } else if mb >= 1.0 {
        format!("{mb:.1} MB").replace('.', ",")
    } else {
        format!("{} KB", bytes.div_ceil(1024))
    }
}

fn folder_name(folder: &Path) -> String {
    folder
        .file_name()
        .unwrap_or(folder.as_os_str())
        .to_string_lossy()
        .into_owned()
}

/// Order of the drafts: problems first, then by number. While a field is being
/// edited the previous order stays and new drafts go to the end.
fn ordered<'a>(drafts: &'a [Draft], memory: &mut Memory) -> Vec<&'a Draft> {
    let mut list: Vec<&Draft> = drafts.iter().collect();
    list.sort_by(|a, b| {
        (!needs_a_look(a), number_value(&a.number))
            .partial_cmp(&(!needs_a_look(b), number_value(&b.number)))
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.folder.cmp(&b.folder))
    });
    if memory.editing {
        let place: HashMap<ChapterId, usize> = memory
            .order
            .iter()
            .enumerate()
            .map(|(at, &id)| (id, at))
            .collect();
        list.sort_by_key(|draft| place.get(&draft.id).copied().unwrap_or(usize::MAX));
    }
    memory.order = list.iter().map(|draft| draft.id).collect();
    list
}

pub fn drafts(snapshot: &Snapshot, memory: &mut Memory) -> DraftList {
    let mut result = DraftList::default();
    let list = ordered(&snapshot.drafts, memory);
    let groupless = matches!(snapshot.account, Account::SignedIn { .. })
        && snapshot.groups_known
        && snapshot.groups.is_empty();
    result.no_group = groupless
        && snapshot
            .drafts
            .iter()
            .any(|d| d.problems.contains(&Problem::NoGroup));

    // Groups keep the order their first folder was added in.
    let mut groups: Vec<(GroupKey, Vec<&Draft>)> = Vec::new();
    let mut by_id: Vec<&Draft> = snapshot.drafts.iter().collect();
    by_id.sort_by_key(|draft| draft.id);
    for draft in by_id {
        let group = group_of(draft);
        if !groups.iter().any(|(known, _)| *known == group) {
            groups.push((group, Vec::new()));
        }
    }
    for draft in list {
        let group = group_of(draft);
        if let Some((_, members)) = groups.iter_mut().find(|(known, _)| *known == group) {
            members.push(draft);
        }
    }

    let mut problem_row = None;
    for ((series, manga_id), members) in groups {
        let header_key = format!("h{series}\u{1}{}", manga_id.unwrap_or_default());
        let (state, title) = match &members[0].manga {
            // The series name already says it.
            MangaMatch::Found(manga)
                if manga.title.trim().to_lowercase() == series.to_lowercase() =>
            {
                (MangaState::Found, String::new())
            }
            MangaMatch::Found(manga) => (MangaState::Found, manga.title.clone()),
            _ if members.iter().any(|d| d.manga == MangaMatch::Searching) => {
                (MangaState::Searching, String::new())
            }
            _ => (MangaState::Choose, String::new()),
        };
        let header_row = result.rows.len();
        let (group, group_unset) = series_group(snapshot, &members);
        result.rows.push(DraftItem {
            group: group.into(),
            group_unset,
            key: header_key.as_str().into(),
            header: true,
            series: series.into(),
            count: format!("{} chapter", members.len()).into(),
            manga: title.into(),
            manga_state: state,
            time: match members[0].plan {
                Plan::Now => "Sekarang",
                Plan::Draft => "Draf",
                Plan::Schedule(_) => "Terjadwal",
            }
            .into(),
            scheduled: members[0].plan != Plan::Now,
            ..Default::default()
        });
        result
            .groups
            .insert(header_key.clone(), members.iter().map(|d| d.id).collect());

        for draft in members {
            let ticked = !memory.unticked.contains(&draft.id);
            if ticked && can_start(draft) {
                result.start.push(draft.id);
            }
            if needs_a_look(draft) {
                result.check += 1;
                if problem_row.is_none() {
                    // A missing manga is fixed on the group header.
                    let only_manga = draft.problems == [Problem::NoManga];
                    problem_row = Some(if only_manga {
                        (header_row, header_key.clone())
                    } else {
                        (result.rows.len(), chapter_key(draft.id))
                    });
                }
            }
            result.rows.push(DraftItem {
                key: chapter_key(draft.id).into(),
                header: false,
                number: draft.number.as_str().into(),
                title: draft.title.as_str().into(),
                ticked: ticked && can_start(draft),
                can_tick: can_start(draft),
                folder: folder_name(&draft.folder).into(),
                meta: format!("{} hlm, {}", draft.pages, size_words(draft.bytes)).into(),
                problem: problem_words(draft, groupless).into(),
                bad_number: draft.problems.iter().any(|p| {
                    matches!(
                        p,
                        Problem::NoNumber
                            | Problem::BadNumber
                            | Problem::Repeated
                            | Problem::AlreadyExists
                    )
                }),
                warning: draft.warnings.join(". ").into(),
                time: match draft.publish {
                    Some(Publish::At(at)) => when::words(at, memory.clock.zone),
                    _ => "Atur waktu".into(),
                }
                .into(),
                scheduled: matches!(draft.plan, Plan::Schedule(_)),
                own_time: draft.own_time,
                bad_time: draft
                    .problems
                    .iter()
                    .any(|p| matches!(p, Problem::TimePassed | Problem::TimeTooFar)),
                ..Default::default()
            });
        }
    }
    result.first_problem = problem_row;
    result
}

/// What the header says about the group, and whether it still needs choosing.
fn series_group(snapshot: &Snapshot, members: &[&Draft]) -> (String, bool) {
    let mut groups = members.iter().map(|d| d.group);
    let first = groups.next().flatten();
    let same = groups.all(|group| group == first);
    let unset = members.iter().any(|d| d.group.is_none());
    let name = if same {
        first
            .and_then(|id| snapshot.groups.iter().find(|g| g.id == id))
            .map_or("Pilih grup", |g| g.name.as_str())
    } else {
        "Beragam"
    };
    (name.to_string(), unset)
}

fn fraction(done: usize, total: usize) -> f32 {
    if total == 0 {
        0.0
    } else {
        (done as f32 / total as f32).min(1.0)
    }
}

pub fn queue_item(chapter: &Queued, paused: bool, expanded: bool, clock: Clock) -> QueueItem {
    let mut sub = Vec::new();
    // First, as a narrow row cuts off the end.
    match chapter.publish {
        _ if chapter.state == QueuedState::Done => {}
        Publish::Now => {}
        Publish::Draft => sub.push("Jadi draf".to_string()),
        Publish::At(at) => sub.push(format!("Terbit {}", when::words(at, clock.zone))),
    }
    if !chapter.title.trim().is_empty() {
        sub.push(chapter.title.trim().to_string());
    }
    if !chapter.group.is_empty() {
        sub.push(chapter.group.clone());
    }
    sub.push(format!("{} halaman", chapter.pages));

    let mut item = QueueItem {
        key: chapter_key(chapter.id).into(),
        heading: format!("{} chapter {}", chapter.manga.title, chapter.number).into(),
        sub: sub.join(", ").into(),
        ..Default::default()
    };
    let (state, tone, progress) = match &chapter.state {
        QueuedState::Waiting if paused => ("Dijeda".into(), Tone::Neutral, None),
        QueuedState::Waiting => ("Menunggu giliran".into(), Tone::Neutral, None),
        QueuedState::Processing { done, total } => (
            format!("Menyiapkan gambar {done}/{total}"),
            Tone::Active,
            Some(fraction(*done, *total) / 2.0),
        ),
        QueuedState::Uploading { done, total } => (
            format!("Mengunggah {done}/{total}"),
            Tone::Active,
            Some(0.5 + fraction(*done, *total) / 2.0),
        ),
        QueuedState::Finishing => ("Menunggu situs".into(), Tone::Active, Some(1.0)),
        QueuedState::Done => {
            item.finished = true;
            item.on_site = unpublished(chapter, clock.now);
            if chapter.late {
                item.message = "Jadwalnya sudah lewat atau kurang dari 5 menit lagi waktu chapter ini selesai dikirim, jadi langsung ditayangkan.".into();
            }
            let state = match chapter.publish {
                Publish::Draft => "Tersimpan sebagai draf".into(),
                Publish::At(at) if item.on_site => {
                    format!("Terjadwal, {}", when::words(at, clock.zone))
                }
                _ => "Sudah tayang".to_string(),
            };
            (state, Tone::Good, None)
        }
        QueuedState::Failed {
            message,
            pages,
            can_retry,
        } => {
            item.message = message.as_str().into();
            item.on_site = chapter.exists;
            item.can_retry = *can_retry;
            item.has_pages = !pages.is_empty();
            item.expanded = expanded && item.has_pages;
            if item.expanded {
                let lines: Vec<String> = pages
                    .iter()
                    .map(|page| format!("{}: {}", page.file, page.reason))
                    .collect();
                item.pages = lines.join("\n").into();
            }
            ("Gagal".to_string(), Tone::Bad, None)
        }
    };
    item.state = state.into();
    item.tone = tone;
    item.show_progress = progress.is_some();
    item.progress = progress.unwrap_or_default();
    item
}

/// On the website, but nobody sees it yet.
fn unpublished(chapter: &Queued, now: i64) -> bool {
    chapter.state == QueuedState::Done
        && match chapter.publish {
            Publish::Now => false,
            Publish::Draft => true,
            Publish::At(at) => at > now,
        }
}

/// Unfinished chapters in upload order, then the finished ones.
pub fn queue(snapshot: &Snapshot, memory: &Memory) -> Vec<QueueItem> {
    let (done, unfinished): (Vec<&Queued>, Vec<&Queued>) = snapshot
        .queue
        .iter()
        .partition(|chapter| chapter.state == QueuedState::Done);
    unfinished
        .into_iter()
        .chain(done)
        .map(|chapter| {
            let mut item = queue_item(
                chapter,
                snapshot.paused,
                memory.expanded.contains(&chapter.id),
                memory.clock,
            );
            if snapshot.outdated.is_some() && chapter.state == QueuedState::Waiting {
                item.state = "Menunggu pembaruan".into();
            }
            item
        })
        .collect()
}

/// Pages done and pages left, counting preparing and sending separately.
pub fn work(queue: &[Queued]) -> (u64, u64) {
    let (mut done, mut left) = (0, 0);
    for chapter in queue {
        let total = 2 * chapter.pages as u64;
        let finished = match chapter.state {
            QueuedState::Waiting => 0,
            QueuedState::Processing { done, .. } => done as u64,
            QueuedState::Uploading { done, .. } => (chapter.pages + done) as u64,
            QueuedState::Finishing | QueuedState::Done => total,
            QueuedState::Failed { .. } => continue,
        }
        .min(total);
        done += finished;
        left += total - finished;
    }
    (done, left)
}

/// The one line above the queue.
pub fn overall(queue: &[Queued], paused: bool, remaining: Option<Duration>, now: i64) -> String {
    let failed = queue
        .iter()
        .filter(|c| matches!(c.state, QueuedState::Failed { .. }))
        .count();
    let done = queue
        .iter()
        .filter(|c| c.state == QueuedState::Done)
        .count();
    let unfinished = queue.len() - failed - done;
    let mut parts = Vec::new();
    if unfinished == 0 {
        if failed == 0 && done > 0 {
            let hidden = queue.iter().any(|c| unpublished(c, now));
            let words = match hidden {
                true => "Semua sudah diunggah",
                false => "Semua sudah tayang",
            };
            parts.push(words.to_string());
        }
    } else if paused {
        parts.push(format!("Dijeda, {unfinished} chapter belum diunggah"));
    } else {
        parts.push(format!(
            "Mengunggah {} dari {}",
            done + 1,
            queue.len() - failed
        ));
        if let Some(left) = remaining {
            parts.push(format!("sisa {}", eta::in_words(left)));
        }
    }
    if failed > 0 {
        parts.push(format!("{failed} chapter gagal"));
    }
    parts.join(", ")
}

/// The line above the queue while the app has to be updated first.
pub fn held(queue: &[Queued]) -> String {
    let count = |failed: bool| {
        let of = |c: &&Queued| match c.state {
            QueuedState::Failed { .. } => failed,
            QueuedState::Done => false,
            _ => !failed,
        };
        queue.iter().filter(of).count()
    };
    let mut parts = Vec::new();
    if count(false) > 0 {
        parts.push(format!(
            "Menunggu pembaruan, {} chapter belum diunggah",
            count(false)
        ));
    }
    if count(true) > 0 {
        parts.push(format!("{} chapter gagal", count(true)));
    }
    parts.join(", ")
}

/// What the banner says under its title.
pub fn outdated_detail(outdated: &Outdated) -> String {
    let installed = env!("CARGO_PKG_VERSION");
    let needed = match &outdated.min_version {
        Some(version) => format!(", yang dibutuhkan minimal {version}"),
        None => String::new(),
    };
    format!(
        "{} Versi terpasang {installed}{needed}.",
        komikdex_core::Error::Outdated { min_version: None }.message()
    )
}

/// What the update bar and the outdated banner say about a newer version.
#[derive(Debug, Default, PartialEq)]
pub struct UpdateView {
    pub text: String,
    /// The main button; empty when there is none.
    pub action: &'static str,
    /// Part done, while downloading.
    pub progress: Option<f32>,
    pub failed: bool,
    /// "Nanti" makes sense.
    pub can_wait: bool,
}

/// `after` is set when it installs by itself once the work is done.
pub fn update(update: &Update, after: bool) -> UpdateView {
    let version = &update.version;
    let mut view = UpdateView::default();
    match &update.state {
        UpdateState::Available => {
            view.text = format!("Versi {version} sudah ada");
            view.action = "Perbarui";
            view.can_wait = true;
        }
        UpdateState::Downloading { percent } => {
            view.text = format!("Mengunduh versi {version}… {percent}%");
            view.progress = Some(f32::from(*percent) / 100.0);
        }
        UpdateState::Ready => {
            (view.text, view.action) = if after {
                (
                    format!("Versi {version} dipasang setelah semuanya selesai"),
                    "Perbarui sekarang",
                )
            } else {
                (format!("Versi {version} siap dipasang"), "Perbarui")
            };
            view.can_wait = true;
        }
        UpdateState::Installing | UpdateState::Launched => {
            view.text = "Membuka pemasang…".into();
        }
        UpdateState::Failed(message) => {
            view.text = message.clone();
            view.action = "Coba lagi";
            view.failed = true;
            view.can_wait = true;
        }
    }
    view
}

/// Whether closing the window now would interrupt something.
pub fn running(snapshot: &Snapshot) -> bool {
    snapshot.queue.iter().any(|chapter| match chapter.state {
        QueuedState::Processing { .. } | QueuedState::Uploading { .. } | QueuedState::Finishing => {
            true
        }
        QueuedState::Waiting => !snapshot.paused && snapshot.outdated.is_none(),
        QueuedState::Done | QueuedState::Failed { .. } => false,
    })
}

pub fn uploads_left(snapshot: &Snapshot) -> usize {
    snapshot
        .queue
        .iter()
        .filter(|c| c.state != QueuedState::Done)
        .count()
}

#[derive(Debug, Default, PartialEq)]
pub struct SearchView {
    pub results: Vec<MangaRef>,
    pub caption: &'static str,
    /// Shown instead of results; empty when there is nothing to say.
    pub status: String,
    pub failed: bool,
}

/// `typed` is what the search field holds now; the engine may still be behind.
pub fn search(search: &Search, typed: &str, suggestions: &[MangaRef]) -> SearchView {
    let typed = typed.trim();
    let mut view = SearchView::default();
    if typed.is_empty() {
        if suggestions.is_empty() {
            view.status = "Ketik judul manga.".into();
        } else {
            view.caption = "Mungkin maksud kamu:";
            view.results = suggestions.to_vec();
        }
    } else if search.query != typed || search.busy {
        view.status = "Mencari…".into();
    } else if let Some(error) = &search.error {
        view.status = error.clone();
        view.failed = true;
    } else if search.results.is_empty() {
        view.status = "Tidak ketemu. Coba kata lain.".into();
    } else {
        view.results = search.results.clone();
    }
    view
}

#[cfg(test)]
mod tests;
