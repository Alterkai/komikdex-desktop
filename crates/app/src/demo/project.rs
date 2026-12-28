//! A made-up project folder.

use std::sync::Arc;

use komikdex_core::engine::{Command, LibraryEntry, Snapshot, Thumb};
use komikdex_core::project::{
    Chapter, Hit, Project, Promo, PromoItem, Stage, Title, TranslationSearch, Version,
};
use komikdex_core::schedule;

const DAY: i64 = 24 * 3600;
const ROOT: &str = "D:\\Manga\\Proyek";
const FRIEREN: &str = "Frieren: Beyond Journey's End";

/// `days` is how long ago each version was changed, the newest first.
fn stage(names: &[(&str, i64)]) -> Stage {
    let version = |&(name, days): &(&str, i64)| Version {
        path: format!("{ROOT}\\{name}").into(),
        name: name.into(),
        modified: schedule::now() - days * DAY,
        size: 0,
        files: 20,
    };
    Stage {
        versions: names.iter().map(version).collect(),
        chosen: None,
    }
}

/// `there` counts the versions of each step.
fn chapter(title: &str, number: u32, there: [usize; 4]) -> Chapter {
    let name = format!("Chapter {number}");
    let of = |step: usize, names: [&str; 2]| {
        let names = names.map(|name| match step {
            1 => format!("{title} {number} - {name}.docx"),
            _ => format!("{name} {number}"),
        });
        let names: Vec<(&str, i64)> = names.iter().map(|n| (n.as_str(), 6)).collect();
        stage(&names[..there[step]])
    };
    Chapter {
        key: number.to_string(),
        number: number.to_string(),
        folder: format!("{ROOT}\\{title}\\{name}").into(),
        name,
        raw: of(0, ["Raw", "Raw HD"]),
        translation: of(1, ["Terjemahan v2", "Terjemahan"]),
        clean: of(2, ["Clean", "Clean baru"]),
        done: of(3, ["Hasil jadi", "Hasil revisi"]),
    }
}

fn title(name: &str, chapters: &[(u32, [usize; 4])]) -> Title {
    Title {
        name: name.into(),
        folder: format!("{ROOT}\\{name}").into(),
        chapters: chapters
            .iter()
            .map(|&(n, there)| chapter(name, n, there))
            .collect(),
        notes: Vec::new(),
    }
}

fn titles() -> Vec<Title> {
    vec![
        title("Blue Period", &[(12, [1, 0, 1, 0]), (11, [1, 0, 0, 0])]),
        title("Dungeon Meshi", &[(98, [1, 1, 1, 1]), (97, [1, 1, 1, 1])]),
        title(
            FRIEREN,
            &[
                (146, [1, 0, 0, 0]),
                (145, [1, 1, 0, 0]),
                (144, [1, 2, 1, 0]),
                (143, [1, 1, 1, 1]),
                (142, [1, 1, 1, 1]),
                (141, [1, 1, 1, 1]),
            ],
        ),
        title("Vinland Saga", &[(209, [1, 1, 0, 0]), (208, [1, 1, 1, 0])]),
        title("Witch Hat Atelier", &[(80, [1, 1, 1, 2])]),
        title("Yotsuba&!", &[]),
    ]
}

fn hit(chapter: &str, file: &str, line: &str, days: i64, old: bool) -> Hit {
    Hit {
        path: format!("{ROOT}\\{FRIEREN}\\{chapter}\\{file}").into(),
        file: file.into(),
        title: FRIEREN.into(),
        chapter: chapter.into(),
        line: line.into(),
        modified: schedule::now() - days * DAY,
        old,
        text: (!file.ends_with(".doc")).then(|| line.into()),
    }
}

fn hits() -> Vec<Hit> {
    vec![
        hit(
            "Chapter 145",
            "TL ch145 final.docx",
            "Himmel: Itu janji kita, kan? Lima puluh tahun lagi.",
            2,
            false,
        ),
        hit(
            "Chapter 144",
            "144 - terjemahan v2.docx",
            "Aku masih ingat janji Himmel di desa itu.",
            6,
            false,
        ),
        hit(
            "Chapter 144",
            "144 - terjemahan.docx",
            "Aku ingat Himmel pernah berjanji di desa itu.",
            9,
            true,
        ),
        hit(
            "Chapter 121",
            "frieren_121.txt",
            "Himmel menepati janjinya sampai akhir.",
            95,
            false,
        ),
        hit("Chapter 98", "himmel janji 98.doc", "", 400, false),
    ]
}

fn picture(rgb: [u8; 3]) -> Option<Thumb> {
    let (width, height) = (72u32, 100u32);
    let pixel = |at: u32| {
        let (x, y) = (at % width, at / width);
        let bar = (12..60).contains(&x) && [30..38, 46..50, 56..60].iter().any(|r| r.contains(&y));
        if bar { [250; 3] } else { rgb }
    };
    Some(Thumb {
        width,
        height,
        pixels: Arc::new((0..width * height).flat_map(pixel).collect()),
    })
}

fn promos() -> Vec<PromoItem> {
    let item = |id, name: &str, rgb| PromoItem {
        promo: Promo {
            id,
            name: name.into(),
            file: String::new(),
            on: true,
            credit: false,
            titles: None,
            until: None,
        },
        thumb: picture(rgb),
    };
    let mut promos = vec![
        item(1, "Gabung Discord", [88, 101, 242]),
        item(2, "Kredit staf", [60, 60, 66]),
        item(3, "Loker typesetter", [190, 80, 60]),
    ];
    promos[1].promo.credit = true;
    promos[2].promo.titles = Some(vec![FRIEREN.into()]);
    promos[2].promo.until = Some(schedule::now() + 34 * DAY);
    promos
}

pub fn fill(snapshot: &mut Snapshot, name: &str) {
    if !name.starts_with("project") || name == "project-empty" {
        return;
    }
    snapshot.library = super::library_scene("backup-list");
    for number in [141.0, 142.0] {
        let manga = super::manga(FRIEREN).id;
        Arc::make_mut(&mut snapshot.library.chapters).push(LibraryEntry {
            manga,
            number,
            mine: true,
            ..Default::default()
        });
    }
    let titles = titles();
    let mut listed = super::draft(1, "Dungeon Meshi", "98", 24);
    listed.folder = titles[1].chapters[0].done.versions[0].path.clone();
    if name == "project" {
        snapshot.drafts = vec![listed];
    }
    snapshot.project = Project {
        folder: Some(ROOT.into()),
        titles: Arc::new(titles),
        search: TranslationSearch {
            query: "himmel janji".into(),
            total: 5,
            hits: Arc::new(hits()),
            ..Default::default()
        },
        promos: promos(),
        ..Default::default()
    };
}

pub fn apply(project: &mut Project, command: Command) {
    match command {
        Command::SetProjectFolder(folder) => {
            project.folder = Some(folder);
            project.titles = Arc::new(titles());
            project.promos = promos();
        }
        Command::HideProject(hidden) => project.hidden = hidden,
        Command::PickVersion {
            title,
            chapter,
            kind,
            path,
        } => {
            let titles = Arc::make_mut(&mut project.titles);
            let title = titles.iter_mut().find(|t| t.folder == title);
            let chapter = title.and_then(|t| t.chapters.iter_mut().find(|c| c.key == chapter));
            if let Some(chapter) = chapter {
                use komikdex_core::project::StageKind;
                let stage = match kind {
                    StageKind::Raw => &mut chapter.raw,
                    StageKind::Translation => &mut chapter.translation,
                    StageKind::Clean => &mut chapter.clean,
                    StageKind::Done => &mut chapter.done,
                };
                stage.chosen = stage.versions.iter().position(|v| v.path == path);
            }
        }
        Command::SearchTranslations { query, title } => {
            let words = query.to_lowercase();
            let mut found = hits();
            found.retain(|hit| {
                let text = format!("{} {} {}", hit.file, hit.chapter, hit.line).to_lowercase();
                words.split_whitespace().all(|word| text.contains(word))
                    && title.as_ref().is_none_or(|title| hit.title == *title)
            });
            project.search = TranslationSearch {
                query,
                title,
                busy: false,
                total: found.len(),
                hits: Arc::new(found),
            };
        }
        Command::SetPromo(promo) => {
            let mut promos = project.promos.iter_mut();
            if let Some(item) = promos.find(|item| item.promo.id == promo.id) {
                item.promo = promo;
            }
        }
        Command::RemovePromo(id) => project.promos.retain(|item| item.promo.id != id),
        Command::SetPlacement(placement) => project.placement = placement,
        _ => {}
    }
}
