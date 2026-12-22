//! Cap on decoded pixel bytes held at once across worker threads.

use std::sync::{Condvar, Mutex};
use std::time::Duration;

use tokio_util::sync::CancellationToken;

pub(super) struct Budget {
    total: u64,
    state: Mutex<State>,
    freed: Condvar,
}

#[derive(Default)]
struct State {
    used: u64,
    peak: u64,
}

pub(super) struct Permit<'a> {
    budget: &'a Budget,
    bytes: u64,
}

impl Budget {
    pub fn new(total: u64) -> Self {
        Self {
            total: total.max(1),
            state: Mutex::default(),
            freed: Condvar::new(),
        }
    }

    /// Blocks until `bytes` fit; a request larger than the whole budget gets all
    /// of it, so it runs alone. `None` when cancelled.
    pub fn acquire(&self, bytes: u64, cancel: &CancellationToken) -> Option<Permit<'_>> {
        let bytes = bytes.min(self.total);
        let mut state = self.lock();
        loop {
            if cancel.is_cancelled() {
                return None;
            }
            if state.used + bytes <= self.total {
                state.used += bytes;
                state.peak = state.peak.max(state.used);
                return Some(Permit {
                    budget: self,
                    bytes,
                });
            }
            // Timed, because cancelling does not signal the condvar.
            state = self
                .freed
                .wait_timeout(state, Duration::from_millis(50))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    #[cfg(test)]
    pub fn peak(&self) -> u64 {
        self.lock().peak
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        self.budget.lock().used -= self.bytes;
        self.budget.freed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering::SeqCst};

    #[test]
    fn never_exceeds_the_total() {
        let budget = Budget::new(100);
        let cancel = CancellationToken::new();
        let held = AtomicU64::new(0);
        std::thread::scope(|scope| {
            for i in 0..16 {
                let (budget, cancel, held) = (&budget, &cancel, &held);
                scope.spawn(move || {
                    let bytes = 10 + i * 5;
                    let _permit = budget.acquire(bytes, cancel).unwrap();
                    assert!(held.fetch_add(bytes, SeqCst) + bytes <= 100);
                    std::thread::sleep(Duration::from_millis(5));
                    held.fetch_sub(bytes, SeqCst);
                });
            }
        });
        assert!(budget.peak() <= 100);
    }

    #[test]
    fn an_oversized_request_runs_alone() {
        let budget = Budget::new(100);
        let cancel = CancellationToken::new();
        let big = budget.acquire(10_000, &cancel).unwrap();
        std::thread::scope(|scope| {
            let small = scope.spawn(|| budget.acquire(1, &cancel).map(drop));
            std::thread::sleep(Duration::from_millis(100));
            assert!(!small.is_finished());
            drop(big);
            assert!(small.join().unwrap().is_some());
        });
    }

    #[test]
    fn cancelling_wakes_waiters() {
        let budget = Budget::new(100);
        let cancel = CancellationToken::new();
        let _all = budget.acquire(100, &cancel).unwrap();
        std::thread::scope(|scope| {
            let waiting = scope.spawn(|| budget.acquire(1, &cancel).is_none());
            cancel.cancel();
            assert!(waiting.join().unwrap());
        });
    }
}
