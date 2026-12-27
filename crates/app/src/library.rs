//! The backup page and the optimising page: from the engine's [`Library`]
//! to rows and words. Pure, like [`crate::view`].

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use komikdex_core::engine::{
    BackupScope, Estimate, KOMIKDEX, Library, LibraryJob, LibraryJobKind, LibraryJobState,
    LibraryManga, MangaKey, OptimizeFormat, OptimizeSettings, OptimizedChapter, RepairState,
    Request, SampleSide, Sends, Site, SiteId,
};

use crate::eta;
use crate::view::size_words;
use crate::when::{self, Clock};
use crate::{JobView, LibraryState, MangaRow, PresetRow, RecentRow};

pub const BACKUP: i32 = 1;
pub const SLIM: i32 = 2;

/// A list longer than this gets a search field.
const SEARCHABLE: usize = 12;

/// What was chosen on the two pages, kept while the app runs.
#[derive(Default)]
pub struct Choices {
    /// What "Simpan" is of.
    pub scope: BackupScope,
    /// That of the last backup, for trying again.
    pub last_scope: BackupScope,
    /// Backup starts with every manga ticked.
    unticked: HashSet<String>,
    /// Making images smaller starts with none ticked.
    ticked: HashSet<String>,
    /// Backup, then smaller images.
    pub search: [String; 2],
    pub failures_open: [bool; 2],
    /// The mangas of the last job of each page, for trying again.
    pub last: [Vec<MangaKey>; 2],
}

/// Names a manga of any site in a list.
pub fn row_key(manga: &LibraryManga) -> String {
    format!("{}/{}", manga.site, manga.id)
}

pub fn manga_key(row: &str) -> Option<MangaKey> {
    let (site, id) = row.split_once('/')?;
    Some(MangaKey {
        site: site.parse().ok()?,
        id: id.into(),
    })
}

/// The site of a manga, where there is more than one.
pub fn site_of<'a>(manga: &LibraryManga, sites: &'a [Site]) -> Option<&'a str> {
    let site = sites.iter().find(|site| site.id == manga.site)?;
    (sites.len() > 1).then_some(&site.name)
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

    fn shown(&self, page: i32, manga: &LibraryManga, sites: &[Site]) -> bool {
        let typed = self.search[index(page)].trim().to_lowercase();
        let site = site_of(manga, sites).unwrap_or_default();
        [&*manga.title, site]
            .iter()
            .any(|t| t.to_lowercase().contains(&typed))
    }
}

/// Where the choices stand in the window.
pub const SCOPES: [BackupScope; 3] = [BackupScope::Mine, BackupScope::All, BackupScope::Chosen];

pub const NO_GROUPS_THERE: &str =
    "Situs WordPress tidak punya grup, jadi tidak ada yang dicadangkan dari sana.";

/// The mangas with chapters of one's own groups, counted by those alone.
fn of_my_groups(library: &Library) -> Vec<LibraryManga> {
    let mut counts: HashMap<(SiteId, &str), (usize, usize)> = HashMap::new();
    for chapter in library.chapters.iter().filter(|c| c.mine) {
        let count = counts.entry((chapter.site, &chapter.manga)).or_default();
        count.0 += 1;
        count.1 += usize::from(chapter.backed_up);
    }
    let counted = library.mangas.iter().filter_map(|manga| {
        let &(chapters, backed_up) = counts.get(&(manga.site, manga.id.as_str()))?;
        Some(LibraryManga {
            chapters,
            backed_up,
            ..manga.clone()
        })
    });
    counted.collect()
}

/// The KomikDex mangas the button for missing files looks at: those listed, and
/// of the ticked kind only the ticked.
pub fn checkable(library: &Library, choices: &Choices) -> Vec<String> {
    let mine = match choices.scope {
        BackupScope::Mine => of_my_groups(library),
        _ => Vec::new(),
    };
    let listed = match choices.scope {
        BackupScope::Mine => &mine,
        _ => &library.mangas,
    };
    let all = choices.scope != BackupScope::Chosen;
    listed
        .iter()
        .filter(|m| m.site == KOMIKDEX && (all || choices.is_ticked(BACKUP, &row_key(m))))
        .map(|m| m.id.clone())
        .collect()
}

/// What the last check for missing files found; empty before there was one.
pub fn repair_words(repair: RepairState) -> String {
    if !repair.checked {
        return String::new();
    }
    if repair.chapters == 0 {
        return "Tidak ada gambar yang hilang.".into();
    }
    let mut words = format!(
        "{} chapter kehilangan {} gambar.",
        repair.chapters, repair.images
    );
    let without = repair.images.saturating_sub(repair.usable);
    if without > 0 {
        words += &format!(" {without} tidak ada di cadangan.");
    }
    words
}

/// What the backup page says of the backup network.
pub struct NetworkPanel {
    pub joined: bool,
    pub title: &'static str,
    pub status: String,
    /// About titles nobody holds; empty when there are none.
    pub missing: String,
    /// Those of them that are not completely saved here.
    pub save: Vec<MangaKey>,
    /// Position in [`SENDS`]; -1 until answered.
    pub sends: i32,
    /// What admins ask for; empty when nothing waits for an answer.
    pub request: String,
}

/// As the backup page lists them.
pub const SENDS: [Sends; 3] = [Sends::Auto, Sends::Ask, Sends::Never];

/// "Admin meminta 20 gambar dari 2 chapter."
pub fn request_words(requests: &[Request]) -> String {
    let images: usize = requests.iter().map(|request| request.images).sum();
    match requests {
        [] => String::new(),
        [one] => format!("Admin meminta {images} gambar dari {}.", one.name),
        many => format!("Admin meminta {images} gambar dari {} chapter.", many.len()),
    }
}

pub fn network(library: &Library, clock: Clock) -> Option<NetworkPanel> {
    let network = library.network.as_ref()?;
    let joined = network.joined == Some(true);
    let status = match network.reported_at {
        _ if !joined => "KomikDex tidak tahu apa yang tersimpan di komputer ini.".into(),
        Some(at) => format!(
            "Laporan terakhir {}: {} chapter.",
            when::words(at, clock.zone),
            network.reported
        ),
        None => "Belum ada yang dilaporkan.".into(),
    };
    let missing = match network.without_copy.len() {
        0 => String::new(),
        n => format!("{n} judul belum punya salinan di siapa pun."),
    };
    let without =
        |manga: &&LibraryManga| manga.site == KOMIKDEX && network.without_copy.contains(&manga.id);
    let save = library.mangas.iter().filter(without);
    let save = save.filter(|manga| self::missing(manga) > 0);
    Some(NetworkPanel {
        joined,
        title: if joined {
            "Jaringan cadangan: ikut"
        } else {
            "Jaringan cadangan: tidak ikut"
        },
        status,
        missing,
        save: save.map(LibraryManga::key).collect(),
        sends: SENDS
            .iter()
            .position(|sends| network.sends == Some(*sends))
            .map_or(-1, |at| at as i32),
        request: request_words(&network.requests),
    })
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
    /// Smaller images: "56 manga lain tidak punya …".
    pub light: String,
    /// What the main button starts.
    pub start: Vec<MangaKey>,
    /// Images behind the main button.
    pub images: usize,
    /// Smaller images: nothing is listed, but the strongest method was not tried.
    pub stronger: bool,
}

fn missing(manga: &LibraryManga) -> usize {
    manga.chapters.saturating_sub(manga.backed_up)
}

fn fill_rows(
    view: &mut PageView,
    page: i32,
    mangas: &[&LibraryManga],
    choices: &Choices,
    sites: &[Site],
    note: impl Fn(&LibraryManga) -> String,
) {
    view.searchable = mangas.len() > SEARCHABLE;
    view.rows = mangas
        .iter()
        .filter(|manga| !view.searchable || choices.shown(page, manga, sites))
        .map(|manga| {
            let key = row_key(manga);
            MangaRow {
                ticked: choices.is_ticked(page, &key),
                key: key.into(),
                title: manga.title.as_str().into(),
                note: note(manga).into(),
                done: page == BACKUP && missing(manga) == 0,
            }
        })
        .collect();
    view.all = !view.rows.is_empty() && view.rows.iter().all(|row| row.ticked);
    if view.rows.is_empty() && !mangas.is_empty() {
        view.empty = "Tidak ketemu. Coba kata lain.";
    }
}

pub fn backup(library: &Library, choices: &Choices, sites: &[Site]) -> PageView {
    let mut view = PageView::default();
    let chosen = choices.scope == BackupScope::Chosen;
    let mine = match choices.scope {
        BackupScope::Mine => of_my_groups(library),
        _ => Vec::new(),
    };
    // Incomplete ones first; the titles are already in order.
    let mut mangas: Vec<&LibraryManga> = match choices.scope {
        BackupScope::Mine => mine.iter().collect(),
        _ => library.mangas.iter().collect(),
    };
    mangas.sort_by_key(|manga| missing(manga) == 0);
    fill_rows(&mut view, BACKUP, &mangas, choices, sites, |manga| {
        let state = match missing(manga) {
            0 => "Lengkap".to_string(),
            n if n == manga.chapters => "Belum tersimpan".to_string(),
            n => format!("{n} chapter belum tersimpan"),
        };
        match site_of(manga, sites) {
            Some(site) => format!("{site} · {state}"),
            None => state,
        }
    });

    let total: usize = mangas.iter().map(|manga| manga.chapters).sum();
    let left: usize = mangas.iter().map(|manga| missing(manga)).sum();
    if choices.scope == BackupScope::Mine && sites.iter().any(|site| site.wordpress) {
        view.hint = NO_GROUPS_THERE;
    }
    if total == 0 {
        view.empty = match choices.scope {
            BackupScope::Mine => "Belum ada chapter dari grupmu di situs.",
            _ => "Belum ada chapter di situs.",
        };
        view.button = "Simpan".into();
        return view;
    }
    view.summary = format!("{} dari {total} chapter sudah tersimpan", total - left);
    let wanted: Vec<&&LibraryManga> = mangas
        .iter()
        .filter(|m| missing(m) > 0 && (!chosen || choices.is_ticked(BACKUP, &row_key(m))))
        .filter(|m| {
            // Such a site is left out until the app is updated.
            let site = sites.iter().find(|site| site.id == m.site);
            site.is_none_or(|site| site.outdated.is_none())
        })
        .collect();
    let count: usize = wanted.iter().map(|manga| missing(manga)).sum();
    view.start = wanted.iter().map(|manga| manga.key()).collect();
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
    let listed = || library.mangas.iter().filter(|m| m.site == KOMIKDEX);
    let count = listed().count();
    let mut mangas: Vec<&LibraryManga> = listed().filter(|m| m.heavy_pages > 0).collect();
    mangas.sort_by_key(|manga| std::cmp::Reverse(manga.heavy_pages));
    fill_rows(&mut view, SLIM, &mangas, choices, &[], |manga| {
        format!("{} gambar JPG/PNG", manga.heavy_pages)
    });

    view.button = "Analisis gambar".into();
    if mangas.is_empty() {
        view.empty = if count == 0 {
            "Belum ada chapter di situs."
        } else {
            "Semua gambar sudah WebP atau sudah pernah dicoba."
        };
        // Pages the last method left alone may still do with a stronger one.
        view.stronger = count > 0 && library.settings != PRESETS[0].1;
        return view;
    }
    let light = count - mangas.len();
    if light > 0 {
        view.light = format!("{light} manga lain tidak punya gambar yang perlu dioptimalkan");
    }
    for manga in &mangas {
        if choices.is_ticked(SLIM, &row_key(manga)) {
            view.images += manga.heavy_pages;
            view.start.push(manga.key());
        }
    }
    if view.images > 0 {
        view.button = format!("Analisis {} gambar", view.images);
        view.hint = "Bandingkan dulu hasil tiap metode. Gambar di situs belum berubah.";
    } else {
        view.hint = "Centang dulu manga yang mau dianalisis.";
    }
    view
}

/// The widths offered in the settings; 0 is the website's own limit.
pub const WIDTHS: [u32; 4] = [0, 2000, 1600, 1200];
pub const SAVINGS: [u8; 3] = [10, 25, 40];
/// Shades of gray offered for black and white pages; 0 leaves them alone.
pub const GRAYS: [u16; 5] = [0, 256, 32, 16, 8];

/// The ready-made choices, from the smallest files to the best pictures.
pub const PRESETS: [(&str, OptimizeSettings); 3] = [
    (
        "Agresif",
        OptimizeSettings {
            format: OptimizeFormat::Webp,
            quality: 65,
            grays: 16,
            max_width: 1600,
            min_saving: 10,
        },
    ),
    (
        "Seimbang",
        OptimizeSettings {
            format: OptimizeFormat::Webp,
            quality: 82,
            grays: 32,
            max_width: 0,
            min_saving: 25,
        },
    ),
    (
        "Kualitas",
        OptimizeSettings {
            format: OptimizeFormat::Webp,
            quality: 90,
            grays: 0,
            max_width: 0,
            min_saving: 25,
        },
    ),
];

pub fn preset_of(settings: &OptimizeSettings) -> Option<usize> {
    PRESETS.iter().position(|(_, preset)| preset == settings)
}

/// How alike a page has to stay before a method is recommended. Judged by eye on
/// scanned and digital pages: from here on only a magnified page shows a
/// difference, and well below it screentones turn to plain gray.
const ALIKE: u16 = 950;
const SAME: u16 = 980;
/// Percent saved below which optimising is hardly worth it.
const WORTH: u64 = 3;
/// Percent of the old size that a gentler method may give away.
const CLOSE: u64 = 5;

/// The analysis of `mangas`, or a busy one while the engine still has another.
pub fn analysis(library: &Library, mangas: &[String]) -> Estimate {
    if library.estimate.mangas == mangas {
        return library.estimate.clone();
    }
    Estimate {
        busy: true,
        ..Default::default()
    }
}

fn saved_percent(estimate: &Estimate, method: usize) -> u64 {
    let after = estimate
        .after
        .get(method)
        .copied()
        .unwrap_or(estimate.before);
    estimate.before.saturating_sub(after) * 100 / estimate.before.max(1)
}

fn stays_alike(estimate: &Estimate, method: usize) -> bool {
    estimate.likeness.get(method).is_some_and(|l| *l >= ALIKE)
}

/// The smallest result that still looks like the old pages, or a gentler method
/// that comes close to it. `None` when no method is good.
pub fn recommended(estimate: &Estimate) -> Option<usize> {
    if estimate.busy || estimate.sampled == 0 {
        return None;
    }
    let good = |i: &usize| saved_percent(estimate, *i) >= WORTH && stays_alike(estimate, *i);
    let good: Vec<usize> = (0..PRESETS.len()).filter(good).collect();
    let best = good.iter().map(|i| saved_percent(estimate, *i)).max()?;
    good.into_iter()
        .rfind(|i| saved_percent(estimate, *i) + CLOSE >= best)
}

/// What each method would leave and how it would look.
pub fn preset_rows(estimate: &Estimate) -> Vec<PresetRow> {
    let notes = [
        "File paling kecil, lebar maksimal 1600 px",
        "Ukuran file dan ketajaman sama-sama dijaga",
        "Paling dekat dengan aslinya",
    ];
    let best = recommended(estimate);
    let row = |(i, note): (usize, &str)| {
        let mut row = PresetRow {
            name: PRESETS[i].0.into(),
            note: note.into(),
            recommended: best == Some(i),
            ..Default::default()
        };
        if estimate.busy {
            row.gain = "Menghitung…".into();
        } else if let (Some(&after), Some(&likeness)) =
            (estimate.after.get(i), estimate.likeness.get(i))
        {
            let percent = saved_percent(estimate, i);
            if percent == 0 {
                row.gain = "Hampir tidak hemat".into();
                return row;
            }
            row.gain = format!("Hemat {percent}%").into();
            row.size = format!("{} jadi {}", size_words(estimate.before), size_words(after)).into();
            row.note = match likeness {
                SAME.. => "Nyaris sama dengan aslinya",
                ALIKE.. => "Bedanya baru kelihatan kalau diperbesar",
                _ => "Arsir dan garis halus berkurang",
            }
            .into();
        }
        row
    };
    notes.into_iter().enumerate().map(row).collect()
}

/// Which method suits the pages looked at, and why.
pub fn advice(estimate: &Estimate) -> String {
    if let Some(error) = &estimate.error {
        return format!("Analisisnya gagal. {error}");
    }
    if estimate.busy || estimate.sampled == 0 {
        return "Memeriksa beberapa halaman contoh…".into();
    }
    let saved = |i: &usize| saved_percent(estimate, *i);
    let smallest = (0..PRESETS.len()).rev().max_by_key(saved).unwrap_or(0);
    let words = match recommended(estimate) {
        _ if saved(&smallest) < WORTH => {
            "Gambarnya sudah kecil. Dioptimalkan pun hampir tidak berubah.".to_string()
        }
        None => "Hasilnya lebih kecil, tetapi detail halusnya berkurang. \
                 Periksa contohnya sebelum lanjut."
            .to_string(),
        Some(best) => {
            let name = PRESETS[best].0;
            let other = PRESETS[smallest].0;
            let why = if best == smallest {
                "filenya paling kecil dan detail gambarnya tetap terjaga".to_string()
            } else if stays_alike(estimate, smallest) {
                format!("ukurannya hampir sekecil {other}, gambarnya lebih dekat ke aslinya")
            } else {
                format!("{other} memang lebih kecil, tetapi detail halusnya ikut hilang")
            };
            format!("{name} paling cocok: {why}.")
        }
    };
    format!("{words} Dihitung dari {} halaman contoh.", estimate.sampled)
}

/// Which mangas are analysed, such as "Frieren, 812 gambar".
pub fn subject(library: &Library, mangas: &[String]) -> String {
    let of: Vec<_> = library
        .mangas
        .iter()
        .filter(|m| m.site == KOMIKDEX && mangas.contains(&m.id))
        .collect();
    let pages: usize = of.iter().map(|m| m.heavy_pages).sum();
    match &of[..] {
        [manga] => format!("{}, {pages} gambar", manga.title),
        many => format!("{} manga, {pages} gambar", many.len()),
    }
}

pub fn grays_words(grays: u16) -> String {
    match grays {
        0 => "Asli".into(),
        grays => grays.to_string(),
    }
}

pub fn width_words(width: u32) -> String {
    match width {
        0 => "Asli".into(),
        width => format!("{width} px"),
    }
}

/// The size of one side of a sample. `before` is the size it is compared with.
pub fn side_words(side: &SampleSide, before: Option<u64>) -> String {
    let size = size_words(side.bytes);
    let gain = match before {
        None => String::new(),
        Some(before) if side.bytes <= before => {
            format!(", hemat {}%", (before - side.bytes) * 100 / before.max(1))
        }
        Some(_) => ", malah lebih besar".into(),
    };
    format!("{size}{gain}\n{} × {} px", side.width, side.height)
}

pub fn running(job: &LibraryJob) -> bool {
    matches!(
        job.state,
        LibraryJobState::Running | LibraryJobState::Waiting(_)
    )
}

/// How much of a job is done. Pages that could not be had are never counted, so
/// a finished job is full whatever they say.
pub fn progress(job: &LibraryJob) -> f32 {
    if job.state == LibraryJobState::Finished {
        return 1.0;
    }
    let (done, left) = work(job);
    done as f32 / (done + left).max(1) as f32
}

/// Work done and left. A page that only has to be sent counts for most of its
/// work, or a chapter would seem to do nothing until all its pages are there.
pub fn work(job: &LibraryJob) -> (u64, u64) {
    const PAGE: usize = 5;
    const READY: usize = 4;
    let (done, total) = match job.pages_total {
        0 => (job.chapters_done * PAGE, job.chapters_total * PAGE),
        pages => (
            job.pages_done * PAGE + job.steps.ready * READY,
            pages * PAGE,
        ),
    };
    let done = done.min(total);
    (done as u64, (total - done) as u64)
}

/// Such as "Sekarang mengunduh 4, memperkecil 7, mengirim 12 halaman".
fn steps_words(job: &LibraryJob) -> String {
    let steps = &job.steps;
    let parts: Vec<String> = [
        (steps.fetching, "mengunduh"),
        (steps.converting, "memperkecil"),
        (steps.sending, "mengirim"),
    ]
    .iter()
    .filter(|(pages, _)| *pages > 0)
    .map(|(pages, doing)| format!("{doing} {pages}"))
    .collect();
    if parts.is_empty() {
        return String::new();
    }
    format!("Sekarang {} halaman", parts.join(", "))
}

/// `remaining` is how much longer it takes, once that can be told.
pub fn job_view(
    job: &LibraryJob,
    expanded: bool,
    can_retry: bool,
    remaining: Option<Duration>,
) -> JobView {
    let (doing, done_word) = match job.kind {
        LibraryJobKind::Check => ("Memeriksa", "diperiksa"),
        LibraryJobKind::Repair => ("Memulihkan", "diproses"),
        LibraryJobKind::Backup => ("Menyimpan", "tersimpan"),
        LibraryJobKind::Optimize => ("Mengoptimalkan", "dioptimalkan"),
    };
    let running = running(job);
    let failed_sites = job.failures.iter().filter(|f| f.site).count();
    let failed_chapters = job.failures.len() - failed_sites;
    // Right whether or not the engine counts failed chapters as done.
    let succeeded = job
        .chapters_done
        .min(job.chapters_total.saturating_sub(failed_chapters));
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
            "{} dari {} halaman ({}%)",
            job.pages_done,
            job.pages_total,
            (progress(job) * 100.0) as u32
        ));
    }
    if job.bytes > 0 {
        let size = size_words(job.bytes);
        amount.push(match job.kind {
            LibraryJobKind::Backup => format!("{size} disalin"),
            LibraryJobKind::Check | LibraryJobKind::Repair => format!("{size} dikirim"),
            LibraryJobKind::Optimize if amount.is_empty() => format!("Hemat {size}"),
            LibraryJobKind::Optimize => format!("hemat {size}"),
        });
    }
    if job.state == LibraryJobState::Running {
        amount.push(match remaining {
            Some(left) => format!("sisa {}", eta::in_words(left)),
            None => "menghitung sisa waktu…".into(),
        });
    }
    let steps = match job.state {
        LibraryJobState::Running => steps_words(job),
        _ => String::new(),
    };
    let failed = match (failed_chapters, failed_sites) {
        (0, 0) => String::new(),
        (n, 0) => format!("{n} chapter gagal"),
        (0, n) => format!("{n} situs gagal"),
        (chapters, sites) => format!("{chapters} chapter dan {sites} situs gagal"),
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
        steps: steps.into(),
        amount: amount.join(", ").into(),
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
                heading: chapter.manga.as_str().into(),
                sub: format!(
                    "Chapter {}, hemat {}",
                    chapter.number,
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

/// The library work that signing out of this site would interrupt.
pub fn at_work_on(library: &Library, site: SiteId) -> Option<&'static str> {
    let on = match &library.job {
        Some(job) if running(job) => job.sites.contains(&site),
        _ => site == KOMIKDEX,
    };
    at_work(library).filter(|_| on)
}

/// The library work that leaving would interrupt, in words.
pub fn at_work(library: &Library) -> Option<&'static str> {
    match &library.job {
        Some(job) if running(job) => Some(match job.kind {
            LibraryJobKind::Backup => "cadangan yang sedang disimpan",
            LibraryJobKind::Check => "pemeriksaan gambar yang sedang berjalan",
            LibraryJobKind::Repair => "gambar yang sedang dipulihkan",
            LibraryJobKind::Optimize => "gambar yang sedang dioptimalkan",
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
