//! Hands the newest state to the window from its own thread, never too often.

use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use crate::engine::{OnChange, Snapshot};

#[derive(Default)]
struct State {
    latest: Snapshot,
    dirty: bool,
    stop: bool,
}

#[derive(Clone, Default)]
pub(super) struct Publisher(Arc<(Mutex<State>, Condvar)>);

impl Publisher {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn latest(&self) -> Snapshot {
        self.lock().latest.clone()
    }

    pub fn publish(&self, snapshot: Snapshot) {
        let mut state = self.lock();
        if state.latest != snapshot {
            state.latest = snapshot;
            state.dirty = true;
            self.0.1.notify_one();
        }
    }

    pub fn stop(&self) {
        self.lock().stop = true;
        self.0.1.notify_one();
    }

    /// Calls `on_change` at most once per `interval`, ending with the last state.
    /// The thread is not joined: `on_change` may be waiting for the window.
    pub fn deliver(&self, on_change: OnChange, interval: Duration) -> std::io::Result<()> {
        let publisher = self.clone();
        // The first state is news too.
        publisher.lock().dirty = true;
        std::thread::Builder::new()
            .name("kdx-notify".into())
            .spawn(move || {
                loop {
                    let snapshot = {
                        let mut state = publisher.lock();
                        while !state.dirty {
                            if state.stop {
                                return;
                            }
                            state = publisher.0.1.wait(state).unwrap_or_else(|e| e.into_inner());
                        }
                        state.dirty = false;
                        state.latest.clone()
                    };
                    on_change(snapshot);
                    std::thread::sleep(interval);
                }
            })
            .map(drop)
    }
}
