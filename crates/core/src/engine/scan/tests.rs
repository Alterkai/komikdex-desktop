use std::fs;
use std::path::Path;

use super::*;

fn page(dir: &Path, name: &str) {
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join(name), b"12345").unwrap();
}

fn names(result: &Scanned, root: &Path) -> Vec<String> {
    result
        .chapters
        .iter()
        .map(|c| {
            c.folder
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect()
}

#[test]
fn finds_chapters_at_any_level_in_natural_order() {
    let root = tempfile::tempdir().unwrap();
    let base = root.path();
    for dir in ["B/Ch 10", "B/Ch 2", "A/Vol 1/Ch 1", "A/Vol 1/Ch 3"] {
        page(&base.join(dir), "1.jpg");
        page(&base.join(dir), "2.png");
    }
    let result = scan(&[base.to_path_buf()]);
    assert_eq!(
        names(&result, base),
        ["A/Vol 1/Ch 1", "A/Vol 1/Ch 3", "B/Ch 2", "B/Ch 10"]
    );
    assert_eq!(
        (result.chapters[0].pages, result.chapters[0].bytes),
        (2, 10)
    );
    assert!(result.notice.is_none(), "{:?}", result.notice);
}

#[test]
fn a_folder_with_images_and_subfolders_is_a_chapter_too() {
    let root = tempfile::tempdir().unwrap();
    let base = root.path().join("Ch 1");
    page(&base, "1.jpg");
    page(&base.join("Ch 2"), "1.jpg");
    let result = scan(std::slice::from_ref(&base));
    assert_eq!(names(&result, root.path()), ["Ch 1", "Ch 1/Ch 2"]);
    assert!(result.chapters[0].warnings.is_empty());
}

#[test]
fn a_dropped_file_means_its_folder_and_is_listed_once() {
    let root = tempfile::tempdir().unwrap();
    let base = root.path().join("Ch 1");
    page(&base, "1.jpg");
    page(&base, "notes.txt");
    let result = scan(&[base.join("1.jpg"), base.clone(), base.join("notes.txt")]);
    assert_eq!(names(&result, root.path()), ["Ch 1"]);
    assert_eq!(result.chapters[0].warnings.len(), 1);
}

#[test]
fn hidden_folders_are_ignored_and_empty_ones_reported() {
    let root = tempfile::tempdir().unwrap();
    let base = root.path();
    page(&base.join("Ch 1"), "1.jpg");
    page(&base.join(".thumbnails"), "1.jpg");
    page(&base.join("__MACOSX"), "1.jpg");
    fs::create_dir(base.join("Ch 2")).unwrap();
    let result = scan(&[base.to_path_buf()]);
    assert_eq!(names(&result, base), ["Ch 1"]);
    let notice = result.notice.unwrap();
    assert!(notice.contains("Ch 2"), "{notice}");
}

#[test]
fn a_single_dropped_folder_without_images_keeps_its_problem() {
    let root = tempfile::tempdir().unwrap();
    let empty = root.path().join("Ch 1");
    fs::create_dir(&empty).unwrap();
    let missing = root.path().join("Ch 2");
    let result = scan(&[empty, missing]);
    let problems: Vec<_> = result.chapters.iter().map(|c| c.problem).collect();
    assert_eq!(
        problems,
        [Some(Problem::NoPages), Some(Problem::Unreadable)]
    );
}

#[test]
fn stops_three_levels_down() {
    let root = tempfile::tempdir().unwrap();
    let base = root.path();
    page(&base.join("1/2/3"), "1.jpg");
    page(&base.join("a/b/c/d"), "1.jpg");
    assert_eq!(names(&scan(&[base.to_path_buf()]), base), ["1/2/3"]);
}

#[cfg(unix)]
#[test]
fn symlink_loops_end() {
    let root = tempfile::tempdir().unwrap();
    let base = root.path();
    page(&base.join("Ch 1"), "1.jpg");
    std::os::unix::fs::symlink(base, base.join("loop")).unwrap();
    assert_eq!(names(&scan(&[base.to_path_buf()]), base), ["Ch 1"]);
}
