//! What must survive a restart, kept next to the upload progress.

use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, params};

use crate::engine::MangaRef;
use crate::error::Result;

pub(super) struct Db(Connection);

/// Rows are JSON, so one unreadable row never takes the others with it.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Saved {
    pub drafts: Vec<String>,
    pub queue: Vec<String>,
    pub meta: String,
}

impl Db {
    fn try_open(path: &Path) -> Result<Self> {
        let db = Connection::open(path)?;
        db.busy_timeout(Duration::from_secs(10))?;
        db.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE IF NOT EXISTS engine_drafts (pos INTEGER PRIMARY KEY, data TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS engine_queue (pos INTEGER PRIMARY KEY, data TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS engine_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS engine_remembered (
                 series TEXT PRIMARY KEY, manga_id TEXT NOT NULL, title TEXT NOT NULL
             );",
        )?;
        Ok(Self(db))
    }

    /// A damaged database is set aside so the app still opens; `true` then.
    pub fn open(data_dir: &Path) -> Result<(Self, bool)> {
        let path = data_dir.join("uploads.db");
        match Self::try_open(&path) {
            Ok(db) => Ok((db, false)),
            Err(error) => {
                use rusqlite::ErrorCode::{DatabaseCorrupt, NotADatabase};
                let damaged = matches!(&error, crate::Error::Database(e)
                    if matches!(e.sqlite_error_code(), Some(DatabaseCorrupt | NotADatabase)));
                if !damaged {
                    return Err(error);
                }
                std::fs::rename(&path, data_dir.join("uploads.db.rusak"))?;
                for suffix in ["-wal", "-shm"] {
                    let _ = std::fs::remove_file(data_dir.join(format!("uploads.db{suffix}")));
                }
                Ok((Self::try_open(&path)?, true))
            }
        }
    }

    pub fn load(&self) -> Result<Saved> {
        let rows = |table: &str| -> Result<Vec<String>> {
            let mut query = self
                .0
                .prepare(&format!("SELECT data FROM {table} ORDER BY pos"))?;
            let rows = query.query_map([], |row| row.get::<_, String>(0))?;
            Ok(rows.filter_map(|r| r.ok()).collect())
        };
        let meta = self
            .0
            .query_row(
                "SELECT value FROM engine_meta WHERE key = 'state'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        Ok(Saved {
            drafts: rows("engine_drafts")?,
            queue: rows("engine_queue")?,
            meta: meta.unwrap_or_default(),
        })
    }

    pub fn save(&mut self, saved: &Saved) -> Result<()> {
        let tx = self.0.transaction()?;
        for (table, rows) in [
            ("engine_drafts", &saved.drafts),
            ("engine_queue", &saved.queue),
        ] {
            tx.execute(&format!("DELETE FROM {table}"), [])?;
            let mut insert = tx.prepare(&format!("INSERT INTO {table} VALUES (?1, ?2)"))?;
            for (pos, data) in rows.iter().enumerate() {
                insert.execute(params![pos as i64, data])?;
            }
        }
        tx.execute(
            "INSERT OR REPLACE INTO engine_meta VALUES ('state', ?1)",
            [&saved.meta],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn remember(&self, series: &str, manga: &MangaRef) -> Result<()> {
        self.0.execute(
            "INSERT OR REPLACE INTO engine_remembered VALUES (?1, ?2, ?3)",
            params![series, manga.id, manga.title],
        )?;
        Ok(())
    }

    /// A manga that no longer exists must not be filled in again.
    pub fn forget(&self, manga_id: &str) -> Result<()> {
        self.0.execute(
            "DELETE FROM engine_remembered WHERE manga_id = ?1",
            [manga_id],
        )?;
        Ok(())
    }

    pub fn remembered(&self, series: &str) -> Option<MangaRef> {
        self.0
            .query_row(
                "SELECT manga_id, title FROM engine_remembered WHERE series = ?1",
                [series],
                |row| {
                    Ok(MangaRef {
                        id: row.get(0)?,
                        title: row.get(1)?,
                    })
                },
            )
            .optional()
            .ok()
            .flatten()
    }
}
