//! Lost images that an admin asks for, from the backup of this computer.

use komikdex_core::engine::{Request, Sends};

use super::common::library::{NetworkWorld, RepairWorld};
use super::*;

const LOST: &str = "uploads/m1-1/b.webp";

fn world(world: &mut World) {
    two_chapters(world);
    world.library.repair = Some(RepairWorld::default());
    world.library.network = Some(NetworkWorld {
        wanted: Some(Vec::new()),
        ..NetworkWorld::default()
    });
}

fn requests(s: &Snapshot) -> &[Request] {
    s.library.network.as_ref().map_or(&[], |n| &n.requests)
}

fn sent(s: &Snapshot) -> bool {
    over(s) && job(s).kind == LibraryJobKind::Repair && settled(s)
}

impl Bench {
    /// A member whose first chapter has lost a file that is saved here.
    fn member(sends: Option<Sends>) -> (Self, Vec<u8>) {
        let bench = Bench::new(world);
        bench.backup();
        bench.wait(|s| s.library.network.is_some());
        bench.send(Command::AnswerNetwork(true));
        bench.wait(|s| {
            let network = s.library.network.as_ref();
            network.is_some_and(|n| n.joined == Some(true) && n.reported == 2)
        });
        let data = bench.set(|w| w.objects.remove(LOST).unwrap());
        bench.want("m1-1");
        if let Some(sends) = sends {
            bench.send(Command::SetSends(sends));
        }
        (bench, data)
    }

    fn want(&self, chapter: &str) {
        self.net(|n| n.wanted = Some(vec![(chapter.into(), 1)]));
    }

    fn net<T>(&self, work: impl FnOnce(&mut NetworkWorld) -> T) -> T {
        self.set(|w| work(w.library.network.as_mut().unwrap()))
    }

    fn until(&self, wanted: impl Fn(&mut World) -> bool) {
        let end = Instant::now() + Duration::from_secs(20);
        while !self.set(&wanted) {
            assert!(Instant::now() < end, "timed out");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn is_back(&self, data: &[u8]) -> bool {
        self.set(|w| w.objects.get(LOST).is_some_and(|found| found == data))
    }
}

#[test]
fn nothing_is_looked_for_before_the_person_answered() {
    let (bench, _) = Bench::member(None);
    bench.send(Command::LoadLibrary);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(bench.net(|n| n.looks.clone()), [] as [&str; 0]);
}

#[test]
fn what_an_admin_wants_is_sent_by_itself_where_that_was_allowed() {
    let (bench, data) = Bench::member(Some(Sends::Auto));
    let s = bench.wait(sent);
    assert_eq!(job(&s).state, LibraryJobState::Finished);
    assert!(job(&s).failures.is_empty(), "{:?}", job(&s));
    assert!(bench.is_back(&data));
    assert!(bench.net(|n| n.looks.iter().all(|sends| sends == "AUTO")));
    assert!(bench.net(|n| n.refusals.is_empty()));
}

#[test]
fn otherwise_the_person_is_asked_first() {
    let (bench, data) = Bench::member(Some(Sends::Ask));
    let s = bench.wait(|s| !requests(s).is_empty());
    assert_eq!(requests(&s)[0].images, 1);
    assert_eq!(requests(&s)[0].chapter, "m1-1");
    assert!(!bench.is_back(&data));

    bench.send(Command::AnswerRequests(vec!["m1-1".into()], true));
    let s = bench.wait(sent);
    assert!(requests(&s).is_empty());
    assert!(bench.is_back(&data));
}

#[test]
fn a_no_is_told_and_sends_nothing() {
    let (bench, data) = Bench::member(Some(Sends::Ask));
    bench.wait(|s| !requests(s).is_empty());
    bench.send(Command::AnswerRequests(vec!["m1-1".into()], false));
    bench.until(|w| !w.library.network.as_ref().unwrap().refusals.is_empty());
    let refusals = bench.net(|n| n.refusals.clone());
    assert_eq!(refusals, [("m1-1".into(), "DECLINED".into())]);
    std::thread::sleep(Duration::from_millis(200));
    assert!(!bench.is_back(&data));
}

#[test]
fn a_copy_that_does_not_fit_is_reported_once_and_not_sent_forever() {
    let (bench, _) = Bench::member(None);
    let page = bench.path(FIRST).join("002.webp");
    let size = std::fs::metadata(&page).unwrap().len();
    std::fs::write(&page, vec![0; size as usize]).unwrap();
    bench.send(Command::SetSends(Sends::Auto));
    bench.wait(sent);
    std::thread::sleep(Duration::from_millis(300));
    let refusals = bench.net(|n| n.refusals.clone());
    assert_eq!(refusals, [("m1-1".into(), "UNUSABLE".into())]);
}

#[test]
fn never_and_leaving_send_nothing() {
    let (bench, data) = Bench::member(Some(Sends::Never));
    bench.until(|w| !w.library.network.as_ref().unwrap().looks.is_empty());
    bench.send(Command::AnswerNetwork(false));
    bench.send(Command::SetSends(Sends::Auto));
    std::thread::sleep(Duration::from_millis(300));
    let looks = bench.net(|n| n.looks.clone());
    assert!(looks.iter().all(|sends| sends == "NEVER"), "{looks:?}");
    assert!(!bench.is_back(&data));
}

#[test]
fn a_website_without_requests_is_left_alone() {
    let (bench, _) = Bench::member(None);
    bench.net(|n| n.wanted = None);
    bench.send(Command::SetSends(Sends::Ask));
    std::thread::sleep(Duration::from_millis(300));
    let s = bench.wait(settled);
    assert!(requests(&s).is_empty() && s.notice.is_none() && s.library.error.is_none());
}
