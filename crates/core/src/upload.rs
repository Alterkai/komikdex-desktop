//! Uploading one chapter, resumable at every step and never creating it twice.

mod store;

use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::{StreamExt, stream};
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, sleep};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::api::{Api, FinalizeRequest, Job, JobStatus, PresignFile, PresignRequest, is_transient};
use crate::error::{Error, PageFailure, Result};
use crate::events::{Event, Events};
use crate::hash_hex;
use crate::library::manifest::read_chapter;
use crate::pages::{PageFile, PageList, list_pages};
use crate::process::{ProcessOptions, keep_pages, process_pages};
use crate::project::Inserts;
use crate::rules::{ImageRules, WEBP};
use crate::schedule::{self, Publish};
use store::{PageRow, Processed, Record, State, Store};

const BATCH: usize = 50;
const PARALLEL_PUTS: usize = 4;
/// The server deletes staged files after 48 hours.
const KEY_LIFETIME_SECS: u64 = 24 * 60 * 60;
/// Processed pages of an upload nobody continued are deleted after this long.
const WORK_LIFETIME: Duration = Duration::from_secs(14 * 24 * 60 * 60);
const PRESIGN_ROUNDS: usize = 3;
const EXISTENCE_CHECKS: usize = 3;

#[derive(Debug, Clone)]
pub struct UploadRequest {
    pub folder: PathBuf,
    pub manga_id: String,
    pub group_id: i64,
    pub number: f64,
    pub title: Option<String>,
    pub publish: Publish,
    /// Other sites get this chapter too, so its processed pages stay until
    /// [`release`]; a site with the same image rules then uses them as they are.
    pub shared: bool,
    /// Extra pages among those of the folder.
    pub inserts: Option<Inserts>,
}

/// What became of a chapter that is on the website now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Uploaded {
    /// May differ from the request, when an earlier one had already made the chapter.
    pub publish: Publish,
    /// Published at once because its time had come, or nearly, before it was sent.
    pub late: bool,
}

impl Uploaded {
    fn new(request: &UploadRequest, publish: Publish) -> Self {
        let now = schedule::now();
        let scheduled = matches!(request.publish, Publish::At(_));
        Self {
            publish: match publish {
                Publish::At(at) if at <= now => Publish::Now,
                other => other,
            },
            late: scheduled && publish == Publish::Now && request.publish.due(now) == Publish::Now,
        }
    }
}

pub struct Uploader<'a> {
    pub api: &'a Api,
    /// Holds the progress database, processed pages and locks.
    pub data_dir: PathBuf,
    pub options: ProcessOptions,
    pub events: Events,
    pub cancel: CancellationToken,
}

/// Everything about one call that the steps share.
struct Run<'r> {
    request: &'r UploadRequest,
    id: String,
    store: Store,
    /// What a finalize for these same pages asked for, if one may have made the
    /// chapter already.
    sent: Option<Publish>,
}

enum Waited {
    Done,
    Failed(Job),
    /// The server no longer knows the job and the chapter is not there.
    Gone,
}

/// What makes two requests the same upload.
fn upload_id(api_base: &Url, request: &UploadRequest) -> String {
    hash_hex(&[
        api_base.as_str(),
        &request.manga_id,
        &request.group_id.to_string(),
        &request.number.to_string(),
    ])
}

fn lock(data_dir: &Path, id: &str) -> Result<File> {
    let dir = data_dir.join("locks");
    std::fs::create_dir_all(&dir)?;
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(format!("{id}.lock")))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(Error::Busy),
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}

/// The list of processed pages beside them, written once all are there.
const LIST: &str = "pages.json";

/// Start of the directory names that uploads of this folder share.
fn shared_prefix(folder: &Path) -> String {
    format!("{}-", &hash_hex(&[&folder.to_string_lossy()])[..16])
}

/// Named after what decides how the pages come out, so not after the version of
/// the rules, which every site has its own words for.
fn shared_work(
    folder: &Path,
    fingerprint: &str,
    rules: &ImageRules,
    quality: Option<u8>,
    backup: bool,
) -> String {
    let rules = ImageRules {
        version: String::new(),
        ..rules.clone()
    };
    let rules = serde_json::to_string(&rules).unwrap_or_default();
    let how = if backup { "backup" } else { "" };
    let quality = quality.map(|q| q.to_string());
    let mut parts = vec![fingerprint, &rules, how];
    parts.extend(quality.as_deref());
    let name = hash_hex(&parts);
    format!("{}{}", shared_prefix(folder), &name[..40])
}

fn is_shared(work: &str) -> bool {
    work.contains('-')
}

/// Leftover files only cost disk space, so failing to delete them is fine.
fn delete_work(data_dir: &Path, work: &str) {
    if !work.is_empty() && !is_shared(work) {
        let _ = std::fs::remove_dir_all(data_dir.join("work").join(work));
    }
}

/// Deletes processed pages that sites shared, but not those of the folders in
/// `keep` or of an unfinished upload.
pub(crate) fn release(data_dir: &Path, keep: &[&Path]) -> Result<()> {
    let Ok(entries) = std::fs::read_dir(data_dir.join("work")) else {
        return Ok(());
    };
    let keep: Vec<String> = keep.iter().map(|folder| shared_prefix(folder)).collect();
    let mut left: Vec<(String, PathBuf)> = entries
        .flatten()
        .map(|entry| {
            (
                entry.file_name().to_string_lossy().into_owned(),
                entry.path(),
            )
        })
        .filter(|(name, _)| is_shared(name) && !keep.iter().any(|p| name.starts_with(p)))
        .collect();
    if left.is_empty() {
        return Ok(());
    }
    let used = Store::open(data_dir)?.works()?;
    left.retain(|(name, _)| !used.contains(name));
    for (_, path) in left {
        let _ = std::fs::remove_dir_all(path);
    }
    Ok(())
}

/// The pages another upload left here, if they are complete.
fn processed(work: &Path) -> Option<Vec<Processed>> {
    let pages: Vec<Processed> =
        serde_json::from_slice(&std::fs::read(work.join(LIST)).ok()?).ok()?;
    let whole = pages
        .iter()
        .all(|page| is_whole(work, &page.file, page.size));
    (whole && !pages.is_empty()).then_some(pages)
}

fn is_whole(work: &Path, file: &str, size: u64) -> bool {
    std::fs::metadata(work.join(file)).is_ok_and(|m| m.len() == size)
}

/// Cleans up after a chapter the person gave up on. The processed pages go,
/// unless they are shared; the progress record stays if a finalize may have
/// reached the server, so adding the chapter again cannot create it twice.
pub fn abandon(data_dir: &Path, api_base: &Url, request: &UploadRequest) -> Result<()> {
    let id = upload_id(api_base, request);
    let _lock = lock(data_dir, &id)?;
    let store = Store::open(data_dir)?;
    let Some(record) = store.load(&id)? else {
        return Ok(());
    };
    delete_work(data_dir, &record.work);
    match record.state {
        State::Processing | State::Uploading => store.remove(&id),
        State::Finalizing | State::Polling => store.forget_work(&id),
    }
}

/// The pages of a folder with the extra ones among them. A backup has those it was
/// uploaded with, so it gets none.
pub(crate) fn sources(folder: &Path, inserts: Option<&Inserts>) -> Result<PageList> {
    let mut list = list_pages(folder)?;
    if let Some(inserts) = inserts
        && read_chapter(folder).is_none()
    {
        list.pages = inserts.apply(list.pages)?;
    }
    Ok(list)
}

async fn sources_of(request: &UploadRequest) -> Result<PageList> {
    let (folder, inserts) = (request.folder.clone(), request.inserts.clone());
    tokio::task::spawn_blocking(move || sources(&folder, inserts.as_ref()))
        .await
        .map_err(|e| Error::Io(std::io::Error::other(e)))?
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn fingerprint(pages: &[PageFile]) -> String {
    let parts: Vec<String> = pages
        .iter()
        .flat_map(|p| {
            let part = p.part.map(|part| format!("{part:?}"));
            [p.name.clone(), p.size.to_string(), p.modified.to_string()]
                .into_iter()
                .chain(part)
        })
        .collect();
    hash_hex(&parts.iter().map(String::as_str).collect::<Vec<_>>())
}

/// The website checks a chapter against one set of rules; only pages kept from a
/// backup need the uncompressed one.
fn compressed(pages: &[PageRow], rules: &ImageRules) -> bool {
    pages
        .iter()
        .all(|p| p.content_type == WEBP && p.size <= rules.max_bytes.compressed)
}

/// The website does not list chapters that are not published yet, so whether such
/// a chapter was made only shows when asking for it again is refused as a repeat.
fn unlisted(publish: Publish) -> bool {
    publish != Publish::Now
}

/// The pages were fine, so the job may have failed because the chapter exists.
fn may_be_a_repeat(job: &Job) -> bool {
    job.validation_errors.iter().flatten().next().is_none()
}

fn is_rules_conflict(error: &Error) -> bool {
    matches!(error, Error::Server { status: 409, message, .. }
        if message.to_lowercase().contains("aturan upload"))
}

impl Uploader<'_> {
    pub async fn upload_chapter(&self, request: &UploadRequest) -> Result<Uploaded> {
        if !request.number.is_finite() || request.number < 0.0 {
            return Err(Error::BadNumber);
        }
        let id = upload_id(self.api.base(), request);
        let _lock = lock(&self.data_dir, &id)?;
        self.sweep_work();
        let mut run = Run {
            request,
            id,
            store: Store::open(&self.data_dir)?,
            sent: None,
        };

        let record = run.store.load(&run.id)?;
        if self.guard(self.chapter_exists(request)).await? {
            // Ours, if a finalize had already been sent for these same pages.
            let sent = record.as_ref().filter(|r| r.was_sent());
            // A folder that can no longer be read cannot have been changed for a retry.
            let ours = match sent {
                Some(r) => sources_of(request)
                    .await
                    .map_or(true, |list| fingerprint(&list.pages) == r.fingerprint),
                None => false,
            };
            let sent = sent.map(|r| r.publish);
            if let Some(record) = &record {
                self.discard(&run, record)?;
            }
            return match sent {
                Some(publish) if ours => Ok(Uploaded::new(request, publish)),
                _ => Err(Error::DuplicateChapter(request.number.to_string())),
            };
        }

        let listed = sources_of(request).await?;
        for warning in listed.warnings {
            (self.events)(Event::Warning(warning));
        }
        let fingerprint = fingerprint(&listed.pages);
        run.sent = record
            .as_ref()
            .filter(|r| r.was_sent() && r.fingerprint == fingerprint)
            .map(|r| r.publish);

        if let Some(record) = &record
            && record.state == State::Polling
            && let Some(job_id) = &record.job_id
        {
            let same = record.fingerprint == fingerprint;
            match self.guard(self.wait_for_job(request, job_id)).await? {
                Waited::Done => {
                    self.discard(&run, record)?;
                    return match same {
                        true => Ok(Uploaded::new(request, record.publish)),
                        false => Err(Error::DuplicateChapter(request.number.to_string())),
                    };
                }
                // Asked for once more below, which tells whether it is there.
                Waited::Gone if unlisted(record.publish) => {
                    run.store.set_state(&run.id, State::Finalizing, None)?;
                }
                Waited::Failed(job) if unlisted(record.publish) && may_be_a_repeat(&job) => {
                    run.store.set_state(&run.id, State::Finalizing, None)?;
                }
                Waited::Failed(job) => {
                    let error = job_failed(&job, &run.store.pages(&run.id)?);
                    run.store.reset_uploads(&run.id)?;
                    run.sent = None;
                    if same {
                        return Err(error);
                    }
                }
                Waited::Gone => {
                    run.store.reset_uploads(&run.id)?;
                    run.sent = None;
                }
            }
        }

        let mut rules_changed = false;
        loop {
            match self.attempt(&mut run, &listed.pages, &fingerprint).await {
                Err(error) if is_rules_conflict(&error) => {
                    if rules_changed {
                        return Err(Error::RulesChanged);
                    }
                    rules_changed = true;
                    (self.events)(Event::RulesChanged);
                }
                result => return result,
            }
        }
    }

    /// Process (unless already done), upload what is missing, finalize.
    async fn attempt(
        &self,
        run: &mut Run<'_>,
        sources: &[PageFile],
        fingerprint: &str,
    ) -> Result<Uploaded> {
        let rules = self.guard(self.api.rules()).await?;
        let record = self.prepare(run, sources, fingerprint, &rules).await?;
        self.guard(self.upload_missing(run, &record, &rules))
            .await?;
        self.guard(self.finalize(run, &record, &rules)).await
    }

    fn work_root(&self) -> PathBuf {
        self.data_dir.join("work")
    }

    /// Only the files go: an upload that is continued later processes them again.
    fn sweep_work(&self) {
        let Ok(entries) = std::fs::read_dir(self.work_root()) else {
            return;
        };
        for entry in entries.flatten() {
            let old = entry
                .metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|at| at.elapsed().is_ok_and(|age| age > WORK_LIFETIME));
            if old {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }

    async fn guard<T>(&self, step: impl Future<Output = Result<T>>) -> Result<T> {
        if self.cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        self.cancel
            .run_until_cancelled(step)
            .await
            .unwrap_or(Err(Error::Cancelled))
    }

    async fn chapter_exists(&self, request: &UploadRequest) -> Result<bool> {
        let chapters = self.api.chapters(&request.manga_id).await?;
        Ok(chapters
            .iter()
            .any(|c| c.group_id() == Some(request.group_id) && c.number == request.number))
    }

    /// Like [`Self::chapter_exists`], giving a job that is still publishing a moment.
    async fn chapter_appears(&self, request: &UploadRequest) -> Result<bool> {
        for check in 0..EXISTENCE_CHECKS {
            if check > 0 {
                sleep(self.api.timing().job_poll).await;
            }
            match self.chapter_exists(request).await {
                Ok(true) => return Ok(true),
                // Nothing can be learnt until the app is updated.
                Err(error @ Error::Outdated { .. }) => return Err(error),
                // Unreachable counts as not seen; the state on disk stays for later.
                Ok(false) | Err(_) => {}
            }
        }
        Ok(false)
    }

    fn discard(&self, run: &Run<'_>, record: &Record) -> Result<()> {
        delete_work(&self.data_dir, &record.work);
        run.store.remove(&run.id)
    }

    /// The processed pages for exactly this folder and these rules.
    async fn prepare(
        &self,
        run: &Run<'_>,
        sources: &[PageFile],
        fingerprint: &str,
        rules: &ImageRules,
    ) -> Result<Record> {
        if let Some(record) = run.store.load(&run.id)? {
            let work = self.work_root().join(&record.work);
            let reusable = record.fingerprint == fingerprint
                && record.rules_version == rules.version
                && record.state != State::Processing
                && !record.work.is_empty()
                && run
                    .store
                    .pages(&run.id)?
                    .iter()
                    .all(|p| is_whole(&work, &p.file, p.size));
            if reusable {
                return Ok(record);
            }
            self.discard(run, &record)?;
        }

        let request = run.request;
        let backup = read_chapter(&request.folder).is_some();
        let record = Record {
            state: State::Processing,
            job_id: None,
            publish: Publish::Now,
            fingerprint: fingerprint.to_string(),
            rules_version: rules.version.clone(),
            work: match request.shared {
                true => shared_work(
                    &request.folder,
                    fingerprint,
                    rules,
                    self.options.quality,
                    backup,
                ),
                false => hash_hex(&[&run.id, fingerprint, &rules.version]),
            },
        };
        let work = self.work_root().join(&record.work);
        // From here on nobody else deletes the directory.
        run.store.begin(&run.id, &record)?;
        let ready = Record {
            state: State::Uploading,
            ..record
        };
        if request.shared
            && let Some(pages) = processed(&work)
        {
            run.store.set_pages(&run.id, &pages)?;
            return Ok(ready);
        }
        if work.exists() {
            std::fs::remove_dir_all(&work)?;
        }
        std::fs::create_dir_all(&work)?;

        let (sources, rules, options) = (sources.to_vec(), rules.clone(), self.options.clone());
        let (cancel, events) = (self.cancel.clone(), self.events.clone());
        let out = work.clone();
        let pages = tokio::task::spawn_blocking(move || {
            let kept = match backup {
                true => keep_pages(&sources, &rules, &out, &cancel, &events)?,
                false => None,
            };
            match kept {
                Some(pages) => Ok(pages),
                None => process_pages(&sources, &rules, &out, &options, &cancel, &events),
            }
        })
        .await
        .map_err(|e| Error::Io(std::io::Error::other(e)))??;
        let pages: Vec<Processed> = pages.iter().map(Processed::from).collect();
        if request.shared {
            let list = serde_json::to_vec(&pages).map_err(|e| Error::Io(e.into()))?;
            std::fs::write(work.join(LIST), list)?;
        }
        run.store.set_pages(&run.id, &pages)?;
        Ok(ready)
    }

    async fn upload_missing(
        &self,
        run: &Run<'_>,
        record: &Record,
        rules: &ImageRules,
    ) -> Result<()> {
        let work = self.work_root().join(&record.work);
        for round in 0.. {
            let pages = run.store.pages(&run.id)?;
            let total = pages.len();
            let missing: Vec<&PageRow> = pages
                .iter()
                .filter(|p| {
                    p.key.is_none()
                        || p.uploaded_at
                            .is_none_or(|at| now().saturating_sub(at) > KEY_LIFETIME_SECS)
                })
                .collect();
            if missing.is_empty() {
                break;
            }
            if round == PRESIGN_ROUNDS {
                return Err(Error::Storage(403));
            }
            let mut done = total - missing.len();
            let compress_images = compressed(&pages, rules);
            for batch in missing.chunks(BATCH) {
                let urls = self
                    .api
                    .presign(&PresignRequest {
                        manga_id: &run.request.manga_id,
                        group_id: run.request.group_id,
                        pipeline: "client",
                        rules_version: &rules.version,
                        compress_images,
                        files: batch
                            .iter()
                            .map(|p| PresignFile {
                                content_type: &p.content_type,
                                size: p.size,
                            })
                            .collect(),
                    })
                    .await?;
                if urls.len() != batch.len() {
                    return Err(Error::BadResponse(
                        "wrong number of upload addresses".into(),
                    ));
                }
                let puts: Vec<_> = batch
                    .iter()
                    .zip(urls)
                    .map(|(page, target)| {
                        let file = work.join(&page.file);
                        async move {
                            let sent = self
                                .api
                                .put_page(&target.url, &file, &page.content_type, page.size)
                                .await;
                            (page.index, target.key, sent)
                        }
                    })
                    .collect();
                let mut puts = stream::iter(puts).buffer_unordered(PARALLEL_PUTS);
                // The rest of the batch still finishes, so it need not be resent.
                let mut failure = None;
                while let Some((index, key, sent)) = puts.next().await {
                    match sent {
                        Ok(()) => {
                            run.store.mark_uploaded(&run.id, index, &key, now())?;
                            done += 1;
                            (self.events)(Event::PageUploaded { done, total });
                        }
                        // The address expired: the next round asks for a new one.
                        Err(Error::Storage(403)) => {}
                        Err(error) => failure = Some(error),
                    }
                }
                if let Some(error) = failure {
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    async fn finalize(
        &self,
        run: &mut Run<'_>,
        record: &Record,
        rules: &ImageRules,
    ) -> Result<Uploaded> {
        let request = run.request;
        let pages = run.store.pages(&run.id)?;
        let keys: Vec<String> = pages.iter().filter_map(|p| p.key.clone()).collect();
        let title = request
            .title
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty());
        let mut body = FinalizeRequest {
            manga_id: &request.manga_id,
            group_id: request.group_id,
            number: request.number,
            title,
            staging_keys: &keys,
            compress_images: compressed(&pages, rules),
            pipeline: "client",
            rules_version: &rules.version,
            draft: false,
            publish_at: None,
        };
        let mut resent = false;
        let mut checked = false;
        (self.events)(Event::Finalizing);
        loop {
            // Decided for every request, as time goes on between them.
            let publish = request.publish.due(schedule::now());
            body.draft = publish == Publish::Draft;
            body.publish_at = match publish {
                Publish::At(at) => Some(schedule::iso(at)),
                Publish::Now | Publish::Draft => None,
            };
            run.store
                .set_publish(&run.id, run.sent.unwrap_or(publish))?;
            run.store.set_state(&run.id, State::Finalizing, None)?;
            let error = match self.api.finalize(&body).await {
                Ok(job_id) => {
                    run.store.set_publish(&run.id, publish)?;
                    run.store
                        .set_state(&run.id, State::Polling, Some(&job_id))?;
                    match self.wait_for_job(request, &job_id).await? {
                        Waited::Done => {
                            self.discard(run, record)?;
                            return Ok(Uploaded::new(request, publish));
                        }
                        Waited::Failed(job) => {
                            // A job from a lost request may have created the chapter first.
                            if let Some(sent) = run.sent {
                                if self.chapter_appears(request).await? {
                                    self.discard(run, record)?;
                                    return Ok(Uploaded::new(request, sent));
                                }
                                if unlisted(sent) && may_be_a_repeat(&job) && !checked {
                                    checked = true;
                                    continue;
                                }
                            }
                            run.store.reset_uploads(&run.id)?;
                            return Err(job_failed(&job, &pages));
                        }
                        Waited::Gone if unlisted(publish) => {
                            // The next try finds out whether the chapter is there.
                            run.store.set_state(&run.id, State::Finalizing, None)?;
                            return Err(Error::FinalizeUnknown("the job is gone".into()));
                        }
                        Waited::Gone => {
                            run.store.reset_uploads(&run.id)?;
                            return Err(Error::JobFailed {
                                message: "Situs tidak menemukan proses unggahannya.".into(),
                                pages: Vec::new(),
                            });
                        }
                    }
                }
                Err(error) => error,
            };
            match error {
                _ if is_rules_conflict(&error) => {
                    run.store.set_state(&run.id, State::Uploading, None)?;
                    return Err(error);
                }
                Error::Server { status: 409, .. } => {
                    self.discard(run, record)?;
                    return match run.sent {
                        Some(sent) => Ok(Uploaded::new(request, sent)),
                        None => Err(Error::DuplicateChapter(request.number.to_string())),
                    };
                }
                // Refused outright, so this request created nothing.
                Error::Server {
                    status: 400..500, ..
                }
                | Error::SignedOut
                | Error::NotSignedIn
                | Error::Outdated { .. } => {
                    if run.sent.is_none() {
                        run.store.set_state(&run.id, State::Uploading, None)?;
                    }
                    return Err(error);
                }
                _ => {
                    let first = *run.sent.get_or_insert(publish);
                    if self.chapter_appears(request).await? {
                        self.discard(run, record)?;
                        return Ok(Uploaded::new(request, first));
                    }
                    if resent {
                        return Err(Error::FinalizeUnknown(Box::new(error)));
                    }
                    resent = true;
                }
            }
        }
    }

    async fn wait_for_job(&self, request: &UploadRequest, job_id: &str) -> Result<Waited> {
        let deadline = Instant::now() + self.api.timing().job_limit;
        (self.events)(Event::Waiting);
        loop {
            match self.api.job(job_id).await {
                Ok(job) if job.status == JobStatus::Done => return Ok(Waited::Done),
                Ok(job) if job.status == JobStatus::Failed => return Ok(Waited::Failed(job)),
                Ok(_) => {}
                Err(Error::Server { status: 404, .. }) => {
                    return Ok(match self.chapter_exists(request).await? {
                        true => Waited::Done,
                        false => Waited::Gone,
                    });
                }
                // Out of reach for so long, as after the computer slept, says
                // nothing about the job.
                Err(error) if is_transient(&error) && Instant::now() < deadline => {}
                Err(error) => return Err(error),
            }
            if Instant::now() >= deadline {
                return Err(Error::StillProcessing);
            }
            sleep(self.api.timing().job_poll).await;
        }
    }
}

/// Maps the server's page positions back to the files the user picked.
fn job_failed(job: &Job, pages: &[PageRow]) -> Error {
    let failures = job
        .validation_errors
        .iter()
        .flatten()
        .map(|e| PageFailure {
            file: pages
                .get(e.index)
                .map_or_else(|| format!("halaman {}", e.index + 1), |p| p.source.clone()),
            reason: e.message.clone(),
        })
        .collect();
    Error::JobFailed {
        message: job
            .error
            .clone()
            .unwrap_or_else(|| "penyebabnya tidak disebutkan.".into()),
        pages: failures,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_matches_the_shared_file() {
        let shared: serde_json::Value =
            serde_json::from_str(include_str!("../../../shared/rules.json")).unwrap();
        assert_eq!(
            shared["uploadLimits"]["maxFilesPerBatch"], BATCH,
            "uploadLimits.maxFilesPerBatch in shared/rules.json"
        );
    }
}
