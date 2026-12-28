//! Turns an engine [`Snapshot`] into the rows and words the window shows.
//! Pure: everything the window remembers itself is passed in as [`Memory`].

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use komikdex_core::engine::{
    Account, ChapterId, Draft, DraftTarget, KOMIKDEX, Lookup, MangaMatch, MangaRef, Outdated,
    Problem, Queued, QueuedState, Search, Site, SiteId, Snapshot, Thumb, TitleInfo, Update,
    UpdateState,
};

use komikdex_core::schedule::{Plan, Publish};

use crate::eta;
use crate::when::{self, Clock};
use crate::{DraftItem, MangaState, QueueItem, SiteItem, Tone};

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
    /// The small pictures of drafts, kept as the window has them.
    pub thumbs: HashMap<ChapterId, (Thumb, slint::Image)>,
}

#[derive(Default)]
pub struct DraftList {
    pub rows: Vec<DraftItem>,
    /// What the main button uploads.
    pub start: Vec<ChapterId>,
    /// A chapter waits for a group and the account is in none.
    pub no_group: bool,
    pub check: usize,
    /// The chapters behind each header row and the site rows below it, by its key.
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

/// Below the header of a series, when there are several sites.
fn site_key(header: &str, site: SiteId) -> String {
    format!("{header}\u{2}{site}")
}

/// The site a row of the drafts is about; a header without rows for the sites is
/// about the only one.
pub fn site_of_key(key: &str) -> SiteId {
    let site = key.rsplit_once('\u{2}');
    site.and_then(|(_, id)| id.parse().ok()).unwrap_or(KOMIKDEX)
}

/// Series name and, once one is chosen, the manga on every site.
type GroupKey = (String, Vec<(SiteId, Option<String>)>);

fn group_of(draft: &Draft) -> GroupKey {
    let manga = |to: &DraftTarget| match &to.manga {
        MangaMatch::Found(manga) => Some(manga.id.clone()),
        _ => None,
    };
    let mangas = draft.targets.iter().map(|to| (to.site, manga(to)));
    (series_name(draft).to_string(), mangas.collect())
}

/// Left out, as another site still lacks the chapter.
fn is_skipped(draft: &Draft, to: &DraftTarget) -> bool {
    let there = |to: &DraftTarget| to.problems.contains(&Problem::AlreadyExists);
    there(to) && !draft.targets.iter().all(there)
}

/// The sites a draft has this problem on, and whether that is all it goes to.
fn sites_with(draft: &Draft, problem: Problem) -> (Vec<&DraftTarget>, bool) {
    let mut going = draft.targets.iter().filter(|to| !is_skipped(draft, to));
    let all = going.clone().all(|to| to.problems.contains(&problem));
    let with = |to: &&DraftTarget| to.problems.contains(&problem);
    (going.by_ref().filter(with).collect(), all)
}

/// No manga is chosen, but only because the search still runs.
fn still_searching(draft: &Draft) -> bool {
    let (without, _) = sites_with(draft, Problem::NoManga);
    let searching = |to: &&DraftTarget| to.manga == MangaMatch::Searching;
    !without.is_empty() && without.iter().all(searching)
}

fn site_name(snapshot: &Snapshot, id: SiteId) -> &str {
    snapshot.site(id).map_or("situs", |site| &site.name)
}

fn joined(names: &[&str]) -> String {
    names.join(" dan ")
}

/// The words for what blocks a chapter; empty when nothing does.
fn problem_words(snapshot: &Snapshot, draft: &Draft, groupless: bool) -> String {
    let searching = still_searching(draft);
    let words: Vec<String> = draft
        .problems
        .iter()
        .map(|&problem| {
            let (with, all) = sites_with(draft, problem);
            let names: Vec<&str> = with.iter().map(|to| site_name(snapshot, to.site)).collect();
            // Named only where it is not clear by itself.
            let at = match all {
                true => String::new(),
                false => format!(" di {}", joined(&names)),
            };
            match problem {
                Problem::SignedOut => format!("Kamu belum masuk ke {}", joined(&names)),
                Problem::NoManga if searching => "Judul manga masih dicari".into(),
                Problem::NoManga => format!("Manga{at} belum dipilih"),
                Problem::NoNumber => "Nomor chapter belum diisi".into(),
                Problem::BadNumber => "Nomor chapter harus angka, misalnya 12 atau 12.5".into(),
                Problem::NoGroup if groupless => "Akunmu belum tergabung di grup mana pun".into(),
                Problem::NoGroup => "Grup belum dipilih".into(),
                Problem::NoPages => "Tidak ada gambar di folder ini".into(),
                Problem::Unreadable => "Folder tidak bisa dibaca".into(),
                Problem::AlreadyExists if with.len() > 1 => {
                    format!("Chapter ini sudah ada di {}", joined(&names))
                }
                Problem::AlreadyExists => "Chapter ini sudah ada di situs".into(),
                Problem::Repeated => "Nomor ini dobel dengan chapter lain".into(),
                Problem::TimePassed => "Waktu terbitnya sudah lewat".into(),
                Problem::TimeTooFar => "Waktu terbitnya lebih dari 90 hari lagi".into(),
            }
        })
        .collect();
    words.join(". ")
}

/// Worth knowing, but nothing to do about it.
fn warning_words(snapshot: &Snapshot, draft: &Draft) -> String {
    let mut words = draft.warnings.clone();
    let name = |to: &DraftTarget| site_name(snapshot, to.site);
    let (there, going): (Vec<&DraftTarget>, Vec<&DraftTarget>) =
        draft.targets.iter().partition(|to| is_skipped(draft, to));
    if !there.is_empty() {
        let there: Vec<&str> = there.into_iter().map(name).collect();
        let going: Vec<&str> = going.into_iter().map(name).collect();
        words.insert(
            0,
            format!(
                "Sudah ada di {}, jadi hanya diunggah ke {}",
                joined(&there),
                joined(&going)
            ),
        );
    }
    words.join(". ")
}

/// Something the person has to act on, not just wait for.
fn needs_a_look(draft: &Draft) -> bool {
    let mut problems = draft.problems.iter();
    problems.any(|&problem| problem != Problem::NoManga || !still_searching(draft))
}

fn can_start(draft: &Draft) -> bool {
    draft.problems.is_empty()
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
    let ids: HashSet<ChapterId> = snapshot.drafts.iter().map(|d| d.id).collect();
    memory.thumbs.retain(|id, _| ids.contains(id));
    let list = ordered(&snapshot.drafts, memory);
    let komikdex = snapshot.komikdex();
    let groupless = komikdex.signed_in() && komikdex.groups_known && komikdex.groups.is_empty();
    let many = snapshot.sites.len() > 1;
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
    let mut named = HashSet::new();
    for ((series, mangas), members) in groups {
        // Stays the same while choosing, so that its rows do too.
        let header_key = match named.insert(series.clone()) {
            true => format!("h{series}\u{1}"),
            false => format!("h{series}\u{1}{mangas:?}"),
        };
        let (state, title) = match many {
            true => Default::default(),
            false => manga_of(&members, KOMIKDEX),
        };
        // The series name already says it.
        let title = match title.trim().to_lowercase() == series.to_lowercase() {
            true => String::new(),
            false => title,
        };
        let header_row = result.rows.len();
        let (group, group_unset) = series_group(komikdex, &members);
        let tickable = members.iter().filter(|d| can_start(d));
        let ticked = |d: &&&Draft| !memory.unticked.contains(&d.id);
        let can_tick = tickable.clone().next().is_some();
        result.rows.push(DraftItem {
            several: members.len() > 1,
            can_tick,
            ticked: can_tick && tickable.clone().all(|d| ticked(&d)),
            group: group.into(),
            group_unset,
            key: header_key.as_str().into(),
            header: true,
            many,
            grouped: !many && komikdex.groups.len() > 1,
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
        if many {
            let rows = snapshot.sites.iter();
            let rows = rows.map(|site| site_row(site, &header_key, &members));
            result.rows.extend(rows);
        }

        for draft in members {
            let ticked = !memory.unticked.contains(&draft.id);
            if ticked && can_start(draft) {
                result.start.push(draft.id);
            }
            if needs_a_look(draft) {
                result.check += 1;
                if problem_row.is_none() {
                    // These are fixed above the chapters.
                    let above = |p| matches!(p, &Problem::NoManga | &Problem::SignedOut);
                    let place = |site: &Site| {
                        let to = draft.target(site.id)?;
                        to.problems.iter().find(|p| above(p))
                    };
                    problem_row = Some(if !draft.problems.iter().all(above) {
                        (result.rows.len(), chapter_key(draft.id))
                    } else if let Some(at) = snapshot
                        .sites
                        .iter()
                        .position(|s| place(s).is_some())
                        .filter(|_| many)
                    {
                        let key = site_key(&header_key, snapshot.sites[at].id);
                        (header_row + 1 + at, key)
                    } else {
                        (header_row, header_key.clone())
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
                meta: match draft.extras {
                    0 => format!("{} hlm, {}", draft.pages, size_words(draft.bytes)),
                    extras => format!("{}+{extras} hlm, {}", draft.pages, size_words(draft.bytes)),
                }
                .into(),
                problem: problem_words(snapshot, draft, groupless).into(),
                bad_number: draft.problems.iter().any(|p| {
                    matches!(
                        p,
                        Problem::NoNumber
                            | Problem::BadNumber
                            | Problem::Repeated
                            | Problem::AlreadyExists
                    )
                }),
                warning: warning_words(snapshot, draft).into(),
                time: match draft.publish {
                    Some(Publish::At(at)) => when::words(at, memory.clock.zone),
                    _ => "Atur waktu".into(),
                }
                .into(),
                scheduled: matches!(draft.plan, Plan::Schedule(_)),
                thumb: thumb_of(draft, &mut memory.thumbs),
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

/// The manga of a series on one site, and its title.
fn manga_of(members: &[&Draft], site: SiteId) -> (MangaState, String) {
    let mut mangas = members.iter().filter_map(|d| Some(&d.target(site)?.manga));
    match mangas.clone().next() {
        Some(MangaMatch::Found(manga)) => (MangaState::Found, manga.title.clone()),
        _ if mangas.any(|manga| *manga == MangaMatch::Searching) => {
            (MangaState::Searching, String::new())
        }
        _ => (MangaState::Choose, String::new()),
    }
}

/// Whether a series goes to a site, and what it is called there.
fn thumb_of(draft: &Draft, thumbs: &mut HashMap<ChapterId, (Thumb, slint::Image)>) -> slint::Image {
    let Some(thumb) = &draft.thumb else {
        return slint::Image::default();
    };
    match thumbs.get(&draft.id) {
        Some((known, image)) if known == thumb => image.clone(),
        _ => {
            let image = crate::viewer::image(&thumb.pixels, thumb.width, thumb.height);
            thumbs.insert(draft.id, (thumb.clone(), image.clone()));
            image
        }
    }
}

fn site_row(site: &Site, header_key: &str, members: &[&Draft]) -> DraftItem {
    let chosen = members[0].target(site.id).is_some();
    let (manga_state, title) = match chosen {
        true => manga_of(members, site.id),
        false => Default::default(),
    };
    let (group, group_unset) = series_group(site, members);
    DraftItem {
        key: site_key(header_key, site.id).into(),
        site: true,
        series: site.name.as_str().into(),
        ticked: chosen,
        // The last one stays.
        can_tick: !chosen || members[0].targets.len() > 1,
        signed_out: is_signed_out(site),
        manga: title.into(),
        manga_state,
        grouped: chosen && !site.wordpress && site.groups.len() > 1,
        group: group.into(),
        group_unset,
        ..Default::default()
    }
}

/// What the header says about the group, and whether it still needs choosing.
fn series_group(site: &Site, members: &[&Draft]) -> (String, bool) {
    let mut groups = members
        .iter()
        .filter_map(|d| Some(d.target(site.id)?.group));
    let unset = groups.clone().any(|group| group.is_none());
    let first = groups.next().flatten();
    let same = groups.all(|group| group == first);
    let name = if same {
        first
            .and_then(|id| site.groups.iter().find(|g| g.id == id))
            .map_or("Pilih grup", |g| g.name.as_str())
    } else {
        "Beragam"
    };
    (name.to_string(), unset)
}

/// Loading is not signed out yet.
pub fn is_signed_out(site: &Site) -> bool {
    matches!(
        site.account,
        Account::SignedOut { .. } | Account::SigningIn { .. }
    )
}

/// Whether the site takes chapters now.
fn sends(snapshot: &Snapshot, id: SiteId) -> bool {
    // With a single site the whole queue is paused while it is offline.
    let alone = snapshot.sites.len() == 1;
    snapshot
        .site(id)
        .is_some_and(|s| !is_signed_out(s) && s.outdated.is_none() && (alone || !s.offline))
}

fn is_finished(chapter: &Queued) -> bool {
    matches!(
        chapter.state,
        QueuedState::Done | QueuedState::Failed { .. }
    )
}

/// What is being uploaded or will be without anyone doing something.
pub fn moving(snapshot: &Snapshot) -> impl Iterator<Item = &Queued> {
    let moves = |c: &&Queued| {
        !is_finished(c) && (c.state != QueuedState::Waiting || sends(snapshot, c.site))
    };
    snapshot.queue.iter().filter(moves)
}

/// There is something the pause button can stop, or start again.
pub fn can_pause(snapshot: &Snapshot) -> bool {
    let ready = |c: &Queued| {
        let site = snapshot.site(c.site);
        site.is_some_and(|site| !is_signed_out(site) && site.outdated.is_none())
    };
    snapshot.queue.iter().any(|c| !is_finished(c) && ready(c))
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

/// The sites of every chapter together, in upload order.
fn by_chapter(queue: &[Queued]) -> Vec<&[Queued]> {
    queue.chunk_by(|a, b| a.chapter == b.chapter).collect()
}

/// What a chapter that waits is waiting for.
fn waiting_words(snapshot: &Snapshot, id: SiteId) -> &'static str {
    let site = snapshot.site(id);
    let is = |of: fn(&Site) -> bool| site.is_some_and(of);
    if is(|site| site.outdated.is_some()) {
        "Menunggu pembaruan"
    } else if is(is_signed_out) {
        "Belum masuk"
    } else if is(|site| site.offline) && snapshot.sites.len() > 1 {
        "Menunggu koneksi"
    } else if snapshot.paused {
        "Dijeda"
    } else {
        "Menunggu giliran"
    }
}

/// Unfinished chapters in upload order, then the finished ones. One that goes to
/// several sites has a row for itself and one for each of them.
pub fn queue(snapshot: &Snapshot, memory: &Memory) -> Vec<QueueItem> {
    let is_done = |items: &&[Queued]| items.iter().all(|c| c.state == QueuedState::Done);
    let (done, unfinished): (Vec<&[Queued]>, Vec<&[Queued]>) =
        by_chapter(&snapshot.queue).into_iter().partition(is_done);
    let many = snapshot.sites.len() > 1;
    let mut rows = Vec::new();
    for items in unfinished.into_iter().chain(done) {
        let together = items.len() > 1;
        for (nth, chapter) in items.iter().enumerate() {
            let expanded = memory.expanded.contains(&chapter.id);
            let mut item = queue_item(chapter, snapshot.paused, expanded, memory.clock);
            if chapter.state == QueuedState::Waiting {
                item.state = waiting_words(snapshot, chapter.site).into();
                item.signed_out = snapshot.site(chapter.site).is_some_and(is_signed_out);
            }
            // The other sites have no page for it that is known here.
            item.on_site &= chapter.site == KOMIKDEX;
            item.can_retry &= snapshot
                .site(chapter.site)
                .is_some_and(|site| site.outdated.is_none());
            let name = site_name(snapshot, chapter.site);
            if together && nth == 0 {
                rows.push(QueueItem {
                    key: format!("g{}", chapter.chapter).into(),
                    heading: item.heading.clone(),
                    sub: item.sub.clone(),
                    head: true,
                    ..Default::default()
                });
            }
            if together {
                item.part = true;
                item.site = name.into();
                item.heading = format!("{} di {name}", item.heading).into();
            } else if many {
                item.sub = format!("{name}, {}", item.sub).into();
            }
            item.last = nth + 1 == items.len();
            rows.push(item);
        }
    }
    rows
}

/// The items behind a row of the queue.
pub fn queued_behind(snapshot: &Snapshot, key: &str) -> Vec<ChapterId> {
    match key
        .strip_prefix('g')
        .and_then(|id| id.parse::<ChapterId>().ok())
    {
        Some(chapter) => {
            let items = snapshot.queue.iter();
            let items = items.filter(|c: &&Queued| c.chapter == chapter);
            items.map(|c| c.id).collect()
        }
        None => parse_chapter_key(key).into_iter().collect(),
    }
}

/// Pages done and pages left, counting preparing and sending separately.
pub fn work<'a>(queue: impl IntoIterator<Item = &'a Queued>) -> (u64, u64) {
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

/// How many chapters there are, and what became of them on all their sites.
#[derive(Default)]
struct Tally {
    done: usize,
    unfinished: usize,
    /// Failed somewhere, and maybe unfinished elsewhere.
    failed: usize,
}

fn tally(queue: &[Queued]) -> Tally {
    let mut tally = Tally::default();
    for items in by_chapter(queue) {
        let failed = |c: &Queued| matches!(c.state, QueuedState::Failed { .. });
        let any_failed = items.iter().any(failed);
        tally.failed += usize::from(any_failed);
        if items.iter().any(|c| !is_finished(c)) {
            tally.unfinished += 1;
        } else if !any_failed {
            tally.done += 1;
        }
    }
    tally
}

/// Chapters that failed on some site.
pub fn failed(snapshot: &Snapshot) -> usize {
    tally(&snapshot.queue).failed
}

pub fn any_unfinished(snapshot: &Snapshot) -> bool {
    snapshot.queue.iter().any(|c| !is_finished(c))
}

/// Chapters wait for someone to sign in or to update the app.
pub fn needs_person(snapshot: &Snapshot) -> bool {
    let waits = |site: &Site| is_signed_out(site) || site.outdated.is_some();
    let mut left = snapshot.queue.iter().filter(|c| !is_finished(c));
    left.any(|c| snapshot.site(c.site).is_some_and(waits))
}

/// The one line above the queue.
pub fn overall(snapshot: &Snapshot, remaining: Option<Duration>, now: i64) -> String {
    let queue = &snapshot.queue;
    let Tally {
        done,
        unfinished,
        failed,
    } = tally(queue);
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
    } else if moving(snapshot).next().is_none() {
        parts.push(format!(
            "{}, {unfinished} chapter belum diunggah",
            obstacle(snapshot)
        ));
    } else if snapshot.paused {
        parts.push(format!("Dijeda, {unfinished} chapter belum diunggah"));
    } else {
        parts.push(format!(
            "Mengunggah {} dari {}",
            done + 1,
            done + unfinished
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

/// Why nothing can be uploaded on any site that still needs something.
fn obstacle(snapshot: &Snapshot) -> String {
    let needed = |site: &&Site| {
        let mut queue = snapshot.queue.iter();
        queue.any(|c| c.site == site.id && !is_finished(c))
    };
    let sites: Vec<&Site> = snapshot.sites.iter().filter(needed).collect();
    let signed_out = sites.iter().filter(|site| is_signed_out(site));
    let signed_out: Vec<&str> = signed_out.map(|site| site.name.as_str()).collect();
    if sites.iter().any(|site| site.outdated.is_some()) {
        "Menunggu pembaruan".into()
    } else if !signed_out.is_empty() {
        format!("Masuk dulu ke {}", joined(&signed_out))
    } else {
        "Menunggu koneksi".into()
    }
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
    moving(snapshot).any(|c| c.state != QueuedState::Waiting || !snapshot.paused)
}

/// Unfinished chapters of one site.
pub fn uploads_left(snapshot: &Snapshot, site: SiteId) -> usize {
    let left = |c: &&Queued| c.site == site && c.state != QueuedState::Done;
    snapshot.queue.iter().filter(left).count()
}

/// Says where a session ended while other sites go on, as nothing else would.
/// Whether signing in helps comes along.
pub fn notice(snapshot: &Snapshot) -> Option<(String, bool)> {
    let ended = |site: &Site| match &site.account {
        Account::SignedOut { reason } => {
            let reason = reason.as_ref()?;
            Some((format!("{}: {reason}", site.name), true))
        }
        _ => None,
    };
    let own = snapshot.notice.clone().map(|notice| (notice, false));
    own.or_else(|| snapshot.sites.iter().find_map(ended))
}

/// What was just removed; empty when there is nothing to put back.
pub fn removed(snapshot: &Snapshot) -> String {
    match &snapshot.removed {
        None => String::new(),
        Some(removed) if removed.chapters > 1 => format!("{} chapter dibuang", removed.chapters),
        Some(removed) => match removed.site {
            Some(site) => format!(
                "Dilewati di {}: {}",
                site_name(snapshot, site),
                removed.name
            ),
            None => format!("Dibuang: {}", removed.name),
        },
    }
}

/// The line for one site in the list of sites.
pub fn site_item(site: &Site) -> SiteItem {
    let mut item = SiteItem {
        key: site.id.to_string().into(),
        name: site.name.as_str().into(),
        address: site.address.as_str().into(),
        removable: site.id != KOMIKDEX,
        ..Default::default()
    };
    match &site.account {
        Account::Loading => item.note = "Memeriksa akun kamu…".into(),
        Account::SignedOut { reason } => {
            item.can_sign_in = site.outdated.is_none();
            item.warning = reason.is_some();
            item.note = reason.as_deref().unwrap_or("Belum masuk").into();
        }
        Account::SigningIn { code, url } => {
            item.signing_in = true;
            item.code = code.into();
            item.url = url.into();
        }
        Account::SignedIn { name } => {
            item.signed_in = true;
            item.note = format!("Masuk sebagai {name}").into();
        }
    }
    if site.outdated.is_some() {
        item.warning = true;
        item.note = "Menunggu aplikasi diperbarui".into();
    } else if site.offline {
        item.warning = true;
        item.note = "Belum bisa terhubung, dicoba lagi otomatis".into();
    }
    item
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
pub fn search(search: &Search, site: SiteId, typed: &str, suggestions: &[MangaRef]) -> SearchView {
    let typed = typed.trim();
    let mut view = SearchView::default();
    if typed.is_empty() {
        if suggestions.is_empty() {
            view.status = "Ketik judul manga.".into();
        } else {
            view.caption = "Mungkin maksud kamu:";
            view.results = suggestions.to_vec();
        }
    } else if search.site != site || search.query != typed || search.busy {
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

/// The line shown while an admin views as another role; empty otherwise.
pub fn viewing_as(snapshot: &Snapshot, clock: Clock) -> String {
    let Some(view) = &snapshot.komikdex().view_as else {
        return String::new();
    };
    let until = view.until.map_or_else(String::new, |until| {
        let wall = clock.zone.to_wall(until);
        format!(" sampai {:02}.{:02}", wall.hour, wall.minute)
    });
    format!(
        "Kamu melihat sebagai {}{until}. Kembali ke Admin lewat website.",
        view.label
    )
}

/// What the manga dialogs are about.
pub fn picking_subject(series: &str, chapters: usize) -> String {
    let series = if series.is_empty() {
        "Tanpa nama"
    } else {
        series
    };
    format!("Untuk: {series} ({chapters} chapter)")
}

#[derive(Debug, Default, PartialEq)]
pub struct TitlesView {
    pub results: Vec<TitleInfo>,
    /// Shown instead of results; empty when there is nothing to say.
    pub status: String,
    pub failed: bool,
    /// What is listed answers what the field says.
    pub fresh: bool,
}

/// The AniList results; `lookup` is `None` while the engine has not heard of the dialog.
pub fn titles(lookup: Option<&Lookup>, typed: &str) -> TitlesView {
    let mut view = TitlesView::default();
    let Some(lookup) = lookup else {
        view.status = "Mencari…".into();
        return view;
    };
    view.fresh = !lookup.busy && lookup.query == typed.trim();
    if lookup.busy {
        view.status = "Mencari…".into();
    } else if let Some(error) = &lookup.error {
        view.status = error.clone();
        view.failed = true;
    } else if lookup.query.is_empty() {
        view.status = "Ketik judulnya, lalu tekan Enter.".into();
    } else if lookup.results.is_empty() {
        view.status = "Tidak ada di AniList. Coba kata lain, atau pilih \"Isi sendiri\".".into();
    } else {
        view.results = lookup.results.clone();
    }
    view
}

/// Such as "Manga · 2020 · Kanehito Yamada".
pub fn title_note(info: &TitleInfo) -> String {
    let year = info.year.map(|year| year.to_string()).unwrap_or_default();
    let author = info.authors.first().cloned().unwrap_or_default();
    let parts = [info.kind.clone(), year, author];
    let parts: Vec<String> = parts.into_iter().filter(|p| !p.is_empty()).collect();
    parts.join(" · ")
}

/// In the order of the choices of the form.
const STATUSES: [&str; 4] = ["ONGOING", "COMPLETED", "HIATUS", "CANCELLED"];

pub fn status_index(status: Option<&str>) -> i32 {
    let at = STATUSES.iter().position(|&s| Some(s) == status);
    at.map_or(-1, |at| at as i32)
}

pub fn status_name(index: i32) -> Option<String> {
    let name = STATUSES.get(usize::try_from(index).ok()?)?;
    Some(name.to_string())
}

/// A list as typed in one field.
pub fn split(text: &str, separator: char) -> Vec<String> {
    let entries = text.split(separator).map(str::trim);
    entries
        .filter(|e| !e.is_empty())
        .map(str::to_string)
        .collect()
}

/// The name a title typed by hand starts with: what was searched, unless that is a
/// link or a number.
pub fn manual_name(typed: &str, series: &str) -> String {
    let typed = typed.trim();
    let reference = typed.contains("://")
        || typed.contains("anilist.co")
        || typed.chars().all(|c| c.is_ascii_digit());
    match reference {
        true => series.to_string(),
        false => typed.to_string(),
    }
}

/// Safe to hand to the browser.
pub fn is_web(url: &str) -> bool {
    url.starts_with("https://")
}

#[cfg(test)]
mod tests;
