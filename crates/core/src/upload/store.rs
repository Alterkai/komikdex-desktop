//! Upload progress kept on disk so an interrupted run can continue.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Mutex;

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::database;
use crate::error::Result;
use crate::process::OutputPage;
use crate::schedule::Publish;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum State {
    Processing,
    Uploading,
    /// A finalize request was sent and its outcome is not known.
    Finalizing,
    /// A finalize job exists.
    Polling,
}

impl State {
    fn name(self) -> &'static str {
        match self {
            Self::Processing => "processing",
            Self::Uploading => "uploading",
            Self::Finalizing => "finalizing",
            Self::Polling => "polling",
        }
    }

    fn from_name(name: &str) -> Self {
        match name {
            "uploading" => Self::Uploading,
            "finalizing" => Self::Finalizing,
            "polling" => Self::Polling,
            _ => Self::Processing,
        }
    }
}

pub(super) struct Record {
    pub state: State,
    pub job_id: Option<String>,
    /// What the finalize that may have reached the server asked for.
    pub publish: Publish,
    pub fingerprint: String,
    pub rules_version: String,
    /// Directory name under the work root.
    pub work: String,
}

impl Record {
    /// A finalize request went out that may have made the chapter.
    pub fn was_sent(&self) -> bool {
        matches!(self.state, State::Finalizing | State::Polling)
    }
}

/// A page ready to be sent.
#[derive(Serialize, Deserialize)]
pub(super) struct Processed {
    pub source: String,
    /// Name in the work directory.
    pub file: String,
    pub content_type: String,
    pub size: u64,
}

impl From<&OutputPage> for Processed {
    fn from(page: &OutputPage) -> Self {
        let file = page.path.file_name().unwrap_or_default();
        Self {
            source: page.source.clone(),
            file: file.to_string_lossy().into_owned(),
            content_type: page.content_type.to_string(),
            size: page.size,
        }
    }
}

pub(super) struct PageRow {
    pub index: usize,
    pub source: String,
    pub file: String,
    pub content_type: String,
    pub size: u64,
    pub key: Option<String>,
    /// Seconds since the epoch.
    pub uploaded_at: Option<u64>,
}

pub(super) struct Store(Mutex<Connection>);

impl Store {
    pub fn open(data_dir: &Path) -> Result<Self> {
        Ok(Self(Mutex::new(database::open(data_dir)?)))
    }

    fn db(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn load(&self, id: &str) -> Result<Option<Record>> {
        let record = self
            .db()
            .query_row(
                "SELECT state, job_id, fingerprint, rules_version, work, publish
                 FROM uploads WHERE id = ?1",
                [id],
                |row| {
                    Ok(Record {
                        state: State::from_name(&row.get::<_, String>(0)?),
                        job_id: row.get(1)?,
                        fingerprint: row.get(2)?,
                        rules_version: row.get(3)?,
                        work: row.get(4)?,
                        publish: row
                            .get::<_, Option<String>>(5)?
                            .and_then(|text| serde_json::from_str(&text).ok())
                            .unwrap_or_default(),
                    })
                },
            )
            .optional()?;
        Ok(record)
    }

    pub fn begin(&self, id: &str, record: &Record) -> Result<()> {
        self.remove(id)?;
        self.db().execute(
            "INSERT INTO uploads (id, state, job_id, fingerprint, rules_version, work)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                id,
                record.state.name(),
                record.job_id,
                record.fingerprint,
                record.rules_version,
                record.work
            ],
        )?;
        Ok(())
    }

    /// Records every processed page at once and moves on to uploading.
    pub fn set_pages(&self, id: &str, pages: &[Processed]) -> Result<()> {
        let mut db = self.db();
        let tx = db.transaction()?;
        for (index, page) in pages.iter().enumerate() {
            tx.execute(
                "INSERT INTO pages VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, NULL)",
                params![
                    id,
                    index as i64,
                    page.source,
                    page.file,
                    page.content_type,
                    page.size as i64
                ],
            )?;
        }
        tx.execute(
            "UPDATE uploads SET state = ?2 WHERE id = ?1",
            params![id, State::Uploading.name()],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn pages(&self, id: &str) -> Result<Vec<PageRow>> {
        let db = self.db();
        let mut query = db.prepare(
            "SELECT idx, source, file, content_type, size, key, uploaded_at
             FROM pages WHERE upload_id = ?1 ORDER BY idx",
        )?;
        let rows = query.query_map([id], |row| {
            Ok(PageRow {
                index: row.get::<_, i64>(0)? as usize,
                source: row.get(1)?,
                file: row.get(2)?,
                content_type: row.get(3)?,
                size: row.get::<_, i64>(4)? as u64,
                key: row.get(5)?,
                uploaded_at: row.get::<_, Option<i64>>(6)?.map(|t| t as u64),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn mark_uploaded(&self, id: &str, index: usize, key: &str, at: u64) -> Result<()> {
        self.db().execute(
            "UPDATE pages SET key = ?3, uploaded_at = ?4 WHERE upload_id = ?1 AND idx = ?2",
            params![id, index as i64, key, at as i64],
        )?;
        Ok(())
    }

    pub fn set_state(&self, id: &str, state: State, job_id: Option<&str>) -> Result<()> {
        self.db().execute(
            "UPDATE uploads SET state = ?2, job_id = ?3 WHERE id = ?1",
            params![id, state.name(), job_id],
        )?;
        Ok(())
    }

    /// Before each finalize request, or once its answer is there: what it asks for.
    pub fn set_publish(&self, id: &str, publish: Publish) -> Result<()> {
        self.db().execute(
            "UPDATE uploads SET publish = ?2 WHERE id = ?1",
            params![id, serde_json::to_string(&publish).unwrap_or_default()],
        )?;
        Ok(())
    }

    /// The server dropped the staged files: every page has to be sent again.
    pub fn reset_uploads(&self, id: &str) -> Result<()> {
        self.db().execute(
            "UPDATE pages SET key = NULL, uploaded_at = NULL WHERE upload_id = ?1",
            [id],
        )?;
        self.set_state(id, State::Uploading, None)
    }

    /// The processed pages are given up, but not what was sent.
    pub fn forget_work(&self, id: &str) -> Result<()> {
        self.db()
            .execute("UPDATE uploads SET work = '' WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Work directories that unfinished uploads use.
    pub fn works(&self) -> Result<HashSet<String>> {
        let db = self.db();
        let mut query = db.prepare("SELECT work FROM uploads")?;
        let rows = query.query_map([], |row| row.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn remove(&self, id: &str) -> Result<()> {
        self.db()
            .execute("DELETE FROM uploads WHERE id = ?1", [id])?;
        Ok(())
    }
}
