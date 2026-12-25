//! Which chapters of a backup the website no longer has.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use crate::api::Api;
use crate::error::{Error, Result};
use crate::library::index::{self, Found};

fn gone<T: Default>(result: Result<T>) -> Result<T> {
    match result {
        Err(Error::Server { status: 404, .. }) => Ok(T::default()),
        other => other,
    }
}

/// The chapters a folder has a copy of, per site (see [`crate::site::home`]) by
/// manga and number.
pub(crate) async fn read(folder: PathBuf) -> Vec<(String, Vec<Found>)> {
    let scan = tokio::task::spawn_blocking(move || index::scan_chosen(&folder));
    let sites = scan.await.unwrap_or_default().sites;
    let mut all = Vec::new();
    for (home, index) in sites {
        let ids = index.chapters.keys();
        let mut backed: Vec<Found> = ids.filter_map(|id| index.chapter(id)).cloned().collect();
        backed.sort_by(|a, b| {
            let (a, b) = (&a.manifest, &b.manifest);
            (&a.manga_title, &a.manga_id)
                .cmp(&(&b.manga_title, &b.manga_id))
                .then(a.number.total_cmp(&b.number))
        });
        if !backed.is_empty() {
            all.push((home, backed));
        }
    }
    all.sort_by(|a, b| a.0.cmp(&b.0));
    all
}

/// The folders of those that the website does not have.
pub(crate) async fn missing(api: &Api, backed: &[Found]) -> Result<Vec<PathBuf>> {
    let library = match api.library().await {
        Ok(library) => Some(library),
        // The chapter lists below are enough on their own.
        Err(Error::Server { status: 404, .. }) => None,
        Err(error) => return Err(error),
    };
    let known: HashMap<&str, (&str, Option<i64>)> = library
        .iter()
        .flat_map(|l| &l.chapters)
        .map(|c| (c.id.as_str(), (c.manga_id.as_str(), c.group_id)))
        .collect();
    let mut lists = BTreeMap::new();
    let mut missing = Vec::new();
    for found in backed {
        let m = &found.manifest;
        if known.get(m.chapter_id.as_str()) == Some(&(m.manga_id.as_str(), m.group_id)) {
            continue;
        }
        if !lists.contains_key(&m.manga_id) {
            let chapters = gone(api.chapters(&m.manga_id).await)?;
            lists.insert(m.manga_id.clone(), chapters);
        }
        let there = lists[&m.manga_id]
            .iter()
            .any(|c| c.number == m.number && (m.group_id.is_none() || c.group_id() == m.group_id));
        if !there {
            missing.push(found.dir.clone());
        }
    }
    Ok(missing)
}
