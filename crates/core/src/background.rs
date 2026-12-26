//! A backup without a window, for a scheduled task of the system. The app and
//! this never work at once: whoever holds the lock on the data folder does it,
//! and the app may ask this to stop, after which it goes on with the backup.

use std::collections::HashMap;
use std::fs::File;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio_util::sync::CancellationToken;

use crate::api::Api;
use crate::engine::real::{self, Config};
use crate::engine::{KOMIKDEX, SiteId, sites};
use crate::error::{Error, Result};
use crate::library::auto::{Due, Outcome, outcome};
use crate::library::backup::{Missed, SiteOrder};
use crate::library::network;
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

type SiteEnd = (SiteId, Result<()>, Missed);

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
    let mut logs = store.backup_log()?;
    let now = schedule::now();
    let sites = sites::listed(&data_dir, &config.api_base)?;
    let due = |site: SiteId| logs.due(site, &plan, now, config.zone);
    let due: HashMap<SiteId, Due> = sites
        .iter()
        .filter_map(|(id, ..)| Some((*id, due(*id)?)))
        .collect();
    let Some(folder) = store.backup_folder()?.filter(|_| !due.is_empty()) else {
        return Ok(Ran::NotDue);
    };

    let cancel = CancellationToken::new();
    let done: Arc<Mutex<Vec<SiteEnd>>> = Arc::default();
    let report: Reporter = Arc::new({
        let done = done.clone();
        move |report| {
            if let Report::SiteDone(site, result, missed) = report {
                let mut done = done.lock().unwrap_or_else(|e| e.into_inner());
                done.push((site, result, missed));
            }
        }
    });
    let delays = config.delays;
    let waits = (delays.reconnect_min, delays.reconnect_max);
    let (mut ready, mut signed_out) = (Vec::new(), Vec::new());
    for (site, base, name) in sites.iter().filter(|(id, ..)| due.contains_key(id)) {
        let api = Api::new(base, None)?.with_timing(delays.api);
        let token = match *site {
            KOMIKDEX => config.token_store.load(),
            _ => (config.site_tokens)(api.base()).load(),
        };
        match token {
            Ok(Some(token)) => api.set_token(Some(token)),
            Ok(None) => {
                signed_out.push(*site);
                continue;
            }
            Err(error) => {
                report(Report::SiteDone(*site, Err(error), Missed::default()));
                continue;
            }
        }
        ready.push(SiteOrder {
            site: *site,
            name: name.clone(),
            job: Job::new(Arc::new(api), cancel.child_token(), report.clone(), waits),
            mangas: plan.mangas_of(*site),
            only_mine: plan.mine,
            known: logs.site(*site).lacking.clone(),
        });
    }
    // A site nobody uses is no trouble, unless there is no other.
    let mut missed: Vec<SiteId> = signed_out.clone();
    missed.retain(|site| logs.site(*site).is_used());
    if ready.is_empty() && missed.is_empty() {
        missed.extend(signed_out.first());
    }
    for site in missed {
        let error = Err(Error::NotSignedIn);
        report(Report::SiteDone(site, error, Missed::default()));
    }
    let order = backup::Order {
        sites: ready,
        keep_days: plan.keep_days,
        uploading: None,
        patience: Some(delays.reconnect_max * 2),
    };
    let started: Vec<SiteId> = order.sites.iter().map(|order| order.site).collect();
    // What the network is told about afterwards.
    let komikdex = order.sites.iter().find(|order| order.site == KOMIKDEX);
    let komikdex = komikdex.map(|order| order.job.api.clone());
    if komikdex.is_some() {
        store.set_backup_scope(plan.scope().name())?;
    }

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    // From this thread, which outlives the work, as Windows ties it to one.
    (config.keep_awake)(true);
    let result = runtime.block_on(async {
        let all = cancel.clone();
        tokio::spawn(async move {
            while !request.exists() && !leave() {
                tokio::time::sleep(LOOK).await;
            }
            cancel.cancel();
        });
        let result = backup::run(&folder, order, &all).await;
        // A failure is made up for at the next backup, or by the app.
        if let Some(api) = komikdex
            && !all.is_cancelled()
        {
            tokio::select! {
                () = all.cancelled() => {}
                _ = network::sync(&api, &store, Some(&folder)) => {}
            }
        }
        result
    });
    (config.keep_awake)(false);
    runtime.shutdown_timeout(Duration::from_secs(2));

    let done = std::mem::take(&mut *done.lock().unwrap_or_else(|e| e.into_inner()));
    let mut ends = Vec::new();
    for site in started {
        if !done.iter().any(|(id, ..)| *id == site) {
            let outcome = outcome(&result, &Missed::default());
            logs.site(site)
                .ended(due.get(&site).copied(), outcome.clone(), schedule::now());
            ends.push(outcome);
        }
    }
    let mut error = result.err();
    for (site, result, missed) in done {
        let (log, due) = (logs.site(site), due.get(&site).copied());
        if result.is_ok() {
            log.went_through(due, &missed);
        }
        let outcome = outcome(&result, &missed);
        log.ended(due, outcome.clone(), schedule::now());
        ends.push(outcome);
        error = error.or(result.err());
    }
    store.set_backup_log(&logs)?;
    Ok(match error {
        _ if ends.contains(&Outcome::Interrupted) => Ran::GaveWay,
        Some(error) => Ran::Failed(error),
        None if ends.iter().any(|end| matches!(end, Outcome::Partly(_))) => Ran::Partly,
        None => Ran::Done,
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
