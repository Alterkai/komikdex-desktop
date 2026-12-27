//! Chapters that are still on the website while files of their pages are gone:
//! finding them, and putting back the very files of a backup. Only a copy of
//! the same version of the chapter is used.

use std::io::Read;
use std::path::{Path, PathBuf};

use tokio::sync::watch;

use crate::api::{MissingPages, RepairOutcome};
use crate::error::{Error, Result};
use crate::library::index::{self, Index};
use crate::library::{Job, Report, job_message};
use crate::site;

/// The most pages one repair takes.
const AT_ONCE: usize = 50;

/// One chapter to look at.
#[derive(Debug, Clone)]
pub(crate) struct Target {
    pub id: String,
    /// Such as "Judul Manga chapter 12".
    pub name: String,
}

/// A chapter the website lacks files of.
#[derive(Debug, Clone)]
pub(crate) struct Gap {
    pub target: Target,
    pub images: usize,
    /// Of those, the ones the backup can give back.
    pub usable: usize,
}

struct File {
    index: usize,
    path: PathBuf,
    size: u64,
    content_type: String,
}

/// What the first bytes of a picture say it is.
fn sniffed(path: &Path) -> Option<&'static str> {
    let mut head = [0; 12];
    std::fs::File::open(path).ok()?.read_exact(&mut head).ok()?;
    match &head {
        [0xff, 0xd8, 0xff, ..] => Some("image/jpeg"),
        [0x89, b'P', b'N', b'G', ..] => Some("image/png"),
        [b'G', b'I', b'F', b'8', ..] => Some("image/gif"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P'] => Some("image/webp"),
        [_, _, _, _, b'f', b't', b'y', b'p', b'a', b'v', b'i', ..] => Some("image/avif"),
        _ => None,
    }
}

/// The files of the backup for what is missing; `None` for one it cannot give.
fn files(index: &Index, id: &str, missing: &MissingPages) -> Vec<(usize, Option<File>)> {
    let copy = index
        .chapters
        .get(id)
        .into_iter()
        .flatten()
        .filter(|found| found.manifest.version == missing.version);
    let copies: Vec<_> = copy.collect();
    let find = |at: usize, content_type: &str| {
        copies.iter().find_map(|found| {
            // Files are named by their place in the chapter.
            let page = found.manifest.pages.iter().find(|page| {
                let stem = page.file.split('.').next().unwrap_or_default();
                stem.parse::<usize>().is_ok_and(|number| number == at + 1)
            })?;
            let path = found.dir.join(&page.file);
            let size = std::fs::metadata(&path).ok()?.len();
            (size == page.bytes && sniffed(&path) == Some(content_type)).then(|| File {
                index: at,
                path,
                size,
                content_type: content_type.to_string(),
            })
        })
    };
    let pages = missing.missing.iter();
    pages
        .map(|page| (page.index, find(page.index, &page.content_type)))
        .collect()
}

/// The backup of this website in `folder`.
async fn backup_of(job: &Job, folder: Option<&Path>) -> Result<Index> {
    let Some(folder) = folder.map(Path::to_path_buf) else {
        return Ok(Index::default());
    };
    let home = site::home(job.api.base().as_str());
    tokio::task::spawn_blocking(move || index::scan_chosen(&folder).take(&home))
        .await
        .map_err(|e| Error::Io(std::io::Error::other(e)))
}

/// Ends the job for what ends every chapter, and otherwise words it for one.
fn of_chapter(error: Error) -> Result<String> {
    match error {
        Error::Cancelled | Error::SignedOut | Error::NotSignedIn | Error::Outdated { .. } => {
            Err(error)
        }
        Error::Server { status: 404, .. } => Ok("Chapter ini sudah tidak ada di situs.".into()),
        error => Ok(job_message(&error)),
    }
}

fn failure(job: &Job, target: &Target, message: String) {
    job.report(Report::Failure {
        chapter: target.name.clone(),
        message,
        known: false,
    });
}

/// Asks about every chapter and tells which ones lack files.
pub(crate) async fn check(job: &Job, folder: Option<PathBuf>, chapters: Vec<Target>) -> Result<()> {
    job.report(Report::Totals {
        chapters: chapters.len(),
        pages: 0,
    });
    let index = backup_of(job, folder.as_deref()).await?;
    for target in chapters {
        job.report(Report::Current(target.name.clone()));
        match job.online(|| job.api.missing_pages(&target.id)).await {
            Ok(missing) if !missing.missing.is_empty() => {
                let found = files(&index, &target.id, &missing);
                job.report(Report::Gap(Gap {
                    images: found.len(),
                    usable: found.iter().filter(|(_, file)| file.is_some()).count(),
                    target,
                }));
            }
            Ok(_) => {}
            Err(error) => failure(job, &target, of_chapter(error)?),
        }
        job.connected();
        job.report(Report::ChapterDone);
    }
    Ok(())
}

/// Puts back what the backup has of these chapters. Where an admin `requested`
/// them, the website learns which ones this computer cannot complete.
pub(crate) async fn repair(
    job: &Job,
    folder: PathBuf,
    gaps: Vec<Gap>,
    mut uploading: watch::Receiver<bool>,
    requested: bool,
) -> Result<()> {
    job.report(Report::Totals {
        chapters: gaps.len(),
        pages: gaps.iter().map(|gap| gap.usable).sum(),
    });
    let index = backup_of(job, Some(&folder)).await?;
    for gap in gaps {
        job.check()?;
        job.wait_for_uploads(&mut uploading).await?;
        job.report(Report::Current(gap.target.name.clone()));
        match chapter(job, &index, &gap.target.id).await {
            Ok(None) => {}
            Ok(Some(message)) => {
                failure(job, &gap.target, message);
                // A drive that was taken out says nothing about the backup.
                if requested && folder.is_dir() {
                    let id = std::slice::from_ref(&gap.target.id);
                    // Not learned now: the chapter is asked for again later.
                    let _ = job.guard(job.api.refuse_images(id, "UNUSABLE")).await?;
                }
            }
            Err(error) => failure(job, &gap.target, of_chapter(error)?),
        }
        job.connected();
        job.report(Report::ChapterDone);
    }
    Ok(())
}

/// Returns what could not be put back, in words.
async fn chapter(job: &Job, index: &Index, id: &str) -> Result<Option<String>> {
    // Asked again: the check may be old.
    let missing = job.online(|| job.api.missing_pages(id)).await?;
    let found = files(index, id, &missing);
    let lacking: Vec<usize> = found
        .iter()
        .filter(|(_, file)| file.is_none())
        .map(|(at, _)| at + 1)
        .collect();
    let files: Vec<File> = found.into_iter().filter_map(|(_, file)| file).collect();
    let mut wrong = Vec::new();
    for part in files.chunks(AT_ONCE) {
        let sizes: Vec<(usize, u64)> = part.iter().map(|f| (f.index, f.size)).collect();
        let slots = job.online(|| job.api.presign_repair(id, &sizes)).await?;
        let mut pages = Vec::new();
        for file in part {
            let slot = slots.iter().find(|slot| slot.index == file.index);
            let slot = slot.ok_or_else(|| Error::BadResponse("no upload address".into()))?;
            job.online(|| {
                job.api
                    .put_page(&slot.url, &file.path, &file.content_type, file.size)
            })
            .await?;
            job.report(Report::Bytes(file.size));
            job.report(Report::Page);
            pages.push((file.index, slot.key.clone()));
        }
        match job
            .guard(job.api.repair(id, &missing.version, &pages))
            .await??
        {
            RepairOutcome::Repaired => {}
            RepairOutcome::Changed => {
                return Ok(Some(
                    "Chapter ini sudah berubah di situs, jadi tidak diubah.".into(),
                ));
            }
            RepairOutcome::Rejected(pages) => {
                wrong.extend(
                    pages
                        .iter()
                        .map(|p| format!("halaman {}: {}", p.index + 1, p.message)),
                );
            }
        }
    }
    if !lacking.is_empty() {
        let numbers: Vec<String> = lacking.iter().take(10).map(usize::to_string).collect();
        wrong.push(format!(
            "cadangan tidak punya halaman {} dari versi ini",
            numbers.join(", ")
        ));
    }
    Ok((!wrong.is_empty()).then(|| wrong.join("; ")))
}
