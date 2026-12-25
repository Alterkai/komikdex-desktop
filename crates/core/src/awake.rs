//! Keeping the computer from going to sleep by itself while there is work. The
//! screen may still turn off, and a person can still put it to sleep.

use std::sync::Arc;
use std::time::{Duration, Instant};

/// Called with `true` when the computer has to stay awake, and `false` once it
/// may sleep again; always from the same thread.
pub type KeepAwake = Arc<dyn Fn(bool) + Send + Sync>;

/// How long a lost connection is waited for before the computer may sleep.
const PATIENCE: Duration = Duration::from_secs(10 * 60);

pub(crate) struct Awake {
    tell: KeepAwake,
    held: bool,
    /// Since when the work only waits for a connection.
    stuck: Option<Instant>,
}

impl Awake {
    pub fn new(tell: KeepAwake) -> Self {
        Self {
            tell,
            held: false,
            stuck: None,
        }
    }

    pub fn stuck(&mut self) {
        self.stuck.get_or_insert_with(Instant::now);
    }

    pub fn moving(&mut self) {
        self.stuck = None;
    }

    /// To be called after every change, also while waiting for a connection.
    pub fn follow(&mut self, working: bool) {
        self.follow_at(working, Instant::now());
    }

    fn follow_at(&mut self, working: bool, now: Instant) {
        if !working {
            self.stuck = None;
        }
        let hold = working
            && self
                .stuck
                .is_none_or(|since| now.duration_since(since) < PATIENCE);
        // Windows starts counting anew each time it is told, so only changes are.
        if std::mem::replace(&mut self.held, hold) != hold {
            (self.tell)(hold);
        }
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        self.follow(false);
    }
}

/// Windows ties this to the calling thread and forgets it when that ends, so
/// even a crash does not keep the computer awake.
pub fn keep_awake(on: bool) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Power::{
            ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
        };
        let state = match on {
            true => ES_CONTINUOUS | ES_SYSTEM_REQUIRED,
            false => ES_CONTINUOUS,
        };
        // SAFETY: takes no pointers. Failing only means that the computer may sleep.
        unsafe { SetThreadExecutionState(state) };
    }
    #[cfg(not(windows))]
    let _ = on;
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    #[test]
    fn it_is_told_once_per_change_and_let_go_at_the_end() {
        let told: Arc<Mutex<Vec<bool>>> = Arc::default();
        let log = told.clone();
        let mut awake = Awake::new(Arc::new(move |on| log.lock().unwrap().push(on)));
        awake.follow(false);
        awake.follow(true);
        awake.follow(true);
        awake.follow(false);
        awake.follow(true);
        drop(awake);
        assert_eq!(*told.lock().unwrap(), [true, false, true, false]);
    }

    #[test]
    fn a_connection_that_stays_away_lets_the_computer_sleep() {
        let mut awake = Awake::new(Arc::new(|_| {}));
        let start = Instant::now();
        awake.follow_at(true, start);
        awake.stuck();
        awake.follow_at(true, start + PATIENCE / 2);
        assert!(awake.held);
        // Trying again and failing is not progress.
        awake.stuck();
        awake.follow_at(true, start + PATIENCE * 2);
        assert!(!awake.held);
        awake.moving();
        awake.follow_at(true, start + PATIENCE * 2);
        assert!(awake.held);
    }
}
