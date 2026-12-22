//! Works out how much smaller the heavy pages would get under several settings,
//! from a few of them spread over the chapters.

use std::path::Path;
use std::sync::Arc;

use futures_util::{StreamExt, stream};
use tokio_util::sync::CancellationToken;

use crate::api::{Api, LibraryChapter};
use crate::engine::OptimizeSettings;
use crate::error::Error;
use crate::library::optimize::{Converted, convert, is_heavy};
use crate::library::preview::{Failure, fetch};
use crate::process::{self, Budget};
use crate::rules::ImageRules;

const PAGES: usize = 6;
const PARALLEL: usize = 3;
const MEMORY: u64 = 256 << 20;

/// What was found out about the sampled pages, in bytes.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Measured {
    pub pages: usize,
    pub before: u64,
    /// For each of the settings; a page that would stay counts as it is.
    pub after: Vec<u64>,
}

/// Which heavy pages to look at, as (chapter, how many heavy pages before it):
/// evenly spread, so that long chapters weigh more.
fn places(heavy: &[usize]) -> Vec<(usize, usize)> {
    let total: usize = heavy.iter().sum();
    let count = total.min(PAGES);
    (0..count)
        .filter_map(|i| {
            let mut left = (2 * i + 1) * total / (2 * count);
            for (chapter, pages) in heavy.iter().enumerate() {
                if left < *pages {
                    return Some((chapter, left));
                }
                left -= pages;
            }
            None
        })
        .collect()
}

/// What measuring any page takes.
struct Trial<'a> {
    api: &'a Api,
    rules: ImageRules,
    tries: Arc<[OptimizeSettings]>,
    budget: Arc<Budget>,
    cancel: CancellationToken,
}

/// The size of the page and what each of the settings would leave of it.
async fn measure(
    trial: &Trial<'_>,
    chapter: &LibraryChapter,
    nth: usize,
    file: &Path,
) -> Result<Option<(u64, Vec<u64>)>, Failure> {
    let api = trial.api;
    let detail = api.library_chapter(&chapter.id).await?;
    let urls: Vec<_> = detail
        .pages
        .iter()
        .filter(|p| is_heavy(&p.entry))
        .filter_map(|p| p.url.as_ref())
        .collect();
    let Some(url) = urls.get(nth % urls.len().max(1)) else {
        return Ok(None);
    };
    let data = match fetch(api, url, file).await {
        Ok(data) => data,
        // Missing files say nothing about the others.
        Err(Failure::Says(_)) => return Ok(None),
        Err(failure) => return Err(failure),
    };
    let (rules, tries) = (trial.rules.clone(), trial.tries.clone());
    let (budget, cancel) = (trial.budget.clone(), trial.cancel.clone());
    let measured = tokio::task::spawn_blocking(move || {
        let _priority = process::LowPriority::new();
        let before = data.len() as u64;
        let mut after = Vec::with_capacity(tries.len());
        for settings in tries.iter() {
            after.push(match convert(&data, &rules, settings, &budget, &cancel)? {
                Converted::Smaller(files) => files.iter().map(|f| f.len() as u64).sum(),
                Converted::NotWorth | Converted::Unreadable => before,
            });
        }
        Ok::<_, Error>(Some((before, after)))
    });
    Ok(measured
        .await
        .map_err(|e| Error::Io(std::io::Error::other(e)))??)
}

pub(crate) async fn run(
    api: &Api,
    chapters: Vec<LibraryChapter>,
    tries: Vec<OptimizeSettings>,
    work: &Path,
    cancel: CancellationToken,
) -> Result<Measured, Failure> {
    std::fs::create_dir_all(work).map_err(Error::Io)?;
    let rules = api.rules().await?;
    let heavy: Vec<usize> = chapters.iter().map(|c| c.heavy_pages).collect();
    let mut total = Measured {
        after: vec![0; tries.len()],
        ..Default::default()
    };
    let trial = Trial {
        api,
        rules,
        tries: tries.into(),
        budget: Arc::new(Budget::new(MEMORY)),
        cancel: cancel.clone(),
    };
    let work: Vec<_> = places(&heavy)
        .into_iter()
        .enumerate()
        .map(|(i, (chapter, nth))| {
            let file = work.join(i.to_string());
            let (trial, chapter) = (&trial, &chapters[chapter]);
            async move { measure(trial, chapter, nth, &file).await }
        })
        .collect();
    let mut pages = stream::iter(work).buffer_unordered(PARALLEL);
    loop {
        let page = tokio::select! {
            () = cancel.cancelled() => return Err(Error::Cancelled.into()),
            page = pages.next() => page,
        };
        let Some(page) = page else { break };
        let Some((before, after)) = page? else {
            continue;
        };
        total.pages += 1;
        total.before += before;
        for (sum, bytes) in total.after.iter_mut().zip(after) {
            *sum += bytes;
        }
    }
    if total.pages == 0 {
        return Err(Failure::Says("Tidak ada halaman yang bisa dihitung."));
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_are_spread_over_the_chapters() {
        assert_eq!(places(&[]), []);
        assert_eq!(places(&[0, 2]), [(1, 0), (1, 1)]);
        assert_eq!(
            places(&[30, 0, 30]),
            [(0, 5), (0, 15), (0, 25), (2, 5), (2, 15), (2, 25)]
        );
        // A long chapter gets most of them.
        let long = places(&[2, 100, 2]);
        assert_eq!(long.len(), PAGES);
        assert!(long.iter().all(|p| p.0 == 1));
    }
}
