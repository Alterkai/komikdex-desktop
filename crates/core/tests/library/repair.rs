//! Files that are gone from the website, put back from the backup.

use komikdex_core::engine::RepairState;

use super::common::library::RepairWorld;
use super::*;

fn with_repair(world: &mut World) {
    two_chapters(world);
    world.library.repair = Some(RepairWorld::default());
}

fn supported(s: &Snapshot) -> bool {
    s.library.repair.is_some()
}

impl Bench {
    /// A bench whose chapters are saved, and then lose these files.
    fn losing(entries: &[&str]) -> (Self, Vec<Vec<u8>>) {
        let bench = Bench::new(with_repair);
        bench.backup();
        let before = entries
            .iter()
            .map(|entry| bench.set(|w| w.objects.remove(*entry).unwrap()))
            .collect();
        bench.wait(supported);
        (bench, before)
    }

    fn check(&self) -> (LibraryJob, RepairState) {
        let s = self.after(Command::CheckMissing(vec!["m1".into()]), |s| {
            over(s) && job(s).kind == LibraryJobKind::Check && settled(s)
        });
        (job(&s).clone(), s.library.repair.unwrap())
    }

    fn repair(&self) -> LibraryJob {
        let s = self.after(Command::RepairMissing, |s| {
            over(s) && job(s).kind == LibraryJobKind::Repair && settled(s)
        });
        job(&s).clone()
    }

    fn repairs(&self) -> usize {
        self.set(|w| w.library.repair.as_ref().unwrap().posts.len())
    }
}

const LOST: [&str; 2] = ["uploads/m1-1/b.webp", "uploads/m1-2/a.png"];

#[test]
fn a_website_without_the_routes_offers_nothing() {
    let bench = Bench::new(two_chapters);
    bench.backup();
    bench.send(Command::LoadLibrary);
    std::thread::sleep(Duration::from_millis(300));
    let s = bench.wait(settled);
    assert!(s.library.repair.is_none() && s.library.error.is_none() && s.notice.is_none());
}

#[test]
fn missing_files_are_found_and_put_back_as_they_were() {
    let (bench, before) = Bench::losing(&LOST);
    let (done, found) = bench.check();
    assert_eq!(done.state, LibraryJobState::Finished, "{done:?}");
    assert_eq!((done.chapters_done, done.chapters_total), (2, 2));
    assert_eq!((found.checked, found.chapters), (true, 2));
    assert_eq!((found.images, found.usable), (2, 2));
    assert_eq!(bench.repairs(), 0, "only looking");

    let done = bench.repair();
    assert_eq!(done.state, LibraryJobState::Finished, "{done:?}");
    assert!(done.failures.is_empty(), "{done:?}");
    assert_eq!((done.pages_done, done.pages_total), (2, 2));
    for (entry, data) in LOST.iter().zip(before) {
        assert_eq!(bench.set(|w| w.objects[*entry].clone()), data);
    }
    let (_, found) = bench.check();
    assert_eq!((found.chapters, found.images), (0, 0));
}

#[test]
fn only_a_backup_of_the_same_version_is_used() {
    let (bench, _) = Bench::losing(&LOST);
    // The website has another page by now, so another version.
    bench.set(|w| {
        let entry = "uploads/changed/1.png".to_string();
        w.objects.insert(entry.clone(), png(300, 320, 9));
        w.library.chapters[0].pages[0] = entry;
    });
    let (_, found) = bench.check();
    assert_eq!((found.images, found.usable), (2, 1));
    bench.repair();
    assert!(bench.set(|w| !w.objects.contains_key(LOST[0])));
    assert!(bench.set(|w| w.objects.contains_key(LOST[1])));
}

#[test]
fn a_damaged_copy_is_not_sent() {
    let (bench, _) = Bench::losing(&LOST[..1]);
    let page = bench.path(FIRST).join("002.webp");
    let size = std::fs::metadata(&page).unwrap().len();
    std::fs::write(&page, vec![0; size as usize]).unwrap();
    let (_, found) = bench.check();
    assert_eq!((found.images, found.usable), (1, 0));
    bench.send(Command::RepairMissing);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(bench.repairs(), 0);
}

#[test]
fn a_chapter_that_changed_is_left_alone_and_said_so() {
    let (bench, _) = Bench::losing(&LOST[..1]);
    bench.check();
    bench.set(|w| w.library.repair.as_mut().unwrap().changed = true);
    let done = bench.repair();
    assert_eq!(bench.repairs(), 1, "not forced");
    assert_eq!(done.failures.len(), 1);
    assert!(
        done.failures[0].message.contains("sudah berubah"),
        "{done:?}"
    );
}

#[test]
fn refused_files_are_named_by_page() {
    let (bench, _) = Bench::losing(&LOST[..1]);
    bench.check();
    bench.set(|w| w.library.repair.as_mut().unwrap().reject = vec![1]);
    let done = bench.repair();
    assert_eq!(done.failures[0].message, "halaman 2: file ditolak");
}

#[test]
fn a_lost_connection_is_waited_out_and_a_stop_is_obeyed() {
    let (bench, _) = Bench::losing(&LOST);
    bench.set(|w| w.offline = true);
    bench.send(Command::CheckMissing(vec!["m1".into()]));
    bench.wait(|s| waiting(s).is_some());
    bench.set(|w| w.offline = false);
    bench.wait(|s| over(s) && s.library.repair.is_some_and(|r| r.images == 2));

    bench.set(|w| w.library.repair.as_mut().unwrap().delay = Duration::from_secs(5));
    bench.send(Command::CheckMissing(vec!["m1".into()]));
    bench.wait(under_way);
    let s = bench.after(Command::StopLibraryJob, over);
    assert_eq!(job(&s).state, LibraryJobState::Stopped);
}

#[test]
fn many_missing_files_go_in_batches_of_fifty() {
    let bench = Bench::new(|world| {
        with_repair(world);
        let entries: Vec<String> = (0..60).map(|n| format!("uploads/long/{n}.png")).collect();
        for entry in &entries {
            world.objects.insert(entry.clone(), png(300, 320, 1));
        }
        world.library.chapters[0].pages = entries;
    });
    bench.backup();
    bench.set(|w| {
        w.objects
            .retain(|entry, _| !entry.starts_with("uploads/long/"))
    });
    bench.wait(supported);
    assert_eq!(bench.check().1.usable, 60);
    let done = bench.repair();
    assert!(done.failures.is_empty(), "{done:?}");
    assert_eq!(bench.repairs(), 2);
    assert_eq!(bench.check().1.images, 0);
}
