//! Upload progress kept on disk so an interrupted run can continue.

use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, params};

use crate::error::Result;
use crate::process::OutputPage;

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
    pub fingerprint: String,
    pub rules_version: String,
    /// Directory name under the work root.
    pub work: String,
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
        let db = Connection::open(data_dir.join("uploads.db"))?;
        db.busy_timeout(Duration::from_secs(10))?;
        db.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;
             CREATE TABLE IF NOT EXISTS uploads (
                 id TEXT PRIMARY KEY,
                 state TEXT NOT NULL,
                 job_id TEXT,
                 fingerprint TEXT NOT NULL,
                 rules_version TEXT NOT NULL,
                 work TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS pages (
                 upload_id TEXT NOT NULL REFERENCES uploads(id) ON DELETE CASCADE,
                 idx INTEGER NOT NULL,
                 source TEXT NOT NULL,
                 file TEXT NOT NULL,
                 content_type TEXT NOT NULL,
                 size INTEGER NOT NULL,
                 key TEXT,
                 uploaded_at INTEGER,
                 PRIMARY KEY (upload_id, idx)
             );",
        )?;
        Ok(Self(Mutex::new(db)))
    }

    fn db(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn load(&self, id: &str) -> Result<Option<Record>> {
        let record = self
            .db()
            .query_row(
                "SELECT state, job_id, fingerprint, rules_version, work FROM uploads WHERE id = ?1",
                [id],
                |row| {
                    Ok(Record {
                        state: State::from_name(&row.get::<_, String>(0)?),
                        job_id: row.get(1)?,
                        fingerprint: row.get(2)?,
                        rules_version: row.get(3)?,
                        work: row.get(4)?,
                    })
                },
            )
            .optional()?;
        Ok(record)
    }

    pub fn begin(&self, id: &str, record: &Record) -> Result<()> {
        self.remove(id)?;
        self.db().execute(
            "INSERT INTO uploads VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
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
    pub fn set_pages(&self, id: &str, pages: &[OutputPage]) -> Result<()> {
        let mut db = self.db();
        let tx = db.transaction()?;
        for (index, page) in pages.iter().enumerate() {
            let file = page.path.file_name().unwrap_or_default().to_string_lossy();
            tx.execute(
                "INSERT INTO pages VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, NULL)",
                params![
                    id,
                    index as i64,
                    page.source,
                    file,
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

    /// The server dropped the staged files: every page has to be sent again.
    pub fn reset_uploads(&self, id: &str) -> Result<()> {
        self.db().execute(
            "UPDATE pages SET key = NULL, uploaded_at = NULL WHERE upload_id = ?1",
            [id],
        )?;
        self.set_state(id, State::Uploading, None)
    }

    pub fn remove(&self, id: &str) -> Result<()> {
        self.db()
            .execute("DELETE FROM uploads WHERE id = ?1", [id])?;
        Ok(())
    }
}
