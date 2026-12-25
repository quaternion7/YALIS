//! Rendering failures must not become a tight process-spawn loop.
use std::time::{Duration, Instant};

pub struct Recovery {
    failures: u32,
    next: Instant,
}
impl Recovery {
    pub fn new(now: Instant) -> Self {
        Self {
            failures: 0,
            next: now,
        }
    }
    pub fn ready(&self, now: Instant) -> bool {
        now >= self.next
    }
    pub fn failed(&mut self, now: Instant, uptime: Duration) -> Duration {
        if uptime >= Duration::from_secs(60) {
            self.failures = 0;
        }
        let delay = Duration::from_secs(1u64 << self.failures.min(5));
        self.failures = self.failures.saturating_add(1);
        self.next = now + delay;
        delay
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_failures_back_off_and_remain_bounded() {
        let mut now = Instant::now();
        let mut recovery = Recovery::new(now);
        assert!(recovery.ready(now));
        for seconds in [1, 2, 4, 8, 16, 32, 32, 32] {
            let delay = recovery.failed(now, Duration::from_millis(100));
            assert_eq!(delay, Duration::from_secs(seconds));
            assert!(!recovery.ready(now));
            assert!(!recovery.ready(now + delay - Duration::from_millis(1)));
            now += delay;
            assert!(recovery.ready(now));
        }
    }

    #[test]
    fn a_stable_renderer_resets_the_crash_backoff() {
        let now = Instant::now();
        let mut recovery = Recovery::new(now);
        recovery.failed(now, Duration::ZERO);
        recovery.failed(now, Duration::ZERO);
        assert_eq!(
            recovery.failed(now, Duration::from_secs(60)),
            Duration::from_secs(1)
        );
    }
}
