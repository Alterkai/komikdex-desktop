//! "About how much longer", only once there is enough to judge by.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

const WINDOW: Duration = Duration::from_secs(60);
const MIN_SPAN: Duration = Duration::from_secs(10);
const MIN_UNITS: u64 = 6;

/// Watches how many units of work get done; one page processed or sent is one unit.
#[derive(Default)]
pub struct Estimator {
    /// Time and total units done since the estimator was reset.
    samples: VecDeque<(Instant, u64)>,
}

impl Estimator {
    /// Forgets the past, for a pause or when nothing is running.
    pub fn reset(&mut self) {
        self.samples.clear();
    }

    pub fn record(&mut self, now: Instant, done: u64) {
        // Work that disappears (a removed or retried chapter) makes the past useless.
        if self.samples.back().is_some_and(|&(_, last)| done < last) {
            self.samples.clear();
        }
        self.samples.push_back((now, done));
        while self.samples.len() > 2 && now - self.samples[1].0 >= WINDOW {
            self.samples.pop_front();
        }
    }

    pub fn remaining(&self, left: u64) -> Option<Duration> {
        let (&(start, first), &(end, last)) = (self.samples.front()?, self.samples.back()?);
        let span = end - start;
        let units = last - first;
        if span < MIN_SPAN || units < MIN_UNITS || left == 0 {
            return None;
        }
        Some(span.mul_f64(left as f64 / units as f64))
    }
}

pub fn in_words(left: Duration) -> String {
    let seconds = left.as_secs();
    if seconds < 50 {
        return "kurang dari 1 menit".into();
    }
    let minutes = (seconds + 30) / 60;
    if minutes < 60 {
        format!("sekitar {} menit", minutes.max(1))
    } else {
        format!("sekitar {} jam", (minutes + 30) / 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn after(seconds: u64, start: Instant) -> Instant {
        start + Duration::from_secs(seconds)
    }

    #[test]
    fn says_nothing_before_there_is_enough_to_judge() {
        let start = Instant::now();
        let mut estimator = Estimator::default();
        estimator.record(start, 0);
        estimator.record(after(5, start), 40);
        assert_eq!(estimator.remaining(100), None, "too short");
        estimator.reset();
        estimator.record(start, 0);
        estimator.record(after(30, start), 3);
        assert_eq!(estimator.remaining(100), None, "too little done");
    }

    #[test]
    fn uses_the_recent_speed() {
        let start = Instant::now();
        let mut estimator = Estimator::default();
        estimator.record(start, 0);
        estimator.record(after(20, start), 40);
        assert_eq!(estimator.remaining(100), Some(Duration::from_secs(50)));
    }

    #[test]
    fn old_samples_drop_out() {
        let start = Instant::now();
        let mut estimator = Estimator::default();
        estimator.record(start, 0);
        estimator.record(after(10, start), 1000);
        estimator.record(after(70, start), 1060);
        estimator.record(after(130, start), 1120);
        assert_eq!(estimator.remaining(60), Some(Duration::from_secs(60)));
    }

    #[test]
    fn starts_over_when_done_work_disappears() {
        let start = Instant::now();
        let mut estimator = Estimator::default();
        estimator.record(start, 50);
        estimator.record(after(20, start), 90);
        estimator.record(after(21, start), 10);
        assert_eq!(estimator.remaining(100), None);
    }

    #[test]
    fn words_are_rounded() {
        let words = |s| in_words(Duration::from_secs(s));
        assert_eq!(words(20), "kurang dari 1 menit");
        assert_eq!(words(230), "sekitar 4 menit");
        assert_eq!(words(7000), "sekitar 2 jam");
    }
}
