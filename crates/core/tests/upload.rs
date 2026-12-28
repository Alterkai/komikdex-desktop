mod common;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use common::{Finalize, Shared};
use komikdex_core::api::{Api, Timing};
use komikdex_core::process::ProcessOptions;
use komikdex_core::schedule::{self, Publish};
use komikdex_core::upload::{UploadRequest, Uploaded, Uploader};
use komikdex_core::{CancellationToken, Error, Event, Events, Result, Secret, no_events};

struct Bench {
    world: Shared,
    api: Api,
    folder: tempfile::TempDir,
    data: tempfile::TempDir,
    publish: Publish,
}

/// Page `i` is `300 + i` pixels wide, so the server can tell the order.
fn write_page(folder: &Path, i: usize) {
    let image = image::RgbImage::from_pixel(300 + i as u32, 320, image::Rgb([i as u8, 100, 100]));
    image.save(folder.join(format!("{}.png", i + 1))).unwrap();
}

impl Bench {
    async fn new(pages: usize) -> Self {
        let (world, base) = common::serve().await;
        let folder = tempfile::tempdir().unwrap();
        for i in 0..pages {
            write_page(folder.path(), i);
        }
        let api = Api::new(&base, Some(Secret::new("kdxd_test")))
            .unwrap()
            .with_timing(Timing::fast());
        Self {
            world,
            api,
            folder,
            data: tempfile::tempdir().unwrap(),
            publish: Publish::Now,
        }
    }

    async fn upload_with(&self, cancel: CancellationToken, events: Events) -> Result<Uploaded> {
        let uploader = Uploader {
            api: &self.api,
            data_dir: self.data.path().to_path_buf(),
            options: ProcessOptions::default(),
            events,
            cancel,
        };
        uploader
            .upload_chapter(&UploadRequest {
                folder: self.folder.path().to_path_buf(),
                manga_id: "m1".into(),
                group_id: 5,
                number: 12.0,
                title: Some("  Judul  ".into()),
                publish: self.publish,
                shared: false,
                inserts: None,
            })
            .await
    }

    async fn upload(&self) -> Result<Uploaded> {
        self.upload_with(CancellationToken::new(), no_events())
            .await
    }

    /// Cancels at the first event `stop` accepts, as if the app was closed.
    async fn upload_until(&self, stop: fn(&Event) -> bool) {
        let cancel = CancellationToken::new();
        let trigger = cancel.clone();
        let events: Events = Arc::new(move |event| {
            if stop(&event) {
                trigger.cancel();
            }
        });
        let result = self.upload_with(cancel, events).await;
        assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    }

    /// Lets queued server jobs run without the app.
    async fn run_server_jobs(&self) {
        self.api.job("job-0").await.unwrap();
    }

    fn plan(&self, steps: impl IntoIterator<Item = Finalize>) {
        self.world.lock().unwrap().finalize_plan = steps.into_iter().collect::<VecDeque<_>>();
    }

    /// Widths of the published pages, in chapter order.
    fn published(&self) -> Vec<u32> {
        let world = self.world.lock().unwrap();
        assert_eq!(world.chapters.len(), 1, "exactly one chapter");
        assert!(!world.token_leaked);
        world.chapters[0]
            .2
            .iter()
            .map(|key| {
                image::load_from_memory(&world.objects[key])
                    .unwrap()
                    .width()
            })
            .collect()
    }

    fn assert_published(&self, pages: usize) {
        let expected: Vec<u32> = (0..pages).map(|i| 300 + i as u32).collect();
        assert_eq!(self.published(), expected);
        assert!(self.work_dirs().is_empty(), "work dir left behind");
    }

    fn work_dirs(&self) -> Vec<PathBuf> {
        std::fs::read_dir(self.data.path().join("work"))
            .map(|dir| dir.map(|e| e.unwrap().path()).collect())
            .unwrap_or_default()
    }

    fn puts(&self) -> usize {
        self.world.lock().unwrap().put_count
    }

    fn finalizes(&self) -> usize {
        self.world.lock().unwrap().finalize_count
    }
}

#[tokio::test]
async fn uploads_more_than_one_batch_in_order() {
    let bench = Bench::new(60).await;
    bench.upload().await.unwrap();
    bench.assert_published(60);
    assert_eq!(bench.world.lock().unwrap().presign_sizes, [50, 10]);
    assert_eq!((bench.puts(), bench.finalizes()), (60, 1));
}

#[tokio::test]
async fn resumes_after_stopping_while_processing() {
    let bench = Bench::new(4).await;
    bench
        .upload_until(|e| matches!(e, Event::PageProcessed { .. }))
        .await;
    assert_eq!(bench.puts(), 0);
    bench.upload().await.unwrap();
    bench.assert_published(4);
}

#[tokio::test]
async fn resumes_after_a_page_fails_to_upload() {
    let bench = Bench::new(8).await;
    bench.world.lock().unwrap().put_failures.insert(3, 400);
    let error = bench.upload().await.unwrap_err();
    assert!(matches!(error, Error::Storage(400)), "{error:?}");
    assert_eq!(bench.finalizes(), 0);
    let sent = bench.puts();
    bench.upload().await.unwrap();
    bench.assert_published(8);
    // Only the page that failed is sent again.
    assert_eq!(bench.puts(), sent + 1 + (8 - sent));
    assert!(bench.puts() < 16);
}

#[tokio::test]
async fn retries_a_transient_storage_error() {
    let bench = Bench::new(3).await;
    bench.world.lock().unwrap().put_failures.insert(1, 503);
    bench.upload().await.unwrap();
    bench.assert_published(3);
    assert_eq!(bench.puts(), 4);
}

#[tokio::test]
async fn presigns_again_when_a_url_expired() {
    let bench = Bench::new(3).await;
    bench.world.lock().unwrap().put_failures.insert(2, 403);
    bench.upload().await.unwrap();
    bench.assert_published(3);
    assert_eq!(bench.world.lock().unwrap().presign_sizes, [3, 1]);
}

#[tokio::test]
async fn resumes_when_finalize_never_got_through() {
    let bench = Bench::new(3).await;
    bench.plan([Finalize::Fail, Finalize::Fail]);
    let error = bench.upload().await.unwrap_err();
    assert!(matches!(error, Error::FinalizeUnknown(_)), "{error:?}");
    bench.upload().await.unwrap();
    bench.assert_published(3);
    assert_eq!(bench.puts(), 3);
}

#[tokio::test]
async fn a_lost_finalize_answer_is_found_by_looking() {
    let bench = Bench::new(3).await;
    bench.plan([Finalize::PublishThenFail]);
    bench.upload().await.unwrap();
    bench.assert_published(3);
    assert_eq!(bench.finalizes(), 1);
}

#[tokio::test]
async fn a_finalize_timeout_is_found_by_looking() {
    let mut bench = Bench::new(2).await;
    let timing = Timing {
        request: Duration::from_millis(500),
        ..Timing::fast()
    };
    bench.api = Api::new(bench.api.base().as_str(), Some(Secret::new("kdxd_test")))
        .unwrap()
        .with_timing(timing);
    bench.plan([Finalize::PublishThenHang]);
    bench.upload().await.unwrap();
    bench.assert_published(2);
    assert_eq!(bench.finalizes(), 1);
}

#[tokio::test]
async fn a_still_queued_lost_job_never_makes_a_second_chapter() {
    let bench = Bench::new(3).await;
    bench.plan([Finalize::QueueThenFail]);
    bench.upload().await.unwrap();
    bench.assert_published(3);
    assert_eq!(bench.finalizes(), 2);
}

#[tokio::test]
async fn resumes_after_being_closed_during_finalize() {
    let bench = Bench::new(3).await;
    bench.plan([Finalize::PublishThenHang]);
    let cancel = CancellationToken::new();
    let (trigger, world) = (cancel.clone(), bench.world.clone());
    tokio::spawn(async move {
        while world.lock().unwrap().chapters.is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        trigger.cancel();
    });
    let result = bench.upload_with(cancel, no_events()).await;
    assert!(matches!(result, Err(Error::Cancelled)));
    bench.upload().await.unwrap();
    bench.assert_published(3);
    assert_eq!(bench.finalizes(), 1);
}

#[tokio::test]
async fn resumes_polling_the_same_job() {
    let bench = Bench::new(3).await;
    bench.world.lock().unwrap().job_stays_pending = true;
    bench.upload_until(|e| *e == Event::Waiting).await;
    bench.world.lock().unwrap().job_stays_pending = false;
    bench.upload().await.unwrap();
    bench.assert_published(3);
    assert_eq!((bench.puts(), bench.finalizes()), (3, 1));
}

#[tokio::test]
async fn resends_keys_older_than_a_day() {
    let bench = Bench::new(3).await;
    bench.plan([Finalize::Fail, Finalize::Fail]);
    bench.upload().await.unwrap_err();
    let db = rusqlite::Connection::open(bench.data.path().join("uploads.db")).unwrap();
    db.execute("UPDATE pages SET uploaded_at = uploaded_at - 90000", [])
        .unwrap();
    bench.upload().await.unwrap();
    bench.assert_published(3);
    assert_eq!(bench.puts(), 6);
}

#[tokio::test]
async fn changed_rules_reprocess_once() {
    let bench = Bench::new(3).await;
    bench.plan([Finalize::ChangeRules]);
    bench.upload().await.unwrap();
    bench.assert_published(3);
    assert_eq!((bench.puts(), bench.finalizes()), (6, 2));
}

#[tokio::test]
async fn rules_that_keep_changing_give_up() {
    let bench = Bench::new(2).await;
    bench.world.lock().unwrap().rules_always_change = true;
    let error = bench.upload().await.unwrap_err();
    assert!(matches!(error, Error::RulesChanged), "{error:?}");
    assert_eq!(bench.finalizes(), 2);
}

#[tokio::test]
async fn an_existing_chapter_fails_before_any_work() {
    let bench = Bench::new(3).await;
    bench
        .world
        .lock()
        .unwrap()
        .chapters
        .push((5, 12.0, Vec::new()));
    let error = bench.upload().await.unwrap_err();
    assert!(matches!(error, Error::DuplicateChapter(_)));
    assert!(bench.world.lock().unwrap().presign_sizes.is_empty());
    assert!(bench.work_dirs().is_empty());
}

#[tokio::test]
async fn another_groups_chapter_is_no_duplicate() {
    let bench = Bench::new(2).await;
    bench
        .world
        .lock()
        .unwrap()
        .chapters
        .push((6, 12.0, Vec::new()));
    bench.upload().await.unwrap();
}

#[tokio::test]
async fn signed_out_mid_way_keeps_the_upload() {
    let bench = Bench::new(55).await;
    bench.world.lock().unwrap().presigns_before_401 = Some(1);
    let error = bench.upload().await.unwrap_err();
    assert!(matches!(error, Error::SignedOut), "{error:?}");
    assert_eq!(bench.work_dirs().len(), 1);
    bench.world.lock().unwrap().presigns_before_401 = None;
    bench.upload().await.unwrap();
    bench.assert_published(55);
    assert_eq!(bench.puts(), 55);
}

#[tokio::test]
async fn cancel_during_upload_can_be_continued() {
    let bench = Bench::new(12).await;
    bench.world.lock().unwrap().put_delay = Duration::from_millis(30);
    bench
        .upload_until(|e| matches!(e, Event::PageUploaded { done: 4, .. }))
        .await;
    assert_eq!(bench.finalizes(), 0);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let before = bench.puts();
    bench.upload().await.unwrap();
    bench.assert_published(12);
    assert!(bench.puts() - before <= 8);
}

#[tokio::test]
async fn a_rejected_job_names_the_files_and_uploads_again_next_time() {
    let bench = Bench::new(3).await;
    bench.plan([Finalize::Reject(vec![1])]);
    let error = bench.upload().await.unwrap_err();
    let Error::JobFailed { pages, .. } = &error else {
        panic!("{error:?}");
    };
    assert_eq!(pages[0].file, "2.png");
    assert!(error.message().contains("2.png: rusak"));
    bench.upload().await.unwrap();
    bench.assert_published(3);
    assert_eq!(bench.puts(), 6);
}

#[tokio::test]
async fn nothing_is_uploaded_when_a_page_is_bad() {
    let bench = Bench::new(3).await;
    std::fs::write(bench.folder.path().join("2.png"), b"broken").unwrap();
    let error = bench.upload().await.unwrap_err();
    assert!(matches!(error, Error::Pages(ref p) if p[0].file == "2.png"));
    assert!(bench.world.lock().unwrap().presign_sizes.is_empty());
}

#[tokio::test]
async fn a_changed_folder_is_processed_again() {
    let bench = Bench::new(3).await;
    bench.world.lock().unwrap().put_failures.insert(1, 400);
    bench.upload().await.unwrap_err();
    let before = bench.work_dirs();
    write_page(bench.folder.path(), 3);
    bench.world.lock().unwrap().put_failures.clear();
    bench.world.lock().unwrap().put_failures.insert(100, 400);
    bench.upload().await.unwrap();
    bench.assert_published(4);
    assert!(before.iter().all(|dir| !dir.exists()));
}

#[tokio::test]
async fn the_same_upload_cannot_run_twice_at_once() {
    let bench = Bench::new(2).await;
    bench.world.lock().unwrap().put_delay = Duration::from_millis(300);
    let second = async {
        while bench.world.lock().unwrap().presign_sizes.is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        bench.upload().await
    };
    let (first, second) = tokio::join!(bench.upload(), second);
    first.unwrap();
    assert!(matches!(second, Err(Error::Busy)), "{second:?}");
}

#[tokio::test]
async fn pages_changed_after_finalize_are_not_reported_as_uploaded() {
    let bench = Bench::new(2).await;
    bench.world.lock().unwrap().job_stays_pending = true;
    bench.upload_until(|e| *e == Event::Waiting).await;
    bench.world.lock().unwrap().job_stays_pending = false;
    // The job publishes the old pages; the user meanwhile added one.
    bench.run_server_jobs().await;
    write_page(bench.folder.path(), 2);
    let error = bench.upload().await.unwrap_err();
    assert!(matches!(error, Error::DuplicateChapter(_)), "{error:?}");
    assert!(bench.work_dirs().is_empty());
}

// Setting a directory's time needs special flags on Windows.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn work_of_abandoned_uploads_is_deleted() {
    let bench = Bench::new(1).await;
    let work = bench.data.path().join("work");
    for (name, days) in [("old", 15), ("recent", 13)] {
        let dir = work.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("0000-000.webp"), b"x").unwrap();
        let at = std::time::SystemTime::now() - Duration::from_secs(days * 86_400);
        std::fs::File::open(&dir).unwrap().set_modified(at).unwrap();
    }
    bench.upload().await.unwrap();
    assert!(!work.join("old").exists());
    assert!(work.join("recent").exists());
}

/// The server starts refusing this version, as if the limit was raised now.
fn refuse_from(bench: &Bench, path: &'static str, nth: usize) {
    bench.world.lock().unwrap().outdated_from = Some((path, nth));
}

fn update(bench: &Bench) {
    bench.world.lock().unwrap().outdated = false;
    bench.api.forget_outdated();
}

/// The refused request is the last one sent, and `asked` counts it once.
fn assert_refused(bench: &Bench, error: Error, path: &str, asked: usize) {
    assert!(
        matches!(&error, Error::Outdated { min_version } if min_version.as_deref() == Some("1.2.0")),
        "{error:?}"
    );
    let requests = &bench.world.lock().unwrap().requests;
    assert!(requests.last().unwrap().starts_with(path), "{requests:?}");
    let sent = requests.iter().filter(|p| p.starts_with(path));
    assert_eq!(sent.count(), asked, "never retried: {requests:?}");
}

#[tokio::test]
async fn an_upload_stopped_by_an_old_version_keeps_the_sent_pages() {
    let bench = Bench::new(4).await;
    // One address expires, so a second round asks for a new one.
    bench.world.lock().unwrap().put_failures.insert(2, 403);
    refuse_from(&bench, "/chapters/presigned-urls", 2);
    let error = bench.upload().await.unwrap_err();
    assert_refused(&bench, error, "/chapters/presigned-urls", 2);
    assert_eq!(bench.puts(), 4);
    update(&bench);
    bench.upload().await.unwrap();
    bench.assert_published(4);
    assert_eq!(bench.puts(), 5);
}

#[tokio::test]
async fn a_refused_finalize_did_not_reach_the_website() {
    let bench = Bench::new(3).await;
    refuse_from(&bench, "/chapters/finalize", 1);
    let error = bench.upload().await.unwrap_err();
    assert_refused(&bench, error, "/chapters/finalize", 1);
    update(&bench);
    // Somebody else publishes this number meanwhile: it must not be taken for ours.
    bench
        .world
        .lock()
        .unwrap()
        .chapters
        .push((5, 12.0, Vec::new()));
    let error = bench.upload().await.unwrap_err();
    assert!(matches!(error, Error::DuplicateChapter(_)), "{error:?}");
}

#[tokio::test]
async fn a_refused_finalize_is_sent_again_after_updating() {
    let bench = Bench::new(3).await;
    refuse_from(&bench, "/chapters/finalize", 1);
    bench.upload().await.unwrap_err();
    update(&bench);
    bench.upload().await.unwrap();
    bench.assert_published(3);
    assert_eq!((bench.puts(), bench.finalizes()), (3, 1));
}

#[tokio::test]
async fn the_job_is_picked_up_after_updating() {
    let bench = Bench::new(3).await;
    refuse_from(&bench, "/chapters/finalize-jobs", 1);
    let error = bench.upload().await.unwrap_err();
    assert_refused(&bench, error, "/chapters/finalize-jobs", 1);
    update(&bench);
    bench.upload().await.unwrap();
    bench.assert_published(3);
    assert_eq!((bench.puts(), bench.finalizes()), (3, 1));
}

#[tokio::test]
async fn a_refusal_while_looking_for_a_lost_finalize_is_not_hidden() {
    let bench = Bench::new(3).await;
    bench.plan([Finalize::PublishThenFail]);
    // The first look at the chapter list is before anything is processed.
    refuse_from(&bench, "/chapters/by-manga", 2);
    let error = bench.upload().await.unwrap_err();
    assert!(matches!(error, Error::Outdated { .. }), "{error:?}");
    update(&bench);
    bench.upload().await.unwrap();
    bench.assert_published(3);
    assert_eq!(bench.finalizes(), 1);
}

const HOUR: i64 = 3600;

impl Bench {
    /// The only chapter, which is not published yet: "draft" or its time.
    fn waiting(&self) -> String {
        let world = self.world.lock().unwrap();
        assert!(world.chapters.is_empty(), "{:?}", world.chapters);
        assert_eq!(world.unpublished.len(), 1, "exactly one chapter");
        world.unpublished[0].3.clone()
    }

    fn asked(&self) -> Vec<Option<String>> {
        self.world.lock().unwrap().finalize_publish.clone()
    }

    fn set_publish(&mut self, publish: Publish) -> Uploaded {
        self.publish = publish;
        Uploaded {
            publish,
            late: false,
        }
    }
}

#[tokio::test]
async fn a_draft_and_a_schedule_are_asked_for() {
    let mut bench = Bench::new(2).await;
    let expected = bench.set_publish(Publish::Draft);
    assert_eq!(bench.upload().await.unwrap(), expected);
    assert_eq!(bench.waiting(), "draft");

    let mut bench = Bench::new(2).await;
    let at = schedule::now() + HOUR;
    let expected = bench.set_publish(Publish::At(at));
    assert_eq!(bench.upload().await.unwrap(), expected);
    assert_eq!(bench.waiting(), schedule::iso(at));
    assert_eq!(bench.finalizes(), 1);

    let bench = Bench::new(2).await;
    let uploaded = bench.upload().await.unwrap();
    assert_eq!((uploaded.publish, uploaded.late), (Publish::Now, false));
    assert_eq!(bench.asked(), [None]);
}

#[tokio::test]
async fn a_time_that_has_come_publishes_at_once_and_says_so() {
    for ahead in [-HOUR, 0, 4 * 60, 5 * 60 + 10] {
        let mut bench = Bench::new(2).await;
        bench.set_publish(Publish::At(schedule::now() + ahead));
        let uploaded = bench.upload().await.unwrap();
        assert_eq!((uploaded.publish, uploaded.late), (Publish::Now, true));
        bench.assert_published(2);
        assert_eq!(bench.asked(), [None]);
    }
}

#[tokio::test]
async fn a_lost_answer_never_makes_a_second_unpublished_chapter() {
    for publish in [Publish::Draft, Publish::At(schedule::now() + HOUR)] {
        for lost in [Finalize::PublishThenFail, Finalize::QueueThenFail] {
            let mut bench = Bench::new(3).await;
            let expected = bench.set_publish(publish);
            bench.plan([lost]);
            assert_eq!(bench.upload().await.unwrap(), expected);
            bench.waiting();
            assert_eq!(bench.puts(), 3);
            assert!(bench.work_dirs().is_empty());
        }
    }
}

#[tokio::test]
async fn a_lost_answer_is_remembered_after_closing_even_past_the_time() {
    let mut bench = Bench::new(3).await;
    let at = schedule::now() + HOUR;
    bench.set_publish(Publish::At(at));
    bench.plan([Finalize::PublishThenFail, Finalize::Fail]);
    let error = bench.upload().await.unwrap_err();
    assert!(matches!(error, Error::FinalizeUnknown(_)), "{error:?}");
    // By the next start the time has come; asking for "now" must not hide what
    // the first request asked for.
    bench.publish = Publish::At(schedule::now() - 10);
    let uploaded = bench.upload().await.unwrap();
    assert_eq!(
        uploaded,
        Uploaded {
            publish: Publish::At(at),
            late: false
        }
    );
    assert_eq!(bench.waiting(), schedule::iso(at));
}

#[tokio::test]
async fn a_scheduled_chapter_the_website_published_meanwhile_is_ours() {
    let mut bench = Bench::new(3).await;
    bench.set_publish(Publish::At(schedule::now() + HOUR));
    bench.plan([Finalize::PublishThenFail, Finalize::Fail]);
    bench.upload().await.unwrap_err();
    {
        let mut world = bench.world.lock().unwrap();
        let (group, number, keys, _) = world.unpublished.remove(0);
        world.chapters.push((group, number, keys));
    }
    bench.upload().await.unwrap();
    bench.assert_published(3);
    assert_eq!(bench.finalizes(), 2);
}

#[tokio::test]
async fn a_forgotten_job_of_a_draft_is_settled_by_asking_again() {
    let mut bench = Bench::new(3).await;
    let expected = bench.set_publish(Publish::Draft);
    bench.world.lock().unwrap().job_stays_pending = true;
    bench.upload_until(|e| *e == Event::Waiting).await;
    bench.world.lock().unwrap().job_stays_pending = false;
    bench.world.lock().unwrap().forget_jobs();
    assert_eq!(bench.upload().await.unwrap(), expected);
    assert_eq!(bench.waiting(), "draft");
    assert_eq!((bench.puts(), bench.finalizes()), (3, 2));
}

#[tokio::test]
async fn an_unpublished_chapter_of_someone_else_is_a_duplicate() {
    let mut bench = Bench::new(2).await;
    bench.set_publish(Publish::Draft);
    bench
        .world
        .lock()
        .unwrap()
        .unpublished
        .push((5, 12.0, Vec::new(), "draft".into()));
    let error = bench.upload().await.unwrap_err();
    assert!(matches!(error, Error::DuplicateChapter(_)), "{error:?}");
    assert!(bench.work_dirs().is_empty());
}

#[tokio::test]
async fn changed_rules_keep_the_schedule() {
    let mut bench = Bench::new(2).await;
    let at = schedule::now() + HOUR;
    let expected = bench.set_publish(Publish::At(at));
    bench.plan([Finalize::ChangeRules]);
    assert_eq!(bench.upload().await.unwrap(), expected);
    assert_eq!(bench.waiting(), schedule::iso(at));
}

#[tokio::test]
async fn rejected_pages_of_a_draft_are_reported_without_asking_again() {
    let mut bench = Bench::new(3).await;
    bench.set_publish(Publish::Draft);
    bench.plan([Finalize::Reject(vec![1])]);
    let error = bench.upload().await.unwrap_err();
    assert!(matches!(error, Error::JobFailed { .. }), "{error:?}");
    assert_eq!(bench.finalizes(), 1);
    bench.upload().await.unwrap();
    assert_eq!(bench.waiting(), "draft");
}
