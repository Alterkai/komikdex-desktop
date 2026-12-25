use super::*;
use crate::library::manifest::ManifestPage;

const NOW: i64 = 1_800_000_000;

/// A chapter folder with one page that says which version it is.
fn chapter(dir: &Path, id: &str, version: &str, replaced_at: Option<i64>) -> Manifest {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join("001.jpg"), version).unwrap();
    let manifest = Manifest {
        format: FORMAT,
        site: "s".into(),
        manga_id: "m".into(),
        manga_title: "Judul".into(),
        chapter_id: id.into(),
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
        replaced_at,
    };
    manifest::write_json(&dir.join(CHAPTER_FILE), &manifest).unwrap();
    manifest
}

struct Backup(tempfile::TempDir);

impl Backup {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn path(&self, path: &str) -> PathBuf {
        self.0.path().join(path)
    }

    /// Chapter `id` as it is now, and one version replaced so many days ago.
    fn with_old(&self, id: &str, days: i64) -> PathBuf {
        let now = self.path(&format!("Judul/{id}"));
        chapter(&now, id, "new", None);
        self.old(id, days, &now)
    }

    fn old(&self, id: &str, days: i64, now: &Path) -> PathBuf {
        let aside = self.path(&format!("aside-{id}-{days}"));
        let manifest = chapter(&aside, id, "old", None);
        let before = tree(self.0.path());
        keep(self.0.path(), &aside, manifest, now, NOW - days * DAY).unwrap();
        let after = tree(self.0.path());
        let mut added = after.into_iter().filter(|p| !before.contains(p));
        let made = added.find(|p| p.ends_with(CHAPTER_FILE)).unwrap();
        made.parent().unwrap().to_path_buf()
    }

    fn purge(&self, days: u32) {
        purge(self.0.path(), "", &HashSet::new(), days, NOW);
    }
}

fn tree(dir: &Path) -> Vec<PathBuf> {
    let mut all = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        all.push(entry.path());
        if entry.file_type().unwrap().is_dir() {
            all.extend(tree(&entry.path()));
        }
    }
    all.sort();
    all
}

#[test]
fn an_old_version_goes_where_a_person_can_find_it() {
    let backup = Backup::new();
    let old = backup.with_old("Chapter 1", 0);
    let store = backup.path("Versi lama");
    assert_eq!(old.parent().unwrap(), store.join("Judul"));
    let name = old.file_name().unwrap().to_str().unwrap().to_string();
    assert!(name.starts_with("Chapter 1 (diganti 20"), "{name}");
    let manifest = manifest::read_chapter(&old).unwrap();
    assert_eq!(manifest.replaced_at, Some(NOW));
    // Another one of the same day.
    let again = backup.old("Chapter 1", 0, &backup.path("Judul/Chapter 1"));
    assert_ne!(again, old);
    assert!(again.starts_with(store.join("Judul")));
}

#[test]
fn a_folder_of_that_name_that_is_not_ours_is_left_alone() {
    let backup = Backup::new();
    let theirs = backup.path("Versi lama");
    std::fs::create_dir(&theirs).unwrap();
    let old = backup.with_old("c", 0);
    assert!(old.starts_with(backup.path("Versi lama (2)")));
    assert!(tree(&theirs).is_empty());
    // Ours may have another name by now.
    std::fs::rename(backup.path("Versi lama (2)"), backup.path("Arsip")).unwrap();
    let old = backup.with_old("d", 0);
    assert!(old.starts_with(backup.path("Arsip")));
}

#[test]
fn only_what_was_replaced_long_enough_ago_goes() {
    let backup = Backup::new();
    let (older, newer) = (backup.with_old("a", 31), backup.with_old("b", 29));
    backup.purge(30);
    assert!(!older.exists() && newer.exists());
    assert!(backup.path("Judul/a/001.jpg").exists());
    // The folder of the manga goes with the last one in it.
    backup.purge(1);
    assert!(!newer.parent().unwrap().exists());
    assert!(is_store(&backup.path("Versi lama")));
}

#[test]
fn the_newest_copy_stays_however_old_it_is() {
    let backup = Backup::new();
    // Never replaced, wherever it is.
    chapter(&backup.path("Judul/a"), "a", "only", None);
    backup.with_old("b", 9000);
    chapter(&backup.path("Versi lama/Judul/c"), "c", "moved here", None);
    // Its present copy was deleted by hand, or lost a page.
    let gone = backup.with_old("d", 9000);
    std::fs::remove_dir_all(backup.path("Judul/d")).unwrap();
    let broken = backup.with_old("e", 9000);
    std::fs::remove_file(backup.path("Judul/e/001.jpg")).unwrap();

    backup.purge(1);
    for kept in ["Judul/a", "Judul/b", "Versi lama/Judul/c"] {
        assert!(backup.path(kept).join("001.jpg").exists(), "{kept}");
    }
    assert!(gone.join("001.jpg").exists() && broken.join("001.jpg").exists());
}

#[test]
fn a_time_that_lies_ahead_is_not_old() {
    let backup = Backup::new();
    let old = backup.with_old("a", -5000);
    backup.purge(1);
    assert!(old.exists());
}

#[test]
fn files_the_app_did_not_make_stay() {
    let backup = Backup::new();
    let old = backup.with_old("a", 100);
    std::fs::write(old.join("catatan.txt"), "punyaku").unwrap();
    // A page someone edited is theirs too.
    let edited = backup.with_old("b", 100);
    std::fs::write(edited.join("001.jpg"), "coretan").unwrap();
    let mine = backup.path("Versi lama/foto");
    std::fs::create_dir(&mine).unwrap();
    std::fs::write(mine.join("001.jpg"), "foto").unwrap();
    backup.purge(30);
    assert_eq!(tree(&old), [old.join("catatan.txt")]);
    assert_eq!(tree(&edited), [edited.join("001.jpg")]);
    assert_eq!(tree(&mine), [mine.join("001.jpg")]);
}

#[test]
fn a_description_that_names_files_elsewhere_removes_nothing() {
    let backup = Backup::new();
    let old = backup.with_old("a", 100);
    let mut manifest = manifest::read_chapter(&old).unwrap();
    manifest.pages[0].file = "../../../Judul/a/001.jpg".into();
    manifest::write_json(&old.join(CHAPTER_FILE), &manifest).unwrap();
    backup.purge(30);
    assert!(old.join("001.jpg").exists());
    assert!(backup.path("Judul/a/001.jpg").exists());
}

#[cfg(unix)]
#[test]
fn links_are_not_followed() {
    use std::os::unix::fs::symlink;
    let elsewhere = tempfile::tempdir().unwrap();
    let real = elsewhere.path().join("old");
    chapter(&real, "a", "old", Some(0));

    let backup = Backup::new();
    let old = backup.with_old("a", 100);
    symlink(&real, backup.path("Versi lama/Judul/link")).unwrap();
    symlink(elsewhere.path(), backup.path("Versi lama/luar")).unwrap();
    // A page that is a link: neither it nor what it points to is ours.
    let page = old.join("001.jpg");
    std::fs::remove_file(&page).unwrap();
    symlink(real.join("001.jpg"), &page).unwrap();
    backup.purge(1);
    assert!(real.join("001.jpg").exists() && real.join(CHAPTER_FILE).exists());

    // The folder for old versions itself.
    let other = Backup::new();
    chapter(&other.path("a"), "a", "new", None);
    std::fs::write(elsewhere.path().join(MARKER), "{}").unwrap();
    symlink(elsewhere.path(), other.path("Versi lama")).unwrap();
    other.purge(1);
    assert!(real.join("001.jpg").exists());
    let kept = other.old("a", 0, &other.path("a"));
    assert!(kept.starts_with(other.path("Versi lama (2)")));
}

#[test]
fn old_versions_do_not_count_unless_they_were_chosen() {
    let backup = Backup::new();
    let first = backup.with_old("a", 20);
    let second = backup.old("a", 10, &backup.path("Judul/a"));
    let root = backup.0.path();
    for mut contents in [index::scan(root), index::scan_chosen(root)] {
        let index = contents.take("");
        assert_eq!(index.chapters["a"].len(), 1);
        assert_eq!(index.chapter("a").unwrap().dir, backup.path("Judul/a"));
    }
    // Nor when someone moves one out of its folder.
    std::fs::rename(&first, backup.path("Judul/a lama")).unwrap();
    assert_eq!(index::scan(root).take("").chapters["a"].len(), 1);
    std::fs::rename(backup.path("Judul/a lama"), &first).unwrap();
    std::fs::remove_dir_all(backup.path("Judul/a")).unwrap();
    assert!(index::scan(root).take("").chapters.is_empty());

    let store = backup.path("Versi lama");
    assert!(index::scan(&store).take("").chapters.is_empty());
    let chosen = index::scan_chosen(&store).take("");
    assert_eq!(
        chosen.chapter("a").unwrap().dir,
        second,
        "the newest of them"
    );
    assert_eq!(
        index::scan_chosen(&first)
            .take("")
            .chapter("a")
            .unwrap()
            .dir,
        first
    );
}
