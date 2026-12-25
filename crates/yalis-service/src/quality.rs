//! Demand-driven diagnostics. Never participates in input authority or timing.
use serde::{Deserialize, Serialize};
use std::{
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use yalis_core::Epoch;

const OBSERVER_LEASE: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct QualitySample {
    /// Worst observed RTT, native round trip or overdue peer update, in this
    /// observation interval. This is not physical key-to-screen latency.
    pub response_delay_us: Option<u64>,
}

#[derive(Default)]
struct Window {
    until: Option<Instant>,
    peak: Option<u64>,
    peer_at: Option<Instant>,
    peer_sequence: Option<(Epoch, u64)>,
}

#[derive(Default)]
pub struct QualityMonitor {
    enabled: AtomicBool,
    connected: AtomicBool,
    peer_period_us: AtomicU64,
    window: Mutex<Window>,
    timing: OnceLock<Arc<crate::TimingMetrics>>,
}
impl QualityMonitor {
    pub fn set_timing(&self, timing: Arc<crate::TimingMetrics>) {
        let _ = self.timing.set(timing);
    }
    pub fn is_collecting(&self) -> bool {
        self.is_observing() || self.timing.get().is_some_and(|t| t.active())
    }
    pub fn timing(&self, stage: crate::TimingStage, elapsed: Duration) {
        if let Some(timing) = self.timing.get() {
            timing.record(stage, elapsed);
        }
    }
    pub fn network(&self, link: &yalis_transport::Link) {
        let elapsed = link.rtt();
        self.record(elapsed);
        self.timing(crate::TimingStage::QuicRtt, elapsed);
        if let Some(timing) = self.timing.get() {
            timing.network(link);
        }
    }
    pub fn native_round_trip(&self, elapsed: Duration) {
        self.record(elapsed);
        self.timing(crate::TimingStage::NativeRoundTrip, elapsed);
    }
    pub fn native_pending(&self, elapsed: Duration) {
        self.record(elapsed);
        self.timing(crate::TimingStage::NativePendingAge, elapsed);
    }
    pub fn is_observing(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }
    pub fn connected(&self, connected: bool) {
        if let Some(timing) = self.timing.get() {
            timing.connected(connected);
        }
        self.connected.store(connected, Ordering::Relaxed);
        self.peer_period_us.store(0, Ordering::Relaxed);
        if let Ok(mut window) = self.window.try_lock() {
            window.peak = None;
            window.peer_at = None;
            window.peer_sequence = None;
        }
    }
    /// Zero means Local. A recovering remote route keeps waiting for updates
    /// so its visible pause is not hidden by an epoch reset.
    pub fn peer_period(&self, period_ms: u64) {
        if let Some(timing) = self.timing.get() {
            timing.peer_period(period_ms);
        }
        let previous = self
            .peer_period_us
            .swap(period_ms * 1000, Ordering::Relaxed);
        if previous == 0 || period_ms == 0 {
            self.with_window(Instant::now(), |window| {
                window.peer_at = (period_ms != 0).then(Instant::now);
                window.peer_sequence = None;
            });
        }
    }
    fn with_window(&self, now: Instant, update: impl FnOnce(&mut Window)) {
        if !self.enabled.load(Ordering::Relaxed) || !self.connected.load(Ordering::Relaxed) {
            return;
        }
        // Network/supervision loops must never wait behind a diagnostic reader.
        if let Ok(mut window) = self.window.try_lock() {
            if window.until.is_none_or(|until| now >= until) {
                self.enabled.store(false, Ordering::Relaxed);
                *window = Window::default();
                return;
            }
            update(&mut window);
        }
    }
    pub fn record(&self, elapsed: Duration) {
        self.with_window(Instant::now(), |window| {
            peak(window, micros(elapsed));
        });
    }
    pub fn peer_update(&self, epoch: Epoch, sequence: u64) {
        if let Some(timing) = self.timing.get() {
            timing.peer_update(epoch, sequence);
        }
        if !self.is_observing() {
            return;
        }
        let period = self.peer_period_us.load(Ordering::Relaxed);
        if period == 0 {
            return;
        }
        let now = Instant::now();
        self.with_window(now, |window| {
            if window.peer_sequence.is_some_and(|(previous, last)| {
                previous.session == epoch.session
                    && (epoch.route < previous.route
                        || epoch.route == previous.route && sequence <= last)
            }) {
                return;
            }
            if let Some(previous) = window.peer_at {
                peak(
                    window,
                    micros(now.saturating_duration_since(previous)).saturating_sub(period),
                );
            }
            window.peer_at = Some(now);
            window.peer_sequence = Some((epoch, sequence));
        });
    }
    pub fn observe(&self, enabled: bool) -> QualitySample {
        self.observe_at(enabled, Instant::now())
    }
    fn observe_at(&self, enabled: bool, now: Instant) -> QualitySample {
        let mut window = self.window.lock().unwrap();
        if !enabled {
            self.enabled.store(false, Ordering::Relaxed);
            *window = Window::default();
            return QualitySample {
                response_delay_us: None,
            };
        }
        if !self.enabled.swap(true, Ordering::Relaxed)
            || window.until.is_none_or(|until| now >= until)
        {
            *window = Window::default();
            if self.peer_period_us.load(Ordering::Relaxed) != 0 {
                window.peer_at = Some(now);
            }
        }
        window.until = Some(now + OBSERVER_LEASE);
        if !self.connected.load(Ordering::Relaxed) {
            return QualitySample {
                response_delay_us: None,
            };
        }
        let period = self.peer_period_us.load(Ordering::Relaxed);
        if period != 0
            && let Some(previous) = window.peer_at
        {
            peak(
                &mut window,
                micros(now.saturating_duration_since(previous)).saturating_sub(period),
            );
        }
        QualitySample {
            response_delay_us: window.peak.take(),
        }
    }
}
fn micros(duration: Duration) -> u64 {
    duration.as_micros().min(u128::from(u64::MAX)) as u64
}
fn peak(window: &mut Window, value: u64) {
    window.peak = Some(window.peak.map_or(value, |old| old.max(value)));
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hidden_or_expired_observers_do_not_collect_or_replay_peaks() {
        let q = QualityMonitor::default();
        q.connected(true);
        q.record(Duration::from_millis(400));
        assert_eq!(q.observe(true).response_delay_us, None);
        q.record(Duration::from_millis(5));
        q.record(Duration::from_millis(250));
        assert_eq!(q.observe(true).response_delay_us, Some(250_000));
        assert_eq!(q.observe(true).response_delay_us, None);
        q.observe(false);
        q.record(Duration::from_millis(500));
        assert_eq!(q.observe(true).response_delay_us, None);
        let expired = Instant::now() + OBSERVER_LEASE;
        q.with_window(expired, |w| peak(w, 700_000));
        assert_eq!(q.observe_at(true, expired).response_delay_us, None);
    }
    #[test]
    fn silence_is_visible_without_a_reply_and_local_routes_do_not_age() {
        let q = QualityMonitor::default();
        q.connected(true);
        let now = Instant::now();
        q.observe_at(true, now);
        q.peer_period(10);
        q.window.lock().unwrap().peer_at = Some(now);
        assert_eq!(
            q.observe_at(true, now + Duration::from_millis(260))
                .response_delay_us,
            Some(250_000)
        );
        q.peer_period(0);
        assert_eq!(
            q.observe_at(true, now + Duration::from_millis(500))
                .response_delay_us,
            None
        );
        q.connected(false);
        assert_eq!(q.observe(true).response_delay_us, None);
    }
    #[test]
    fn duplicate_and_reordered_updates_do_not_refresh_peer_progress() {
        let q = QualityMonitor::default();
        q.connected(true);
        q.observe(true);
        q.peer_period(10);
        let epoch = Epoch {
            session: [1; 16],
            route: 2,
        };
        q.peer_update(epoch, 5);
        let accepted = q.window.lock().unwrap().peer_at;
        for (route, sequence) in [(2, 5), (2, 4), (1, 99)] {
            q.peer_update(Epoch { route, ..epoch }, sequence);
            assert_eq!(q.window.lock().unwrap().peer_at, accepted);
        }
        q.peer_update(Epoch { route: 3, ..epoch }, 1);
        assert_eq!(q.window.lock().unwrap().peer_sequence.unwrap().1, 1);
    }
}
