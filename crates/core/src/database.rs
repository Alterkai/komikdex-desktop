//! The one database file on this computer, `uploads.db`: opening it and bringing
//! it up to date.

use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, TransactionBehavior};

use crate::error::{Error, Result};

pub(crate) const FILE: &str = "uploads.db";

/// Each step brings the database from its place in this list to the next version,
/// which is kept as `user_version`. Released steps never change.
const MIGRATIONS: &[&str] = &[
    // What 1.0.0 made, still without a version. It made the tables one by one, so
    // any of them may be there already.
    "CREATE TABLE IF NOT EXISTS engine_drafts (pos INTEGER PRIMARY KEY, data TEXT NOT NULL);
     CREATE TABLE IF NOT EXISTS engine_queue (pos INTEGER PRIMARY KEY, data TEXT NOT NULL);
     CREATE TABLE IF NOT EXISTS engine_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
     CREATE TABLE IF NOT EXISTS engine_remembered (
         series TEXT PRIMARY KEY, manga_id TEXT NOT NULL, title TEXT NOT NULL
     );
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
     );
     CREATE TABLE IF NOT EXISTS library_settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
     CREATE TABLE IF NOT EXISTS library_skip (
         entry TEXT PRIMARY KEY, manga_id TEXT NOT NULL, chapter_id TEXT NOT NULL,
         rules TEXT NOT NULL, version TEXT NOT NULL
     );
     CREATE TABLE IF NOT EXISTS library_replaced (
         entry TEXT PRIMARY KEY, chapter_id TEXT NOT NULL, manga TEXT NOT NULL,
         number TEXT NOT NULL, saved INTEGER NOT NULL, until INTEGER NOT NULL,
         at INTEGER NOT NULL
     );",
    // 1.1.0: what the last finalize request asked for, as JSON; null is "now".
    "ALTER TABLE uploads ADD COLUMN publish TEXT;",
    // More than one site. What was remembered so far is about KomikDex, site 0, as
    // is every older row of the drafts and the queue.
    "CREATE TABLE engine_sites (pos INTEGER PRIMARY KEY, data TEXT NOT NULL);
     CREATE TABLE engine_titles (
         site INTEGER NOT NULL, series TEXT NOT NULL, manga_id TEXT NOT NULL,
         title TEXT NOT NULL, PRIMARY KEY (site, series)
     );
     INSERT INTO engine_titles SELECT 0, series, manga_id, title FROM engine_remembered;
     DROP TABLE engine_remembered;",
];

fn version(db: &Connection) -> Result<usize> {
    let version: i64 = db.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    // Nothing of ours writes a negative one, so it is not ours to change.
    let version = usize::try_from(version).unwrap_or(usize::MAX);
    match version > MIGRATIONS.len() {
        true => Err(Error::NewerData),
        false => Ok(version),
    }
}

/// The database, made or brought up to date where needed. One that a newer
/// version of the app has changed is left as it is.
pub(crate) fn open(data_dir: &Path) -> Result<Connection> {
    let path = data_dir.join(FILE);
    let mut db = Connection::open(&path)?;
    db.busy_timeout(Duration::from_secs(10))?;
    let current = version(&db)?;
    db.execute_batch("PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON;")?;
    if current < MIGRATIONS.len() {
        migrate(&mut db, &path)?;
    }
    Ok(db)
}

fn migrate(db: &mut Connection, path: &Path) -> Result<()> {
    // Nobody else writes from here on, so the copy is of exactly what is changed.
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // kdx may have done it in the meantime.
    let from = version(&tx)?;
    if from == MIGRATIONS.len() {
        return Ok(());
    }
    let used: bool = tx.query_row("SELECT EXISTS (SELECT 1 FROM sqlite_master)", [], |row| {
        row.get(0)
    })?;
    if used {
        copy(path, from)?;
    }
    for step in &MIGRATIONS[from..] {
        tx.execute_batch(step)?;
    }
    tx.pragma_update(None, "user_version", MIGRATIONS.len() as i64)?;
    tx.commit()?;
    Ok(())
}

/// Leaves a copy beside the database, such as `uploads.db.versi-0`.
fn copy(path: &Path, version: usize) -> Result<()> {
    let beside = |suffix: &str| {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        std::path::PathBuf::from(name)
    };
    let partial = beside(".salinan");
    match std::fs::remove_file(&partial) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
        _ => {}
    }
    // Another connection, as the one that holds the transaction cannot do this.
    let reader = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    reader.busy_timeout(Duration::from_secs(10))?;
    reader.execute("VACUUM INTO ?1", [partial.to_string_lossy()])?;
    std::fs::rename(partial, beside(&format!(".versi-{version}")))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tables(db: &Connection) -> Vec<String> {
        let mut query = db
            .prepare("SELECT sql FROM sqlite_master WHERE sql IS NOT NULL ORDER BY name")
            .unwrap();
        let rows = query.query_map([], |row| row.get::<_, String>(0)).unwrap();
        // Written with other line breaks in 1.0.0.
        rows.map(|sql| {
            sql.unwrap()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect()
    }

    fn files(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    /// Made by the engine of 1.0.0, closed while it waited for the answer to a
    /// finalize request.
    fn old(dir: &Path) {
        let made = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/uploads-1.0.0.db");
        std::fs::copy(made, dir.join(FILE)).unwrap();
    }

    #[test]
    fn a_new_database_has_the_version_and_no_copy() {
        let dir = tempfile::tempdir().unwrap();
        let db = open(dir.path()).unwrap();
        assert_eq!(version(&db).unwrap(), MIGRATIONS.len());
        drop(db);
        assert_eq!(files(dir.path()), [FILE]);
    }

    #[test]
    fn the_database_of_1_0_0_becomes_the_same_as_a_new_one() {
        let (dir, fresh) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        old(dir.path());
        let db = open(dir.path()).unwrap();
        assert_eq!(version(&db).unwrap(), MIGRATIONS.len());
        assert_eq!(tables(&db), tables(&open(fresh.path()).unwrap()));
        let count = |db: &Connection, table: &str| -> i64 {
            let query = format!("SELECT count(*) FROM {table}");
            db.query_row(&query, [], |row| row.get(0)).unwrap()
        };
        let counts = |db: &Connection| {
            ["engine_drafts", "engine_queue", "uploads", "pages"].map(|t| count(db, t))
        };
        assert_eq!(counts(&db), [1, 4, 2, 3]);

        let remembered: Vec<(i64, String, String)> = db
            .prepare("SELECT site, series, manga_id FROM engine_titles")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .map(|row| row.unwrap())
            .collect();
        assert_eq!(remembered, [(0, "judulmanga".into(), "m1".into())]);

        // The copy is what was there before.
        let copy = Connection::open(dir.path().join("uploads.db.versi-0")).unwrap();
        assert_eq!(version(&copy).unwrap(), 0);
        assert_eq!(counts(&copy), [1, 4, 2, 3]);
        assert!(copy.prepare("SELECT publish FROM uploads").is_err());
        drop((db, copy));

        // Only the first time.
        std::fs::remove_file(dir.path().join("uploads.db.versi-0")).unwrap();
        open(dir.path()).unwrap();
        assert_eq!(files(dir.path()), [FILE]);
    }

    /// The next steps start from here, not from 1.0.0.
    #[test]
    fn the_database_of_1_1_0_keeps_everything_too() {
        let (dir, fresh) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        old(dir.path());
        let db = Connection::open(dir.path().join(FILE)).unwrap();
        db.execute_batch(MIGRATIONS[1]).unwrap();
        db.execute_batch(
            "UPDATE uploads SET publish = '\"Draft\"'; PRAGMA user_version = 2;
             INSERT OR REPLACE INTO engine_remembered VALUES ('lain', 'm2', 'Lain');",
        )
        .unwrap();
        drop(db);
        let db = open(dir.path()).unwrap();
        assert_eq!(tables(&db), tables(&open(fresh.path()).unwrap()));
        let drafts: i64 = db
            .query_row(
                "SELECT count(*) FROM uploads WHERE publish = '\"Draft\"'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let title: String = db
            .query_row(
                "SELECT title FROM engine_titles WHERE site = 0 AND series = 'lain'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!((drafts, title.as_str()), (2, "Lain"));
        assert!(dir.path().join("uploads.db.versi-2").exists());
    }

    #[test]
    fn a_database_with_only_some_tables_is_completed() {
        let dir = tempfile::tempdir().unwrap();
        old(dir.path());
        let db = Connection::open(dir.path().join(FILE)).unwrap();
        // As kdx leaves it, or the app before its first upload.
        db.execute_batch("DROP TABLE pages; DROP TABLE uploads; DROP TABLE library_skip;")
            .unwrap();
        drop(db);
        let fresh = tempfile::tempdir().unwrap();
        assert_eq!(
            tables(&open(dir.path()).unwrap()),
            tables(&open(fresh.path()).unwrap())
        );
    }

    #[test]
    fn a_failed_step_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        old(dir.path());
        let db = Connection::open(dir.path().join(FILE)).unwrap();
        // The second step cannot add it again.
        db.execute_batch("DROP TABLE engine_meta; ALTER TABLE uploads ADD COLUMN publish TEXT;")
            .unwrap();
        let before = tables(&db);
        drop(db);
        assert!(open(dir.path()).is_err());
        let db = Connection::open(dir.path().join(FILE)).unwrap();
        assert_eq!((version(&db).unwrap(), tables(&db)), (0, before));
    }

    #[test]
    fn without_a_copy_nothing_is_changed() {
        let dir = tempfile::tempdir().unwrap();
        old(dir.path());
        // Something in the way that cannot be replaced by a file.
        std::fs::create_dir_all(dir.path().join("uploads.db.salinan/x")).unwrap();
        assert!(open(dir.path()).is_err());
        let db = Connection::open(dir.path().join(FILE)).unwrap();
        assert_eq!(version(&db).unwrap(), 0);
    }

    #[test]
    fn a_newer_database_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        let db = Connection::open(&path).unwrap();
        db.execute_batch("CREATE TABLE later (x); PRAGMA user_version = 99;")
            .unwrap();
        drop(db);
        let before = std::fs::read(&path).unwrap();
        assert!(matches!(open(dir.path()), Err(Error::NewerData)));
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(files(dir.path()), [FILE]);
    }

    #[test]
    fn two_programs_may_open_an_old_database_at_once() {
        let dir = tempfile::tempdir().unwrap();
        old(dir.path());
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| open(dir.path()).unwrap());
            }
        });
        let copy = Connection::open(dir.path().join("uploads.db.versi-0")).unwrap();
        assert_eq!(version(&copy).unwrap(), 0);
    }
}
