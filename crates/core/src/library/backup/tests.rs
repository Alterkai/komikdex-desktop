use std::cell::Cell;

use super::*;

fn chapter_folder(dir: &Path, version: &str) {
    std::fs::create_dir(dir).unwrap();
    std::fs::write(dir.join("001.jpg"), version).unwrap();
    let manifest = Manifest {
        format: FORMAT,
        site: "s".into(),
        manga_id: "m".into(),
        manga_title: "M".into(),
        chapter_id: "c".into(),
        number: 1.0,
        title: String::new(),
        group_id: None,
        group_name: None,
        version: version.into(),
        complete: true,
        pages: vec![ManifestPage {
            entry: "e".into(),
            file: "001.jpg".into(),
            bytes: version.len() as u64,
        }],
    };
    manifest::write_json(&dir.join(CHAPTER_FILE), &manifest).unwrap();
}

fn version(dir: &Path) -> String {
    manifest::read_chapter(dir).unwrap().version
}

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn folders() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let target = root.path().join("Chapter 1");
    let temp = root.path().join(manifest::temp_name());
    chapter_folder(&target, "old");
    chapter_folder(&temp, "new");
    (root, target, temp)
}

#[test]
fn a_failed_rename_leaves_the_old_copy() {
    let (_root, target, temp) = folders();
    let calls = Cell::new(0);
    let result = swap(&temp, &target, &|from, to| {
        calls.set(calls.get() + 1);
        match calls.get() {
            2 => Err(io::ErrorKind::PermissionDenied.into()),
            _ => std::fs::rename(from, to),
        }
    });
    assert!(result.is_err());
    assert_eq!(version(&target), "old");
    assert_eq!(std::fs::read(target.join("001.jpg")).unwrap(), b"old");
}

#[test]
fn replacing_keeps_files_the_person_added() {
    let (root, target, temp) = folders();
    std::fs::write(target.join("catatan.txt"), "punyaku").unwrap();
    swap(&temp, &target, &|from, to| std::fs::rename(from, to)).unwrap();
    assert_eq!(version(&target), "new");
    assert_eq!(entries(root.path()), ["Chapter 1"]);
    assert_eq!(entries(&target), ["001.jpg", "catatan.txt", "chapter.json"]);
}

#[test]
fn leftovers_are_cleaned_without_losing_the_only_copy() {
    let (root, target, temp) = folders();
    // Stopped between the two renames.
    std::fs::rename(&target, root.path().join(format!("{ASIDE}Chapter 1"))).unwrap();
    let mine = root.path().join(".kdx-tmp-punyaku");
    std::fs::create_dir(&mine).unwrap();
    clean(&[
        temp.clone(),
        root.path().join(format!("{ASIDE}Chapter 1")),
        mine,
    ]);
    assert_eq!(version(&target), "old");
    assert_eq!(entries(root.path()), [".kdx-tmp-punyaku", "Chapter 1"]);
}
