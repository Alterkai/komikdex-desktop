use super::*;
use std::fs;

fn folder(names: &[&str]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for name in names {
        fs::write(dir.path().join(name), b"x").unwrap();
    }
    dir
}

fn names(list: &PageList) -> Vec<&str> {
    list.pages.iter().map(|p| p.name.as_str()).collect()
}

#[test]
fn sorts_naturally_and_ignores_case() {
    let dir = folder(&["10.jpg", "2.PNG", "1.webp", "Page 3.jpeg", "page 12.jpg"]);
    let list = list_pages(dir.path()).unwrap();
    assert_eq!(
        names(&list),
        ["1.webp", "2.PNG", "10.jpg", "Page 3.jpeg", "page 12.jpg"]
    );
}

#[test]
fn zero_padding_has_a_stable_order() {
    let dir = folder(&["1.jpg", "001.jpg", "002.jpg", "01.jpg"]);
    let list = list_pages(dir.path()).unwrap();
    assert_eq!(names(&list), ["001.jpg", "01.jpg", "1.jpg", "002.jpg"]);
}

#[test]
fn skips_junk_silently_and_warns_about_unsupported_files() {
    let dir = folder(&[
        "1.jpg",
        ".hidden.jpg",
        "Thumbs.db",
        "desktop.ini",
        "note.txt",
    ]);
    fs::create_dir(dir.path().join("sub")).unwrap();
    fs::write(dir.path().join("sub/2.jpg"), b"x").unwrap();
    let list = list_pages(dir.path()).unwrap();
    assert_eq!(names(&list), ["1.jpg"]);
    assert_eq!(list.warnings.len(), 2);
    assert!(list.warnings.iter().any(|w| w.contains("note.txt")));
    assert!(list.warnings.iter().any(|w| w.contains("sub")));
}

#[test]
fn empty_and_missing_folders_are_errors() {
    let dir = folder(&["a.gif"]);
    assert!(matches!(list_pages(dir.path()), Err(Error::NoPages)));
    assert!(matches!(
        list_pages(&dir.path().join("nope")),
        Err(Error::Folder(_))
    ));
}
