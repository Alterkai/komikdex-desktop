use std::cell::Cell;

use super::*;

const NOW: i64 = 1_800_000_000;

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
        replaced_at: None,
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

fn clean_these(root: &Path, leftovers: &[PathBuf]) {
    let contents = Contents {
        leftovers: leftovers.to_vec(),
        ..Contents::default()
    };
    clean(root, &contents, NOW);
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
    let aside = swap(&temp, &target, &|from, to| std::fs::rename(from, to)).unwrap();
    put_away(root.path(), &aside.unwrap(), &target, NOW);
    assert_eq!(version(&target), "new");
    assert_eq!(entries(root.path()), ["Chapter 1", "Versi lama"]);
    assert_eq!(entries(&target), ["001.jpg", "catatan.txt", "chapter.json"]);
    let kept = root.path().join("Versi lama/M");
    let kept = kept.join(&entries(&kept)[0]);
    assert_eq!(version(&kept), "old");
    assert_eq!(entries(&kept), ["001.jpg", "chapter.json"]);
}

#[test]
fn the_same_version_once_more_is_no_old_version() {
    let (root, target, temp) = folders();
    std::fs::remove_dir_all(&temp).unwrap();
    chapter_folder(&temp, "old");
    let aside = swap(&temp, &target, &|from, to| std::fs::rename(from, to)).unwrap();
    put_away(root.path(), &aside.unwrap(), &target, NOW);
    assert_eq!(entries(root.path()), ["Chapter 1"]);
}

#[test]
fn a_copy_beside_one_that_cannot_be_read_is_not_removed() {
    let (root, target, temp) = folders();
    std::fs::write(target.join(CHAPTER_FILE), "{").unwrap();
    let aside = root.path().join(format!("{ASIDE}Chapter 1"));
    std::fs::rename(&temp, &aside).unwrap();
    clean_these(root.path(), &[aside]);
    assert_eq!(version(&root.path().join("Chapter 1 (lama)")), "new");
}

#[test]
fn an_old_version_that_was_not_put_away_yet_is_later() {
    let (root, target, temp) = folders();
    let aside = root.path().join(format!("{ASIDE}Chapter 1"));
    // Stopped after the second rename.
    std::fs::rename(&target, &aside).unwrap();
    std::fs::rename(&temp, &target).unwrap();
    clean_these(root.path(), std::slice::from_ref(&aside));
    assert!(!aside.exists());
    assert_eq!(entries(&root.path().join("Versi lama/M")).len(), 1);

    // Its successor is gone, so it is the newest copy again.
    let (root, target, temp) = folders();
    let aside = root.path().join(format!("{ASIDE}Chapter 1"));
    let mut manifest = manifest::read_chapter(&target).unwrap();
    manifest.replaced_at = Some(NOW);
    manifest::write_json(&target.join(CHAPTER_FILE), &manifest).unwrap();
    std::fs::rename(&target, &aside).unwrap();
    std::fs::remove_dir_all(&temp).unwrap();
    clean_these(root.path(), &[aside]);
    assert_eq!(index::scan(root.path()).take("").chapters["c"].len(), 1);
}

#[test]
fn a_clock_that_is_far_off_is_not_trusted() {
    let day = 24 * 60 * 60;
    assert_eq!(trusted_now(Some(NOW), NOW + 60), Some(NOW));
    assert_eq!(trusted_now(Some(NOW), NOW + 40 * day), None);
    assert_eq!(trusted_now(Some(NOW), 0), None);
    assert_eq!(trusted_now(None, NOW), None);
}

#[test]
fn leftovers_are_cleaned_without_losing_the_only_copy() {
    let (root, target, temp) = folders();
    // Stopped between the two renames.
    std::fs::rename(&target, root.path().join(format!("{ASIDE}Chapter 1"))).unwrap();
    let mine = root.path().join(".kdx-tmp-punyaku");
    std::fs::create_dir(&mine).unwrap();
    let aside = root.path().join(format!("{ASIDE}Chapter 1"));
    clean_these(root.path(), &[temp.clone(), aside, mine]);
    assert_eq!(version(&target), "old");
    assert_eq!(entries(root.path()), [".kdx-tmp-punyaku", "Chapter 1"]);
}
