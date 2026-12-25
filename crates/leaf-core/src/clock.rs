//! Time source seam for the engine.
//!
//! Production reads the system clock; tests advance a `TestClock` to make
//! double-click windows, backoff, and timestamps deterministic without sleeping.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub trait Clock: Send + Sync {
    fn now(&self) -> Instant;
    fn unix_secs(&self) -> i64;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn unix_secs(&self) -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or_else(|e| {
                tracing::warn!(%e, "system clock before UNIX_EPOCH; returning 0");
                0
            })
    }
}

#[derive(Debug)]
pub struct TestClock {
    base: Instant,
    base_unix: i64,
    offset: Mutex<Duration>,
}

impl TestClock {
    pub fn new() -> Self {
        Self {
            base: Instant::now(),
            base_unix: SystemClock.unix_secs(),
            offset: Mutex::new(Duration::ZERO),
        }
    }

    pub fn advance(&self, by: Duration) {
        let mut offset = self.offset.lock().expect("test clock lock poisoned");
        *offset = offset.saturating_add(by);
    }
}

impl Default for TestClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for TestClock {
    fn now(&self) -> Instant {
        self.base + *self.offset.lock().expect("test clock lock poisoned")
    }

    fn unix_secs(&self) -> i64 {
        let offset = *self.offset.lock().expect("test clock lock poisoned");
        self.base_unix.saturating_add(offset.as_secs() as i64)
    }
}

/// Test clock pair: keep one handle to advance time, give the other to the engine.
pub fn test_clock() -> (Arc<TestClock>, Arc<dyn Clock>) {
    let clock = Arc::new(TestClock::new());
    let trait_clock: Arc<dyn Clock> = clock.clone();
    (clock, trait_clock)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_clock_advances_both_instants_and_unix_seconds() {
        let (clock, shared) = test_clock();
        let start_instant = shared.now();
        let start_unix = shared.unix_secs();
        clock.advance(Duration::from_millis(1_500));
        assert_eq!(
            shared.now().saturating_duration_since(start_instant),
            Duration::from_millis(1_500)
        );
        assert_eq!(shared.unix_secs(), start_unix + 1);
    }
}
