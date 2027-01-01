use super::*;

#[track_caller]
fn check(folder: &str, parents: &[&str], series: &str, number: &str, title: &str) {
    let parsed = parse(folder, parents);
    assert_eq!(
        (
            parsed.series.as_str(),
            parsed.number.as_str(),
            parsed.title.as_str()
        ),
        (series, number, title),
        "folder {folder:?} in {parents:?}"
    );
}

#[test]
fn chapter_words_and_bare_numbers() {
    let parents = ["Judul Manga", "Downloads"];
    for (folder, number) in [
        ("Chapter 12", "12"),
        ("Ch.12.5", "12.5"),
        ("ch-012", "12"),
        ("c012", "12"),
        ("012", "12"),
        ("12", "12"),
        ("0", "0"),
        ("Vol.3 Ch.12", "12"),
        ("v03 c012", "12"),
        ("Bab 7", "7"),
        ("Eps 7", "7"),
        ("Episode 7", "7"),
        ("Chapter 12 (v2)", "12"),
        ("Chapter 12v2", "12"),
        ("Chapter 10,5", "10.5"),
        ("Chapter 12 END", "12"),
        ("#12", "12"),
        ("Season 2 Chapter 5", "5"),
        ("12 [1080p]", "12"),
    ] {
        check(folder, &parents, "Judul Manga", number, "");
    }
}

#[test]
fn series_in_the_folder_name() {
    for (folder, series, number) in [
        ("[Group] Judul Manga - 12 [1080p]", "Judul Manga", "12"),
        ("Judul_Manga_ch12", "Judul Manga", "12"),
        ("Judul Manga 12", "Judul Manga", "12"),
        ("Judul Manga Chapter 12 END", "Judul Manga", "12"),
        ("One Punch Man 150", "One Punch Man", "150"),
        ("86 - 12", "86", "12"),
        ("Judul.Manga.Ch.3", "Judul Manga", "3"),
        ("Judul Manga Vol 2 Chapter 9", "Judul Manga", "9"),
        ("Judul Manga S2 - 04", "Judul Manga S2", "4"),
        ("3-gatsu no Lion 12", "3-gatsu no Lion", "12"),
    ] {
        check(folder, &["Downloads"], series, number, "");
    }
}

#[test]
fn titles_only_after_the_number() {
    let parents = ["Judul Manga"];
    check("12 - Awal Mula", &parents, "Judul Manga", "12", "Awal Mula");
    check("012 Awal Mula", &parents, "Judul Manga", "12", "Awal Mula");
    check(
        "Volume 3 Chapter 12 - Judul",
        &parents,
        "Judul Manga",
        "12",
        "Judul",
    );
    check("Ch 5: Pulang", &parents, "Judul Manga", "5", "Pulang");
    check(
        "Chapter 12 - Akhir (Part 2)",
        &parents,
        "Judul Manga",
        "12",
        "Akhir (Part 2)",
    );
}

#[test]
fn the_parent_names_the_series() {
    check("Ch 5", &["Mob Psycho 100"], "Mob Psycho 100", "5", "");
    check(
        "Mob Psycho 100 - 5",
        &["Mob Psycho 100"],
        "Mob Psycho 100",
        "5",
        "",
    );
    check(
        "Mob Psycho 100",
        &["Mob Psycho 100"],
        "Mob Psycho 100",
        "",
        "",
    );
    check("Ch 1", &["raw", "Judul", "Manga"], "Judul", "1", "");
    check("Ch 1", &["Vol 2", "Judul"], "Judul", "1", "");
    check("Ch 1", &["[Group] Judul [Digital]"], "Judul", "1", "");
}

#[test]
fn generic_parents_do_not_name_a_series() {
    for parents in [
        &["Downloads", "budi"][..],
        &["Desktop"],
        &["raw", "Downloads"],
        &["komik"],
        &["Manga"],
        &["D:"],
        &["D:\\"],
        &["budi", "Users"],
        &[],
    ] {
        check("Ch 3", parents, "", "3", "");
    }
}

#[test]
fn unclear_names_leave_the_number_empty() {
    let parents = ["Judul"];
    for folder in [
        "Extra",
        "Omake",
        "Prolog",
        "Extra 2",
        "Omake - 1",
        "Vol 3",
        "Volume 3",
        "Chapter 12-13",
        "012-013",
        "2024-01-05",
        "Side Story",
        "Chapter Extra",
    ] {
        let parsed = parse(folder, &parents);
        assert_eq!(parsed.number, "", "{folder:?}");
        assert_eq!(parsed.title, "", "{folder:?}");
        assert_eq!(parsed.series, "Judul", "{folder:?}");
    }
}

#[test]
fn numbers_inside_a_name_are_not_chapters() {
    for folder in [
        "3 Gatsu no Lion",
        "20th Century Boys",
        "100 Hari Mencintaimu",
        "Kisah 100 Hari",
        "Judul Part 2",
        "MI6",
    ] {
        check(folder, &["Downloads"], folder, "", "");
    }
    check("Judul Extra 2", &["Downloads"], "Judul", "", "");
}

#[test]
fn odd_input_does_not_panic() {
    for folder in [
        "",
        " ",
        "[]",
        "(((",
        "]]] 12",
        "ch",
        "...",
        "é12",
        "１２",
        "第12話",
        "9999999999999999999999",
        "-",
    ] {
        parse(folder, &["", "("]);
    }
}

#[test]
fn normalised_titles_ignore_case_punctuation_and_accents() {
    assert_eq!(normalise("Pokémon: Adventures!"), "pokemonadventures");
    assert_eq!(normalise("  One-Punch   Man "), normalise("one punch man"));
    assert_ne!(normalise("Judul 2"), normalise("Judul"));
    assert_eq!(normalise("!!!"), "");
}

/// Copied unchanged between the KomikDex repositories.
const SHARED: &str = include_str!("../../../../../shared/folder-names.json");

#[test]
fn shared_folder_name_cases() {
    #[derive(serde::Deserialize)]
    struct File {
        cases: Vec<Case>,
    }
    #[derive(serde::Deserialize)]
    struct Case {
        folder: String,
        parents: Vec<String>,
        series: String,
        number: String,
        title: String,
    }
    let File { cases } = serde_json::from_str(SHARED).unwrap();
    assert!(!cases.is_empty());
    let failed: Vec<String> = cases
        .into_iter()
        .filter_map(|case| {
            let parents: Vec<&str> = case.parents.iter().map(String::as_str).collect();
            let got = parse(&case.folder, &parents);
            let want = Parsed {
                series: case.series,
                number: case.number,
                title: case.title,
            };
            (got != want).then(|| {
                format!(
                    "folder {:?} in {parents:?}: got {got:?}, want {want:?}",
                    case.folder
                )
            })
        })
        .collect();
    assert!(
        failed.is_empty(),
        "folder-names.json:\n{}",
        failed.join("\n")
    );
}
