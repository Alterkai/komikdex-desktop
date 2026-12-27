//! What the library remembers on this computer, in the engine's database. Each
//! user opens its own connection, so a job records its work as it happens.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};

use crate::database;
use crate::engine::{OptimizeFormat, OptimizeSettings, OptimizedChapter};
use crate::error::Result;

const BACKUP_FOLDER: &str = "backup_folder";
const RULES_VERSION: &str = "rules_version";
const ALL_THREADS: &str = "optimize_all_threads";
const UPLOAD_QUALITY: &str = "upload_quality";
const OPTIMIZE: &str = "optimize";

pub(crate) struct LibraryStore(Mutex<Connection>);

pub(crate) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The settings as text, such as "webp 82 0 0 25".
fn settings_text(s: &OptimizeSettings) -> String {
    let format = match s.format {
        OptimizeFormat::Webp => "webp",
        OptimizeFormat::WebpLossless => "lossless",
    };
    let (quality, grays, max_width) = (s.quality, s.grays, s.max_width);
    format!("{format} {quality} {grays} {max_width} {}", s.min_saving)
}

fn parse_settings(text: &str) -> Option<OptimizeSettings> {
    let mut parts = text.split(' ');
    Some(OptimizeSettings {
        format: match parts.next()? {
            "webp" => OptimizeFormat::Webp,
            "lossless" => OptimizeFormat::WebpLossless,
            _ => return None,
        },
        quality: parts.next()?.parse().ok()?,
        grays: parts.next()?.parse().ok()?,
        max_width: parts.next()?.parse().ok()?,
        min_saving: parts.next()?.parse().ok()?,
    })
}

/// What a page that was not worth it was tried under. "cut" sets it apart from
/// the first version, which gave up on some long strips.
pub(crate) fn tried_under(rules: &str, settings: &OptimizeSettings) -> String {
    format!("{rules} cut {}", settings_text(settings))
}

/// A page not to convert (again): not worth it, or put back by the person.
pub(crate) struct Skip<'a> {
    pub entry: &'a str,
    pub manga_id: &'a str,
    pub chapter_id: &'a str,
    /// Empty when it holds whatever the rules are.
    pub rules: &'a str,
    pub version: &'a str,
}

impl LibraryStore {
    pub fn open(data_dir: &Path) -> Result<Self> {
        Ok(Self(Mutex::new(database::open(data_dir)?)))
    }

    fn db(&self) -> MutexGuard<'_, Connection> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn setting(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .db()
            .query_row(
                "SELECT value FROM library_settings WHERE key = ?1",
                [key],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.db().execute(
            "INSERT OR REPLACE INTO library_settings VALUES (?1, ?2)",
            [key, value],
        )?;
        Ok(())
    }

    pub fn forget_setting(&self, key: &str) -> Result<()> {
        self.db()
            .execute("DELETE FROM library_settings WHERE key = ?1", [key])?;
        Ok(())
    }

    pub fn backup_folder(&self) -> Result<Option<PathBuf>> {
        Ok(self.setting(BACKUP_FOLDER)?.map(PathBuf::from))
    }

    pub fn set_backup_folder(&self, folder: &Path) -> Result<()> {
        self.set_setting(BACKUP_FOLDER, &folder.to_string_lossy())
    }

    pub fn rules_version(&self) -> Result<String> {
        Ok(self.setting(RULES_VERSION)?.unwrap_or_default())
    }

    pub fn set_rules_version(&self, version: &str) -> Result<()> {
        self.set_setting(RULES_VERSION, version)
    }

    pub fn optimize_settings(&self) -> Result<OptimizeSettings> {
        let text = self.setting(OPTIMIZE)?.unwrap_or_default();
        Ok(parse_settings(&text).unwrap_or_default())
    }

    pub fn set_optimize_settings(&self, settings: &OptimizeSettings) -> Result<()> {
        self.set_setting(OPTIMIZE, &settings_text(settings))
    }

    /// `None` while uploads use the website's own quality.
    pub fn upload_quality(&self) -> Result<Option<u8>> {
        Ok(self.setting(UPLOAD_QUALITY)?.and_then(|q| q.parse().ok()))
    }

    pub fn set_upload_quality(&self, quality: Option<u8>) -> Result<()> {
        match quality {
            Some(quality) => self.set_setting(UPLOAD_QUALITY, &quality.to_string()),
            None => self.forget_setting(UPLOAD_QUALITY),
        }
    }

    pub fn all_threads(&self) -> Result<bool> {
        Ok(self.setting(ALL_THREADS)?.is_some_and(|value| value == "1"))
    }

    pub fn set_all_threads(&self, all: bool) -> Result<()> {
        self.set_setting(ALL_THREADS, if all { "1" } else { "0" })
    }

    pub fn skip(&self, skip: &Skip<'_>) -> Result<()> {
        self.db().execute(
            "INSERT OR REPLACE INTO library_skip VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                skip.entry,
                skip.manga_id,
                skip.chapter_id,
                skip.rules,
                skip.version
            ],
        )?;
        Ok(())
    }

    pub fn unskip(&self, entry: &str) -> Result<()> {
        self.db()
            .execute("DELETE FROM library_skip WHERE entry = ?1", [entry])?;
        Ok(())
    }

    pub fn skip_version(&self, chapter_id: &str, version: &str) -> Result<()> {
        self.db().execute(
            "UPDATE library_skip SET version = ?2 WHERE chapter_id = ?1",
            [chapter_id, version],
        )?;
        Ok(())
    }

    /// Brings a chapter's rows up to date with the pages it has now and returns
    /// the entries to leave alone under `rules`.
    pub fn skipped(
        &self,
        chapter_id: &str,
        version: &str,
        entries: &HashSet<&str>,
        rules: &str,
    ) -> Result<HashSet<String>> {
        let db = self.db();
        let rows: Vec<(String, String)> = db
            .prepare("SELECT entry, rules FROM library_skip WHERE chapter_id = ?1")?
            .query_map([chapter_id], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut skipped = HashSet::new();
        for (entry, of) in rows {
            if !entries.contains(entry.as_str()) || !(of.is_empty() || of == rules) {
                db.execute("DELETE FROM library_skip WHERE entry = ?1", [&entry])?;
            } else {
                skipped.insert(entry);
            }
        }
        db.execute(
            "UPDATE library_skip SET version = ?2 WHERE chapter_id = ?1",
            [chapter_id, version],
        )?;
        Ok(skipped)
    }

    /// Skipped pages per (chapter, version) under `rules`.
    pub fn skip_counts(&self, rules: &str) -> Result<HashMap<(String, String), usize>> {
        let db = self.db();
        let mut query = db.prepare(
            "SELECT chapter_id, version, COUNT(*) FROM library_skip
             WHERE rules = '' OR rules = ?1 GROUP BY chapter_id, version",
        )?;
        let rows = query.query_map([rules], |row| {
            Ok(((row.get(0)?, row.get(1)?), row.get::<_, i64>(2)? as usize))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Records pages that are (about to be) replaced, with what each saves.
    pub fn replaced(
        &self,
        chapter_id: &str,
        manga: &str,
        number: &str,
        pages: &[(String, u64)],
        until: u64,
    ) -> Result<()> {
        let mut db = self.db();
        let tx = db.transaction()?;
        for (entry, saved) in pages {
            tx.execute(
                "INSERT OR REPLACE INTO library_replaced VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    entry,
                    chapter_id,
                    manga,
                    number,
                    *saved as i64,
                    until as i64,
                    now() as i64
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// The replacement did not happen after all.
    pub fn not_replaced(&self, entries: &[(String, u64)]) -> Result<()> {
        for (entry, _) in entries {
            self.db()
                .execute("DELETE FROM library_replaced WHERE entry = ?1", [entry])?;
        }
        Ok(())
    }

    pub fn replaced_entries(&self, chapter_id: &str) -> Result<Vec<String>> {
        let db = self.db();
        let mut query = db.prepare("SELECT entry FROM library_replaced WHERE chapter_id = ?1")?;
        let rows = query.query_map([chapter_id], |row| row.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn forget_replaced(&self, chapter_id: &str) -> Result<()> {
        self.db().execute(
            "DELETE FROM library_replaced WHERE chapter_id = ?1",
            [chapter_id],
        )?;
        Ok(())
    }

    /// Chapters whose old pages can still be put back, newest first.
    pub fn optimized(&self) -> Result<Vec<OptimizedChapter>> {
        let db = self.db();
        db.execute(
            "DELETE FROM library_replaced WHERE chapter_id IN (
                 SELECT chapter_id FROM library_replaced GROUP BY chapter_id HAVING MAX(until) < ?1
             )",
            [now() as i64],
        )?;
        let mut query = db.prepare(
            "SELECT chapter_id, manga, number, COUNT(*), SUM(saved), MAX(until)
             FROM library_replaced GROUP BY chapter_id ORDER BY MAX(at) DESC, chapter_id",
        )?;
        let rows = query.query_map([], |row| {
            Ok(OptimizedChapter {
                id: row.get(0)?,
                manga: row.get(1)?,
                number: row.get(2)?,
                pages: row.get::<_, i64>(3)? as usize,
                saved: row.get::<_, i64>(4)? as u64,
                restorable_until: row.get::<_, i64>(5)? as u64,
                restoring: false,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_survive_being_written_down() {
        let settings = OptimizeSettings {
            format: OptimizeFormat::WebpLossless,
            quality: 60,
            grays: 16,
            max_width: 1600,
            min_saving: 10,
        };
        assert_eq!(parse_settings(&settings_text(&settings)), Some(settings));
        assert_eq!(parse_settings("avif 1 0 0 1"), None);
        assert_eq!(parse_settings(""), None);
    }

    #[test]
    fn pages_are_tried_again_under_other_settings() {
        let settings = OptimizeSettings::default();
        let tried = tried_under("v1", &settings);
        assert_ne!(tried, tried_under("v2", &settings));
        assert_ne!(tried, "v1", "the first version did not cut strips");
        let other = OptimizeSettings {
            quality: 60,
            ..settings
        };
        assert_ne!(tried_under("v1", &other), tried);
    }
}
