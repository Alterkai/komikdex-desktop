//! A backup without a window, for a scheduled task of the system. The app and
//! this never work at once: whoever holds the lock on the data folder does it,
//! and the app may ask this to stop, after which it goes on with the backup.

use std::fs::File;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio_util::sync::CancellationToken;

use crate::api::Api;
use crate::engine::real::{self, Config};
use crate::error::{Error, Result};
use crate::library::auto::{Outcome, outcome};
use crate::library::store::LibraryStore;
use crate::library::{Job, Report, Reporter, backup};
use crate::{database, schedule};

/// Held by the backup without a window, from before it takes the other lock.
const LOCK: &str = "background.lock";
/// Its presence asks that backup to stop.
const LEAVE: &str = "background.leave";
const LOOK: Duration = Duration::from_millis(100);
/// How long the app waits for that.
const LEAVE_LIMIT: Duration = Duration::from_secs(20);

#[derive(Debug)]
pub enum Ran {
    /// No backup is to start by itself, so no task is needed either.
    Off,
    NotDue,
    /// The app is open and does it, or another of these is at work.
    Elsewhere,
    Done,
    /// The app or an installer goes first.
    GaveWay,
    /// The reason is kept for the window.
    Failed(Error),
    /// Some chapters could not be saved.
    Partly,
}

/// Does the backup that is due, if there is one. `leave` is asked now and then
/// whether to stop early.
pub fn run(config: Config, leave: impl Fn() -> bool + Send + Sync + 'static) -> Result<Ran> {
    let data_dir = config.data_dir.clone();
    if !data_dir.join(database::FILE).is_file() {
        return Ok(Ran::Off);
    }
    let Some(_background) = real::lock(&data_dir.join(LOCK))? else {
        return Ok(Ran::Elsewhere);
    };
    let request = data_dir.join(LEAVE);
    // One that nobody waits for any more; an app that does makes it again.
    let _ = std::fs::remove_file(&request);
    let Some(_instance) = real::lock(&data_dir.join(real::INSTANCE_LOCK))? else {
        return Ok(Ran::Elsewhere);
    };

    let store = LibraryStore::open(&data_dir)?;
    let plan = store.backup_plan()?;
    if plan.every == crate::engine::Every::Never {
        return Ok(Ran::Off);
    }
    let mut log = store.backup_log()?;
    let due = log.due(&plan, schedule::now(), config.zone);
    let (Some(due), Some(folder)) = (due, store.backup_folder()?) else {
        return Ok(Ran::NotDue);
    };

    let cancel = CancellationToken::new();
    let failures: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
    let report: Reporter = Arc::new({
        let failures = failures.clone();
        move |report| {
            if let Report::Failure { chapter, message } = report {
                let mut failures = failures.lock().unwrap_or_else(|e| e.into_inner());
                failures.push((chapter, message));
            }
        }
    });
    let order = backup::Order {
        mangas: plan.mangas,
        keep_days: plan.keep_days,
        uploading: None,
    };
    let delays = config.delays;
    let api = config.token_store.load().and_then(|token| {
        let token = token.ok_or(Error::NotSignedIn)?;
        Ok(Api::new(&config.api_base, Some(token))?.with_timing(delays.api))
    });

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    // From this thread, which outlives the work, as Windows ties it to one.
    (config.keep_awake)(true);
    let result = runtime.block_on(async {
        let waits = (delays.reconnect_min, delays.reconnect_max);
        let job = Job::new(Arc::new(api?), cancel.clone(), report, waits)
            .with_patience(delays.reconnect_max * 2);
        tokio::spawn(async move {
            while !request.exists() && !leave() {
                tokio::time::sleep(LOOK).await;
            }
            cancel.cancel();
        });
        backup::run(&job, &folder, order).await
    });
    (config.keep_awake)(false);
    runtime.shutdown_timeout(Duration::from_secs(2));

    let failures = failures.lock().unwrap_or_else(|e| e.into_inner());
    let outcome = outcome(&result, &failures);
    log.ended(Some(due), outcome.clone(), schedule::now());
    store.set_backup_log(&log)?;
    Ok(match (outcome, result) {
        (Outcome::Interrupted, _) => Ran::GaveWay,
        (_, Err(error)) => Ran::Failed(error),
        (Outcome::Partly(_), _) => Ran::Partly,
        _ => Ran::Done,
    })
}

/// Asks a backup without a window to stop and waits for its lock on the data
/// folder. `None` when there is none, so that the app itself holds the lock.
pub(crate) fn take_over(data_dir: &Path) -> Result<Option<File>> {
    if real::lock(&data_dir.join(LOCK))?.is_some() {
        return Ok(None);
    }
    let request = data_dir.join(LEAVE);
    let start = Instant::now();
    let mut lock = None;
    while lock.is_none() && start.elapsed() < LEAVE_LIMIT {
        std::fs::write(&request, b"")?;
        std::thread::sleep(LOOK);
        lock = real::lock(&data_dir.join(real::INSTANCE_LOCK))?;
    }
    let _ = std::fs::remove_file(&request);
    Ok(lock)
}
