//! [`Engine`] backed by the real server: one task owns all state, and everything
//! slow runs beside it and reports back as a message.

use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use tokio::sync::mpsc;
use url::Url;

use crate::api::{Api, Timing};
use crate::auth::{self, TokenStore};
use crate::awake;
use crate::background;
use crate::engine::actor::{Actor, Msg};
use crate::engine::publish::Publisher;
use crate::engine::{Command, Engine, OnChange, Snapshot};
use crate::error::{Error, Result};
use crate::process::ProcessOptions;
use crate::schedule::Zone;
use crate::update::{self, UpdateConfig};

pub use crate::awake::KeepAwake;

pub type OpenBrowser = Arc<dyn Fn(&Url) + Send + Sync>;

pub type SiteTokens = Arc<dyn Fn(&Url) -> Box<dyn TokenStore> + Send + Sync>;

/// Waits, shortened by tests.
#[derive(Debug, Clone, Copy)]
pub struct Delays {
    pub api: Timing,
    /// Pause before each title search.
    pub search_debounce: Duration,
    /// First wait after losing the connection; doubles up to `reconnect_max`.
    pub reconnect_min: Duration,
    pub reconnect_max: Duration,
    /// Shortest time between two change notifications.
    pub notify: Duration,
    /// How long something removed can be put back.
    pub undo: Duration,
    /// Shortest time between two looks at the account because the window came
    /// back; after a refusal a sixth of it.
    pub recheck: Duration,
}

impl Default for Delays {
    fn default() -> Self {
        Self {
            api: Timing::default(),
            search_debounce: Duration::from_millis(300),
            reconnect_min: Duration::from_secs(30),
            reconnect_max: Duration::from_secs(5 * 60),
            notify: Duration::from_millis(50),
            undo: Duration::from_secs(10),
            recheck: Duration::from_secs(30),
        }
    }
}

pub struct Config {
    pub api_base: String,
    /// Holds the database, processed pages and locks.
    pub data_dir: PathBuf,
    /// Of KomikDex.
    pub token_store: Box<dyn TokenStore>,
    /// Of every other site, by the address of its API.
    pub site_tokens: SiteTokens,
    pub process: ProcessOptions,
    pub open_browser: OpenBrowser,
    /// Told when the computer must not go to sleep by itself.
    pub keep_awake: KeepAwake,
    /// Of the times in a schedule.
    pub zone: Zone,
    pub delays: Delays,
    /// `None` never looks for a new version.
    pub update: Option<UpdateConfig>,
}

impl Config {
    /// The settings of the real app: the system's credential store and browser.
    pub fn new(api_base: &str, data_dir: PathBuf) -> Result<Self> {
        let api = Api::new(api_base, None)?;
        Ok(Self {
            api_base: api_base.to_string(),
            token_store: auth::default_token_store(&data_dir, api.base()),
            site_tokens: {
                let data_dir = data_dir.clone();
                Arc::new(move |api| auth::default_token_store(&data_dir, api))
            },
            data_dir,
            process: ProcessOptions::default(),
            open_browser: Arc::new(auth::open_browser),
            keep_awake: Arc::new(awake::keep_awake),
            zone: Zone::default(),
            delays: Delays::default(),
            update: Some(UpdateConfig::default()),
        })
    }
}

/// Dropping it stops the upload in progress, which continues at the next start.
pub struct RealEngine {
    commands: mpsc::UnboundedSender<Msg>,
    publisher: Publisher,
    thread: Option<JoinHandle<()>>,
}

/// Held for as long as the engine owns the queue.
pub(crate) const INSTANCE_LOCK: &str = "instance.lock";

fn lock_instance(data_dir: &Path) -> Result<File> {
    std::fs::create_dir_all(data_dir)?;
    if let Some(file) = lock(&data_dir.join(INSTANCE_LOCK))? {
        return Ok(file);
    }
    background::take_over(data_dir)?.ok_or(Error::AlreadyRunning)
}

/// `None` while someone else holds it.
pub(crate) fn lock(path: &Path) -> Result<Option<File>> {
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}

impl RealEngine {
    /// Fails with a message for the person, e.g. when the app is already open.
    pub fn start(config: Config, on_change: OnChange) -> Result<Self> {
        let lock = lock_instance(&config.data_dir)?;
        update::clean(&config.data_dir);
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("kdx-engine-worker")
            .enable_all()
            .build()?;
        let (commands, inbox) = mpsc::unbounded_channel();
        let publisher = Publisher::default();
        let notify = config.delays.notify;
        let actor = Actor::new(config, commands.clone(), publisher.clone(), lock)?;
        publisher.deliver(on_change, notify)?;
        let thread = std::thread::Builder::new()
            .name("kdx-engine".into())
            .spawn(move || {
                runtime.block_on(actor.run(inbox));
                runtime.shutdown_timeout(Duration::from_secs(2));
            })?;
        Ok(Self {
            commands,
            publisher,
            thread: Some(thread),
        })
    }
}

impl Engine for RealEngine {
    fn send(&self, command: Command) {
        // Only fails once the engine is stopping.
        let _ = self.commands.send(Msg::Command(command));
    }

    fn snapshot(&self) -> Snapshot {
        self.publisher.latest()
    }
}

impl Drop for RealEngine {
    fn drop(&mut self) {
        let _ = self.commands.send(Msg::Shutdown);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        self.publisher.stop();
    }
}
