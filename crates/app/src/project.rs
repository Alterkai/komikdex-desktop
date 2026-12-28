//! The project page in words and rows. Pure, like [`crate::view`].

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use komikdex_core::engine::{KOMIKDEX, Library, QueuedState, Snapshot};
use komikdex_core::project::promo;
use komikdex_core::project::{
    Chapter, Hit, Placement, Project, Promo, Stage, StageKind, Title, arrange, title_key,
};
use komikdex_core::schedule::Zone;

use crate::when::{self, Clock};
use crate::{ProjectChapter, ProjectHit, ProjectStep, ProjectTitle, SamplePage, StepState};

pub const NAMES: [&str; 4] = ["Raw", "Terjemahan", "Clean", "Hasil jadi"];
/// About as many letters as a menu has room for.
const MENU_FITS: usize = 18;
const DAY: i64 = 24 * 3600;
/// Pages of a sample chapter when nothing says how many.
const PAGES: usize = 20;

pub fn key(title: &Title) -> String {
    title.folder.display().to_string()
}

/// How far a finished chapter came.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Way {
    /// There is nothing finished.
    Open,
    /// Several finished versions, and none was chosen.
    Several,
    Ready,
    /// Among the drafts.
    Listed,
    Uploading,
    Failed,
    Uploaded,
    /// On one of the sites.
    Live,
}

/// What is known about chapters outside the project folder.
pub struct Outside<'a> {
    drafts: HashSet<&'a Path>,
    queue: HashMap<&'a Path, &'a QueuedState>,
    /// Numbers on the sites, by title.
    live: HashMap<String, Vec<f64>>,
}

impl<'a> Outside<'a> {
    pub fn new(snapshot: &'a Snapshot) -> Self {
        let mut queue: HashMap<&Path, &QueuedState> = HashMap::new();
        for chapter in &snapshot.queue {
            // With several sites, the one that is not done says more.
            let known = queue.entry(&chapter.folder).or_insert(&chapter.state);
            if **known == QueuedState::Done {
                *known = &chapter.state;
            }
        }
        Self {
            drafts: snapshot.drafts.iter().map(|d| &*d.folder).collect(),
            queue,
            live: live(&snapshot.library),
        }
    }

    pub fn way(&self, title: &Title, chapter: &Chapter) -> Way {
        for done in &chapter.done.versions {
            if self.drafts.contains(&*done.path) {
                return Way::Listed;
            }
            match self.queue.get(&*done.path) {
                Some(QueuedState::Done) => return Way::Uploaded,
                Some(QueuedState::Failed { .. }) => return Way::Failed,
                Some(_) => return Way::Uploading,
                None => {}
            }
        }
        let numbers = self.live.get(&title_key(&title.name));
        let number: Option<f64> = chapter.number.parse().ok();
        if number.is_some_and(|n| numbers.is_some_and(|all| all.contains(&n))) {
            return Way::Live;
        }
        match (chapter.done.versions.len(), chapter.done.current()) {
            (0, _) => Way::Open,
            (_, None) => Way::Several,
            _ => Way::Ready,
        }
    }
}

fn live(library: &Library) -> HashMap<String, Vec<f64>> {
    let mut numbers: HashMap<_, Vec<f64>> = HashMap::new();
    // Another group's chapter is not the one worked on here.
    let own = |c: &&komikdex_core::engine::LibraryEntry| c.mine || c.site != KOMIKDEX;
    for chapter in library.chapters.iter().filter(own) {
        let manga = (chapter.site, chapter.manga.as_str());
        numbers.entry(manga).or_default().push(chapter.number);
    }
    let mut live: HashMap<String, Vec<f64>> = HashMap::new();
    for manga in &library.mangas {
        if let Some(numbers) = numbers.get(&(manga.site, manga.id.as_str())) {
            let of_title = live.entry(title_key(&manga.title)).or_default();
            of_title.extend(numbers);
        }
    }
    live.remove("");
    live
}

/// The line below a title in the list, and whether something can be uploaded.
fn title_note(title: &Title, outside: &Outside) -> (String, bool) {
    if title.chapters.is_empty() {
        return ("Belum ada chapter".into(), false);
    }
    let ways = title.chapters.iter().map(|c| outside.way(title, c));
    let (mut open, mut ready) = (0, 0);
    for way in ways {
        open += usize::from(way == Way::Open);
        ready += usize::from(matches!(way, Way::Ready | Way::Several));
    }
    let translated = |c: &Chapter| !c.translation.versions.is_empty();
    let words = match (ready, open) {
        (0, 0) => "Lengkap".into(),
        (0, _) if !title.chapters.iter().any(translated) => "Belum ada terjemahan".into(),
        (0, open) => format!("{open} belum lengkap"),
        (ready, 0) => format!("{ready} siap diunggah"),
        (ready, open) => format!("{ready} siap diunggah, {open} belum lengkap"),
    };
    (words, ready > 0)
}

pub fn titles(
    project: &Project,
    outside: &Outside,
    typed: &str,
    chosen: Option<&Path>,
) -> Vec<ProjectTitle> {
    let typed = typed.trim().to_lowercase();
    let wanted = project.titles.iter();
    let wanted = wanted.filter(|title| title.name.to_lowercase().contains(&typed));
    wanted
        .map(|title| {
            let (note, ready) = title_note(title, outside);
            ProjectTitle {
                key: key(title).into(),
                name: title.name.as_str().into(),
                note: note.into(),
                ready,
                chosen: chosen == Some(&*title.folder),
            }
        })
        .collect()
}

fn step(chapter: &Chapter, kind: StageKind, name: &str) -> ProjectStep {
    let stage: &Stage = chapter.stage(kind);
    let count = stage.versions.len();
    let (text, state, says) = match (count, stage.current()) {
        (0, _) => (
            name.to_string(),
            StepState::Missing,
            "belum ada".to_string(),
        ),
        (_, Some(_)) => (name.to_string(), StepState::There, "ada".to_string()),
        (n, None) => (
            format!("{n} {}", name.to_lowercase()),
            StepState::Several,
            format!("{n} versi, pilih satu"),
        ),
    };
    ProjectStep {
        label: format!("{}, {name}: {says}", chapter.name).into(),
        text: text.into(),
        state,
    }
}

pub fn chapters(title: &Title, outside: &Outside) -> Vec<ProjectChapter> {
    title
        .chapters
        .iter()
        .map(|chapter| {
            let way = outside.way(title, chapter);
            let [raw, translation, clean, done] = StageKind::ALL;
            ProjectChapter {
                key: chapter.key.as_str().into(),
                name: chapter.name.as_str().into(),
                raw: step(chapter, raw, NAMES[0]),
                translation: step(chapter, translation, NAMES[1]),
                clean: step(chapter, clean, NAMES[2]),
                done: step(chapter, done, NAMES[3]),
                ready: way == Way::Ready,
                note: match way {
                    Way::Open | Way::Ready => "",
                    Way::Several => "Pilih hasil jadi",
                    Way::Listed => "Di daftar unggah",
                    Way::Uploading => "Sedang diunggah",
                    Way::Failed => "Gagal diunggah",
                    Way::Uploaded => "Sudah diunggah",
                    Way::Live => "Sudah tayang",
                }
                .into(),
            }
        })
        .collect()
}

/// Folder and key of the chapters of a title that can be uploaded.
pub fn ready(title: &Title, outside: &Outside) -> Vec<(PathBuf, String)> {
    let chapters = title.chapters.iter();
    chapters
        .filter(|chapter| outside.way(title, chapter) == Way::Ready)
        .map(|chapter| (title.folder.clone(), chapter.key.clone()))
        .collect()
}

/// Names for a narrow menu: long ones lose the start they all share.
pub fn told_apart(names: &[&str]) -> Vec<String> {
    let first = names.first().copied().unwrap_or_default();
    let shared = first
        .char_indices()
        .rfind(|&(at, c)| {
            let at = at + c.len_utf8();
            !c.is_alphanumeric() && names.iter().all(|name| name.starts_with(&first[..at]))
        })
        .map_or(0, |(at, c)| at + c.len_utf8());
    let short = |name: &&str| match name.chars().count() > MENU_FITS && shared > 0 {
        true => format!("…{}", &name[shared..]),
        false => name.to_string(),
    };
    names.iter().map(short).collect()
}

pub fn ago(at: i64, now: i64) -> String {
    match (now - at).max(0) / DAY {
        0 => "hari ini".into(),
        1 => "kemarin".into(),
        days @ 2..30 => format!("{days} hari lalu"),
        days @ 30..365 => format!("{} bulan lalu", days / 30),
        days => format!("{} tahun lalu", days / 365),
    }
}

pub fn hits(hits: &[Hit], query: &str, copied: Option<&Path>, now: i64) -> Vec<ProjectHit> {
    hits.iter()
        .map(|hit| {
            let changed = format!("Diubah {}", ago(hit.modified, now));
            let mut place = vec![hit.title.as_str(), hit.chapter.as_str()];
            place.retain(|part| !part.is_empty());
            let old = if hit.old { "Versi lama, " } else { "" };
            ProjectHit {
                key: hit.path.display().to_string().into(),
                file: hit.file.as_str().into(),
                line: match (&hit.text, hit.line.as_str()) {
                    (None, _) => "Isi file ini belum bisa dibaca, hanya namanya.".into(),
                    (_, "") if query.trim().is_empty() => "".into(),
                    (_, "") => "Cocok di nama file atau judulnya.".into(),
                    (_, line) => format!("“{line}”").into(),
                },
                place: format!(
                    "{}. {old}{}",
                    place.join(", "),
                    match hit.old {
                        true => changed.to_lowercase(),
                        false => changed,
                    }
                )
                .into(),
                can_copy: hit.text.is_some(),
                copied: copied == Some(&*hit.path),
            }
        })
        .collect()
}

pub fn search_caption(project: &Project) -> String {
    let search = &project.search;
    let shown = search.hits.len();
    match search.total {
        _ if search.busy && shown == 0 => "Membaca terjemahan…".into(),
        0 if search.query.trim().is_empty() => "Belum ada file terjemahan di folder ini.".into(),
        0 => "Tidak ketemu. Coba kata lain atau lebih sedikit kata.".into(),
        total if total > shown => format!("{total} file, {shown} yang teratas ditampilkan"),
        total => format!("{total} file, dicari di nama file dan isinya (TXT, DOCX)"),
    }
}

/// `31 Jan`, with its year when that is another one.
fn day(at: i64, clock: Clock) -> String {
    let (wall, today) = (clock.zone.to_wall(at), clock.zone.to_wall(clock.now));
    let short = when::short_day(wall);
    match wall.year == today.year {
        true => short,
        false => format!("{short} {}", wall.year),
    }
}

/// The last moment of the last day it is shown is one second before the end.
fn last_day(until: i64) -> i64 {
    until - 1
}

pub fn ended(promo: &Promo, now: i64) -> bool {
    promo.until.is_some_and(|until| until <= now)
}

pub fn promo_note(promo: &Promo, clock: Clock) -> String {
    let mut note = match promo.titles.as_deref() {
        None => "Semua judul".to_string(),
        Some([]) => "Belum ada judul yang dipilih".to_string(),
        Some([one]) => format!("Hanya {one}"),
        Some(several) => format!("Hanya {} judul", several.len()),
    };
    if promo.credit {
        note += ", selalu di akhir";
    }
    match promo.until {
        Some(until) if ended(promo, clock.now) => {
            format!(
                "Berakhir {}, tidak dipakai lagi",
                day(last_day(until), clock)
            )
        }
        Some(until) => format!("{note}, sampai {}", day(last_day(until), clock)),
        None => note,
    }
}

pub fn until_text(until: Option<i64>, zone: Zone) -> String {
    until.map_or_else(String::new, |at| {
        when::date_text(zone.to_wall(last_day(at)))
    })
}

/// The moment a promotion ends when `text` is the last day it is shown.
pub fn read_until(text: &str, clock: Clock) -> Result<Option<i64>, &'static str> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    let end = when::day_after(text, clock).ok_or("Tulis tanggalnya seperti 31/01/2027.")?;
    match end > clock.now {
        true => Ok(Some(end)),
        false => Err("Tanggal itu sudah lewat."),
    }
}

/// Titles a promotion can be limited to: those worked on here, then one's own on
/// the site. `chosen` are always among them, and first.
pub fn known_titles(snapshot: &Snapshot, chosen: &[String]) -> Vec<String> {
    let library = &snapshot.library;
    let mine = library.chapters.iter().filter(|c| c.mine);
    let mine: HashSet<&str> = mine.map(|c| c.manga.as_str()).collect();
    let site = library.mangas.iter().filter(|m| mine.contains(&*m.id));
    let names = chosen
        .iter()
        .chain(snapshot.project.titles.iter().map(|title| &title.name))
        .chain(snapshot.drafts.iter().map(|draft| &draft.guessed_series))
        .chain(site.map(|manga| &manga.title));
    let mut seen = HashSet::new();
    let mut names: Vec<String> = names
        .filter(|name| {
            let key = title_key(name);
            !key.is_empty() && seen.insert(key)
        })
        .cloned()
        .collect();
    names.sort_by_key(|name| (!chosen.contains(name), name.to_lowercase()));
    names
}

/// A chapter to show the placement with.
pub struct Example {
    title: Vec<String>,
    number: String,
    pub name: String,
    pages: usize,
}

/// The first drafts, else chapters of the project (`chosen` first), else made up ones.
pub fn examples(snapshot: &Snapshot, chosen: Option<&Title>) -> Vec<Example> {
    let drafts = snapshot.drafts.iter().filter(|draft| draft.pages > 0);
    let mut found: Vec<Example> = drafts
        .take(2)
        .map(|draft| {
            // As the engine names it, so that this is what will be uploaded.
            let number = draft.number.trim().replace(',', ".");
            let number = number.parse::<f64>().map_or(number, |n| n.to_string());
            let mangas = draft.targets.iter().filter_map(|to| match &to.manga {
                komikdex_core::engine::MangaMatch::Found(manga) => Some(manga.title.clone()),
                _ => None,
            });
            Example {
                name: format!("{} chapter {number}", draft.guessed_series),
                title: std::iter::once(draft.guessed_series.clone())
                    .chain(mangas)
                    .collect(),
                number,
                pages: draft.pages,
            }
        })
        .collect();
    let titles = chosen.into_iter().chain(snapshot.project.titles.iter());
    let of_project = titles.flat_map(|title| {
        let chapters = title.chapters.iter().take(2);
        chapters.map(move |chapter| (title, chapter))
    });
    for (title, chapter) in of_project.take(2 - found.len()) {
        let mut pages = [&chapter.done, &chapter.raw].into_iter();
        let pages = pages.find_map(|stage| Some(stage.current()?.files));
        found.push(Example {
            title: vec![title.name.clone()],
            number: chapter.number.clone(),
            name: format!("{} {}", title.name, chapter.name.to_lowercase()),
            pages: pages.filter(|pages| *pages > 0).unwrap_or(PAGES),
        });
    }
    for number in found.len() + 1..=2 {
        found.push(Example {
            title: vec!["Contoh".into()],
            number: number.to_string(),
            name: format!("Contoh chapter {number}"),
            pages: PAGES,
        });
    }
    found
}

/// The pages of a chapter with what is put among them; the middle is left out.
pub fn sample(
    example: &Example,
    promos: &[&Promo],
    placement: &Placement,
    now: i64,
) -> Vec<SamplePage> {
    let titles: Vec<&str> = example.title.iter().map(String::as_str).collect();
    let used = |credit| {
        let used = promos.iter().filter(move |promo| promo.credit == credit);
        used.filter(|promo| promo.is_for(&titles, now))
            .collect::<Vec<_>>()
    };
    let (promotions, credits) = (used(false), used(true));
    let seed = promo::seed(titles[0], &example.number);
    let slots = arrange(example.pages, promotions.len(), placement, &seed);
    let page = |text: &str, extra| SamplePage {
        text: text.into(),
        extra,
    };
    let mut pages = Vec::new();
    for at in 0..=example.pages {
        if at > 0 {
            match (at <= 3 || at + 1 >= example.pages, at) {
                (true, _) => pages.push(page(&at.to_string(), false)),
                (false, 4) => pages.push(page("…", false)),
                _ => {}
            }
        }
        for slot in slots.iter().filter(|slot| slot.at == at) {
            pages.push(page(&promotions[slot.promo].name, true));
        }
    }
    pages.extend(credits.iter().map(|credit| page(&credit.name, true)));
    pages
}

#[cfg(test)]
mod tests;
