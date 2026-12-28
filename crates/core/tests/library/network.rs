//! Telling the website what this computer holds.

use komikdex_core::background::Ran;
use komikdex_core::engine::{BackupPlan, Every, Network};

use super::common::library::NetworkWorld;
use super::*;

fn with_network(world: &mut World) {
    two_chapters(world);
    world.library.network = Some(NetworkWorld::default());
}

fn view(s: &Snapshot) -> Option<&Network> {
    s.library.network.as_ref()
}

fn reported(count: usize) -> impl Fn(&Snapshot) -> bool {
    move |s| view(s).is_some_and(|n| n.reported == count)
}

impl Bench {
    /// What went to the website since the last call.
    fn posts(&self) -> Vec<Value> {
        self.set(|w| std::mem::take(&mut w.library.network.as_mut().unwrap().posts))
    }

    /// The same, once there is something; for what the window does not show.
    #[track_caller]
    fn next_posts(&self) -> Vec<Value> {
        for _ in 0..1200 {
            let posts = self.posts();
            if !posts.is_empty() {
                return posts;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("nothing was sent");
    }

    fn on_record(&self) -> Vec<String> {
        self.set(|w| {
            let network = w.library.network.as_ref().unwrap();
            network.reported.keys().cloned().collect()
        })
    }

    fn deletes(&self) -> usize {
        self.set(|w| w.library.network.as_ref().unwrap().deletes)
    }

    /// Looks at the website again, as opening the page does.
    fn visit(&self) {
        std::thread::sleep(Duration::from_millis(100));
        self.send(Command::LoadLibrary);
        std::thread::sleep(Duration::from_millis(300));
    }

    fn joined(&self) {
        self.wait(|s| view(s).is_some());
        self.send(Command::AnswerNetwork(true));
        self.wait(|s| view(s).is_some_and(|n| n.joined == Some(true)));
    }
}

fn ids(list: &Value) -> Vec<&str> {
    let list = list.as_array().unwrap().iter();
    list.map(|c| c["id"].as_str().or(c.as_str()).unwrap())
        .collect()
}

#[test]
fn a_website_without_the_network_is_left_alone() {
    let bench = Bench::new(two_chapters);
    let done = bench.backup();
    assert_eq!(done.state, LibraryJobState::Finished);
    bench.send(Command::AnswerNetwork(true));
    bench.visit();
    let s = bench.wait(settled);
    assert!(view(&s).is_none() && s.library.error.is_none() && s.notice.is_none());
}

#[test]
fn nothing_is_sent_before_an_answer() {
    let bench = Bench::new(|w| {
        with_network(w);
        let network = w.library.network.as_mut().unwrap();
        network.copies = vec![("m1".into(), 0), ("m2".into(), 3)];
    });
    bench.backup();
    bench.send(Command::NetworkAsked);
    let s = bench.wait(|s| view(s).is_some_and(|n| n.asked));
    let network = view(&s).unwrap();
    assert_eq!(
        (network.joined, &*network.without_copy),
        (None, &["m1".to_string()][..])
    );
    bench.visit();
    assert_eq!(bench.posts(), Vec::<Value>::new());

    // Nothing to take back either.
    bench.send(Command::AnswerNetwork(false));
    bench.visit();
    assert_eq!((bench.posts().len(), bench.deletes()), (0, 0));
}

#[test]
fn a_yes_reports_all_of_it_and_then_only_what_changed() {
    let mut bench = Bench::new(with_network);
    bench.backup();
    bench.joined();
    bench.wait(reported(2));
    let posts = bench.posts();
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0]["full"], json!(true));
    assert_eq!(posts[0]["scope"], json!("CHOSEN"));
    assert_eq!(ids(&posts[0]["saved"]), ["m1-1", "m1-2"]);
    let size: usize = bench.set(|w| {
        let pages = ["m1-1", "m1-2"].iter().flat_map(|id| w.page_bytes(id));
        pages.map(|page| page.len()).sum()
    });
    assert_eq!(posts[0]["bytes"], json!(size));

    // Nothing changed, nothing sent; also after closing the app.
    bench.engine = None;
    bench.seen = Seen::default();
    bench.start();
    bench.send(Command::LoadLibrary);
    bench.wait(reported(2));
    bench.backup();
    bench.visit();
    assert_eq!(bench.posts(), Vec::<Value>::new());

    bench.set(|w| w.add_chapter("m1-3", 3.0, vec![("a.png", png(303, 320, 7))]));
    bench.backup();
    bench.wait(reported(3));
    let posts = bench.posts();
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0]["full"], json!(false));
    assert_eq!(ids(&posts[0]["saved"]), ["m1-3"]);

    // A copy that was deleted is taken from the record.
    std::fs::remove_dir_all(bench.path(SECOND)).unwrap();
    bench.visit();
    bench.wait(reported(2));
    let posts = bench.posts();
    assert_eq!(ids(&posts[0]["removed"]), ["m1-2"]);

    // The website lost its record, so all of it is said again.
    bench.set(|w| w.library.network.as_mut().unwrap().reported.clear());
    bench.visit();
    let posts = bench.next_posts();
    assert_eq!(posts[0]["full"], json!(true));
    assert_eq!(bench.on_record(), ["m1-1", "m1-3"]);

    // Another folder is another record.
    let other = tempfile::tempdir().unwrap();
    bench.send(Command::SetBackupFolder(other.path().into()));
    bench.wait(reported(0));
    let posts = bench.posts();
    assert_eq!(
        (posts[0]["full"].clone(), ids(&posts[0]["saved"]).len()),
        (json!(true), 0)
    );
}

#[test]
fn a_no_takes_the_record_back() {
    let bench = Bench::new(with_network);
    bench.backup();
    bench.joined();
    bench.wait(reported(2));
    bench.send(Command::AnswerNetwork(false));
    bench.wait(|s| view(s).is_some_and(|n| n.reported == 0 && n.joined == Some(false)));
    assert_eq!((bench.deletes(), bench.on_record().len()), (1, 0));
    bench.posts();
    bench.backup();
    bench.visit();
    assert_eq!((bench.posts().len(), bench.deletes()), (0, 1));
}

#[test]
fn what_did_not_get_through_is_sent_at_the_next_chance() {
    let bench = Bench::new(with_network);
    bench.backup();
    bench.set(|w| w.library.network.as_mut().unwrap().fails_after = Some(0));
    bench.joined();
    bench.visit();
    assert!(bench.on_record().is_empty());
    let s = bench.wait(settled);
    assert!(s.library.error.is_none() && s.notice.is_none());

    bench.set(|w| w.library.network.as_mut().unwrap().fails_after = None);
    bench.visit();
    bench.wait(reported(2));
    assert_eq!(bench.posts()[0]["full"], json!(true));
}

#[test]
fn more_than_a_thousand_chapters_go_in_parts() {
    let bench = Bench::new(with_network);
    bench.backup();
    // Copies of one chapter under other ids.
    let made = bench.path(SECOND);
    let manifest: Value = bench.json(&format!("{SECOND}/chapter.json"));
    for n in 0..2100 {
        let dir = bench.path(&format!("Judul Manga/Salinan {n}"));
        std::fs::create_dir(&dir).unwrap();
        let file = manifest["pages"][0]["file"].as_str().unwrap();
        std::fs::copy(made.join(file), dir.join(file)).unwrap();
        let mut copy = manifest.clone();
        copy["chapterId"] = json!(format!("s-{n:04}"));
        std::fs::write(dir.join("chapter.json"), copy.to_string()).unwrap();
    }
    // Stops after the first part, and starts over.
    bench.set(|w| w.library.network.as_mut().unwrap().fails_after = Some(1));
    bench.joined();
    bench.visit();
    let deadline = Instant::now() + Duration::from_secs(20);
    while bench.set(|w| w.library.network.as_ref().unwrap().failed) == 0 {
        assert!(Instant::now() < deadline, "the second part never went out");
        std::thread::sleep(Duration::from_millis(20));
    }
    // At once: the next report may be on its way already.
    let first = bench.set(|w| {
        let network = w.library.network.as_mut().unwrap();
        network.fails_after = None;
        std::mem::take(&mut network.posts)
    });
    assert_eq!(first.len(), 1);
    bench.visit();
    bench.wait(reported(2102));
    let posts = bench.posts();
    let parts: Vec<(bool, usize)> = posts
        .iter()
        .map(|p| (p["full"] == json!(true), ids(&p["saved"]).len()))
        .collect();
    assert_eq!(parts, [(true, 1000), (false, 1000), (false, 102)]);
}

#[test]
fn a_backup_without_a_window_reports_too() {
    let mut bench = Bench::new(with_network);
    bench.backup();
    bench.joined();
    bench.wait(reported(2));
    bench.posts();
    bench.set(|w| w.add_chapter("m1-3", 3.0, vec![("a.png", png(303, 320, 7))]));
    bench.close_with(&BackupPlan {
        every: Every::Day,
        hour: 0,
        ..BackupPlan::default()
    });
    assert!(matches!(bench.without_window(), Ran::Done));
    let posts = bench.posts();
    assert_eq!(ids(&posts[0]["saved"]), ["m1-3"]);
    assert_eq!(posts[0]["scope"], json!("ALL"));
}
