//! Which chapters of a backup the website no longer has.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use crate::api::Api;
use crate::error::{Error, Result};
use crate::library::index::{self, Found};

pub(crate) enum Plan {
    /// The folder holds no backup.
    NoBackup,
    /// Folders of the missing chapters, by manga and number; may be empty.
    Missing(Vec<PathBuf>),
}

fn gone<T: Default>(result: Result<T>) -> Result<T> {
    match result {
        Err(Error::Server { status: 404, .. }) => Ok(T::default()),
        other => other,
    }
}

pub(crate) async fn plan(api: &Api, folder: &Path) -> Result<Plan> {
    let folder = folder.to_path_buf();
    let index = tokio::task::spawn_blocking(move || index::scan_chosen(&folder))
        .await
        .map_err(|e| Error::Io(std::io::Error::other(e)))?;
    let mut backed: Vec<&Found> = index
        .chapters
        .keys()
        .filter_map(|id| index.chapter(id))
        .collect();
    if backed.is_empty() {
        return Ok(Plan::NoBackup);
    }
    backed.sort_by(|a, b| {
        let (a, b) = (&a.manifest, &b.manifest);
        (&a.manga_title, &a.manga_id)
            .cmp(&(&b.manga_title, &b.manga_id))
            .then(a.number.total_cmp(&b.number))
    });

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
    Ok(Plan::Missing(missing))
}
