//! The backup network: telling KomikDex what this computer holds. The website
//! only keeps the record; computers do not talk to each other. Nothing is sent
//! before the person said yes, and a website without it is left alone.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::api::{Api, BackupReport, Backups, SavedChapter};
use crate::error::{Error, Result};
use crate::library::index;
use crate::library::store::LibraryStore;
use crate::library::time::unix_seconds;
use crate::site;

/// The most of each list in one request.
const AT_ONCE: usize = 1000;
/// The setting of the scope of the newest backup of KomikDex.
const SCOPE: &str = "backup_scope";

/// What happens when an admin asks for lost images that are saved here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Sends {
    Auto,
    Ask,
    Never,
}

impl Sends {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Auto => "AUTO",
            Self::Ask => "ASK",
            Self::Never => "NEVER",
        }
    }
}

/// Lost images of a chapter that an admin asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub chapter: String,
    /// Such as "Judul Manga chapter 12".
    pub name: String,
    pub images: usize,
}

/// What the person answered, per account. Only the engine writes it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Consent {
    pub join: Option<bool>,
    /// The question was shown.
    pub asked: bool,
    /// `None` until the person has answered; then nothing is looked for.
    pub sends: Option<Sends>,
}

/// What the website was told, per account. Only [`sync`] writes it.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Sent {
    /// Chapter id to version.
    chapters: BTreeMap<String, String>,
    /// A report of everything was started and not finished.
    unfinished: bool,
    folder: PathBuf,
    /// How many the website had on record after the last report.
    count: usize,
    bytes: u64,
    scope: String,
}

fn consent_key(user: i64) -> String {
    format!("network_consent/{user}")
}

fn sent_key(user: i64) -> String {
    format!("network_sent/{user}")
}

fn read<T: Default + for<'de> Deserialize<'de>>(store: &LibraryStore, key: &str) -> Result<T> {
    let text = store.setting(key)?.unwrap_or_default();
    Ok(serde_json::from_str(&text).unwrap_or_default())
}

fn write(store: &LibraryStore, key: &str, value: &impl Serialize) -> Result<()> {
    store.set_setting(key, &serde_json::to_string(value).unwrap_or_default())
}

impl LibraryStore {
    pub(crate) fn network_consent(&self, user: i64) -> Result<Consent> {
        read(self, &consent_key(user))
    }

    pub(crate) fn set_network_consent(&self, user: i64, consent: Consent) -> Result<()> {
        write(self, &consent_key(user), &consent)
    }

    pub(crate) fn set_backup_scope(&self, scope: &str) -> Result<()> {
        self.set_setting(SCOPE, scope)
    }
}

/// What the window is told.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Network {
    /// `None` until the person has answered.
    pub joined: Option<bool>,
    pub asked: bool,
    /// Chapters on record for this computer.
    pub reported: usize,
    /// Unix seconds.
    pub reported_at: Option<i64>,
    /// Ids of the mangas with a chapter that nobody holds.
    pub without_copy: Vec<String>,
    /// `None` until the person has answered.
    pub sends: Option<Sends>,
    /// Those that wait for a yes or no.
    pub requests: Vec<Request>,
}

/// What one look at the website ended with.
#[derive(Debug)]
pub(crate) struct Synced {
    pub user: i64,
    pub network: Network,
}

/// Chapters in the backup, completely there, with their versions and size.
fn holdings(folder: &Path, home: &str) -> (BTreeMap<String, String>, u64) {
    let index = index::scan(folder).take(home);
    let mut held = HashMap::new();
    for id in index.chapters.keys() {
        if let Some(found) = index.chapter(id).filter(|found| found.complete) {
            let bytes: u64 = found.manifest.pages.iter().map(|p| p.bytes).sum();
            held.insert(id.clone(), (found.manifest.version.clone(), bytes));
        }
    }
    let bytes = held.values().map(|(_, bytes)| bytes).sum();
    let chapters = held.into_iter().map(|(id, (version, _))| (id, version));
    (chapters.collect(), bytes)
}

/// Sends what changed in the backup of `folder`, or takes the record back.
/// `None` is a website that knows nothing of this. Whatever did not get through
/// is made up for at a later call.
pub(crate) async fn sync(
    api: &Api,
    store: &LibraryStore,
    folder: Option<&Path>,
) -> Result<Option<Synced>> {
    let status = match api.backups().await {
        Err(Error::Server { status: 404, .. }) => return Ok(None),
        status => status?,
    };
    let user = api.me().await?.user.id;
    let key = sent_key(user);
    let status = if store.network_consent(user)?.join == Some(true) {
        report(api, store, user, folder, status).await?
    } else {
        status
    };
    // Said no, maybe only while the report was under way.
    let consent = store.network_consent(user)?;
    let on_record = status.reported > 0 || store.setting(&key)?.is_some();
    let status = if consent.join == Some(false) && on_record {
        api.forget_backups().await?;
        store.forget_setting(&key)?;
        api.backups().await?
    } else {
        status
    };
    let without = status.network.iter().filter(|manga| manga.copies == 0);
    Ok(Some(Synced {
        user,
        network: Network {
            joined: consent.join,
            asked: consent.asked,
            reported: status.reported,
            reported_at: status
                .reported_at
                .as_deref()
                .and_then(unix_seconds)
                .and_then(|at| i64::try_from(at).ok()),
            without_copy: without.map(|manga| manga.manga_id.clone()).collect(),
            sends: consent.sends,
            requests: Vec::new(),
        },
    }))
}

/// Returns what the website has on record afterwards.
async fn report(
    api: &Api,
    store: &LibraryStore,
    user: i64,
    folder: Option<&Path>,
    status: Backups,
) -> Result<Backups> {
    // A drive that is not there says nothing about what was lost.
    let Some(folder) = folder.filter(|folder| folder.is_dir()) else {
        return Ok(status);
    };
    let key = sent_key(user);
    let new = store.setting(&key)?.is_none();
    let mut sent: Sent = read(store, &key)?;
    let (from, home) = (folder.to_path_buf(), site::home(api.base().as_str()));
    let (held, bytes) = tokio::task::spawn_blocking(move || holdings(&from, &home))
        .await
        .map_err(|e| Error::Io(std::io::Error::other(e)))?;
    let scope = store.setting(SCOPE)?.unwrap_or_else(|| "CHOSEN".into());
    let full = new || sent.unfinished || sent.folder != folder || status.reported != sent.count;
    let saved: Vec<SavedChapter> = held
        .iter()
        .filter(|(id, version)| full || sent.chapters.get(*id) != Some(version))
        .map(|(id, version)| SavedChapter {
            id: id.clone(),
            version: version.clone(),
        })
        .collect();
    let removed: Vec<String> = match full {
        true => Vec::new(),
        false => sent
            .chapters
            .keys()
            .filter(|id| !held.contains_key(*id))
            .cloned()
            .collect(),
    };
    let same = (bytes, &scope) == (sent.bytes, &sent.scope);
    if !full && saved.is_empty() && removed.is_empty() && same {
        return Ok(status);
    }
    if full {
        sent = Sent {
            unfinished: true,
            folder: folder.to_path_buf(),
            ..Sent::default()
        };
    }
    // Before sending: from here on there may be a record to take back.
    write(store, &key, &sent)?;
    let parts = saved.len().max(removed.len()).div_ceil(AT_ONCE).max(1);
    let (mut saved, mut removed) = (saved.into_iter(), removed.into_iter());
    let name = match scope.as_str() {
        "GROUPS" => "GROUPS",
        "ALL" => "ALL",
        _ => "CHOSEN",
    };
    for part in 0..parts {
        if store.network_consent(user)?.join != Some(true) {
            return api.backups().await;
        }
        let report = BackupReport {
            full: full && part == 0,
            scope: name,
            bytes,
            saved: saved.by_ref().take(AT_ONCE).collect(),
            removed: removed.by_ref().take(AT_ONCE).collect(),
        };
        api.report_backups(&report).await?;
        for chapter in report.saved {
            sent.chapters.insert(chapter.id, chapter.version);
        }
        for id in &report.removed {
            sent.chapters.remove(id);
        }
        write(store, &key, &sent)?;
    }
    let status = api.backups().await?;
    sent.unfinished = false;
    (sent.count, sent.bytes, sent.scope) = (status.reported, bytes, scope);
    write(store, &key, &sent)?;
    Ok(status)
}
