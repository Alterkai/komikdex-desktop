use super::*;

/// Files by path, written one after the other.
fn project(files: &[&str]) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    for (n, file) in files.iter().enumerate() {
        let path = root.path().join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let file = std::fs::File::create(path).unwrap();
        let at = UNIX_EPOCH + std::time::Duration::from_secs(1000 + n as u64);
        file.set_modified(at).unwrap();
    }
    root
}

/// Each chapter as "name: raw tl clean done", counting versions.
fn told(title: &Title) -> Vec<String> {
    let of = |c: &Chapter| {
        let counts = StageKind::ALL.map(|kind| c.stage(kind).versions.len().to_string());
        format!("{}: {}", c.name, counts.join(" "))
    };
    title.chapters.iter().map(of).collect()
}

fn only(files: &[&str]) -> Title {
    let root = project(files);
    let mut titles = read(root.path()).unwrap();
    assert_eq!(titles.len(), 1, "{titles:?}");
    titles.remove(0)
}

#[test]
fn a_folder_per_chapter() {
    let title = only(&[
        "Frieren/Chapter 145/Raw/001.jpg",
        "Frieren/Chapter 145/Raw/002.jpg",
        "Frieren/Chapter 145/TL ch145 final.docx",
        "Frieren/Chapter 145/Clean/001.psd",
        "Frieren/Chapter 144/raw/1.png",
        "Frieren/Chapter 144/144 - terjemahan.docx",
        "Frieren/Chapter 144/144 - terjemahan v2.docx",
        "Frieren/Chapter 144/Hasil jadi/1.png",
        "Frieren/Chapter 143/001.jpg",
        "Frieren/cover.jpg",
        "Frieren/nama tokoh.txt",
    ]);
    assert_eq!(title.name, "Frieren");
    assert_eq!(
        told(&title),
        [
            "Chapter 145: 1 1 1 0",
            "Chapter 144: 1 2 0 1",
            "Chapter 143: 0 0 0 1"
        ]
    );
    let raw = &title.chapters[0].raw.versions[0];
    assert_eq!((raw.files, raw.name.as_str()), (2, "Chapter 145/Raw"));
    // The newest first, and none counts until one is chosen.
    let tl = &title.chapters[1].translation;
    assert_eq!(tl.versions[0].name, "144 - terjemahan v2.docx");
    assert_eq!(tl.current(), None);
    assert_eq!(title.notes[0].name, "nama tokoh.txt");
}

#[test]
fn a_folder_per_step() {
    let title = only(&[
        "Dungeon Meshi/01 Raw/Ch 12/1.jpg",
        "Dungeon Meshi/02 TL/ch12.docx",
        "Dungeon Meshi/02 TL/dungeon meshi 13.txt",
        "Dungeon Meshi/03 Clean/12/1.png",
        "Dungeon Meshi/04 Final/Chapter 12/1.webp",
        "Dungeon Meshi/04 Final/Chapter 12,5/1.webp",
        "Dungeon Meshi/01 Raw/ch 13.zip",
    ]);
    assert_eq!(
        told(&title),
        [
            "Chapter 13: 1 1 0 0",
            "Chapter 12.5: 0 0 0 1",
            "Chapter 12: 1 1 1 1"
        ]
    );
    assert!(title.chapters[2].complete());
}

#[test]
fn names_that_only_look_like_a_step_or_a_number() {
    let title = only(&[
        "Final Fantasy/Chapter 7 - Final Battle/1.jpg",
        "Final Fantasy/Chapter 7 - Final Battle/terjemahan final 2.docx",
        "Final Fantasy/Chapter 8 [RAW]/1.jpg",
        "Final Fantasy/Vol 2/Chapter 9/Typeset/1.psd",
        "Final Fantasy/Vol 2/Chapter 9/Typeset/1.jpg",
        "Final Fantasy/Chapter 8 [RAW]/link.txt",
        "Final Fantasy/Omake/Raw/1.jpg",
        "Final Fantasy/Chapter 7 - Final Battle/readme.txt",
    ]);
    assert_eq!(
        told(&title),
        [
            "Chapter 9: 0 0 0 1",
            "Chapter 8: 1 0 0 0",
            "Chapter 7: 0 1 0 1",
            "Omake: 1 0 0 0"
        ]
    );
}

#[test]
fn shelves_and_a_project_folder_that_is_a_title() {
    let root = project(&[
        "Ongoing/A/Ch 1/1.jpg",
        "Ongoing/B/Raw/Ch 2/1.jpg",
        "C/Ch 3/1.jpg",
    ]);
    let titles = read(root.path()).unwrap();
    let names: Vec<&str> = titles.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["A", "B", "C"]);

    let root = project(&["Chapter 1/Raw/1.jpg", "Chapter 2/Raw/1.jpg", "cover/1.jpg"]);
    let titles = read(root.path()).unwrap();
    assert_eq!(titles.len(), 1);
    assert!(titles[0].chapters.len() >= 2);
    assert!(read(&root.path().join("no")).is_err());
}

#[test]
fn a_choice_holds_while_its_file_is_there() {
    let root = project(&["A/Ch 1/TL a.txt", "A/Ch 1/TL b.txt"]);
    let mut titles = read(root.path()).unwrap();
    let older = root.path().join("A/Ch 1/TL a.txt");
    let key = pick_key(&titles[0].folder, "1", StageKind::Translation);
    let picks = BTreeMap::from([(key, older.clone())]);
    mark(&mut titles, &picks);
    let stage = &titles[0].chapters[0].translation;
    assert_eq!(stage.current().unwrap().path, older);
    mark(&mut titles, &BTreeMap::new());
    assert_eq!(titles[0].chapters[0].translation.current(), None);
}
