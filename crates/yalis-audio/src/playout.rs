//! Receiver-clock playout: bounded reorder, no late replay burst, short PLC.
use crate::{FRAME, pacing::Drift};
use crate::{FRAME_MS, packet::Packet};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};
const JITTER: Duration = Duration::from_millis(30);
const MAX_JITTER: Duration = Duration::from_millis(90);
const STALL: Duration = Duration::from_millis(100);
const LIMIT: u64 = 12;
#[derive(Default, Debug, Serialize)]
pub struct Counters {
    pub received: u64,
    pub duplicate: u64,
    pub late: u64,
    pub gaps: u64,
    pub resets: u64,
    pub wrong_stream: u64,
    pub max_queued: usize,
    pub clock_correction_ppm: i64,
    pub target_delay_ms: u64,
    pub jitter_expansions: u64,
    pub arrival_max_gap_us: u64,
}
#[derive(Debug)]
pub enum Frame {
    Data(Vec<u8>),
    Conceal,
    Silence,
}
pub struct Playout {
    run: u64,
    channels: u8,
    next: Option<u64>,
    due: Option<Instant>,
    queue: BTreeMap<u64, (Instant, Vec<u8>)>,
    pub(crate) residence: Option<Duration>,
    missing: u8,
    prime: Option<Instant>,
    drift: Drift,
    ratio: f64,
    cushion: Duration,
    last_expansion: Option<Instant>,
    arrival: Option<(u64, Instant)>,
    pub counters: Counters,
}
impl Playout {
    pub fn new(run: u64, channels: u8) -> Self {
        Self {
            run,
            channels,
            next: None,
            due: None,
            queue: BTreeMap::new(),
            residence: None,
            missing: 0,
            prime: None,
            drift: Drift::default(),
            ratio: 1.0,
            cushion: JITTER,
            last_expansion: None,
            arrival: None,
            counters: Counters {
                target_delay_ms: JITTER.as_millis() as u64,
                ..Counters::default()
            },
        }
    }
    pub fn push(&mut self, p: Packet, now: Instant) {
        if p.run != self.run || p.channels != self.channels {
            self.counters.wrong_stream += 1;
            return;
        }
        self.counters.received += 1;
        if let Some((sequence, previous)) = self.arrival
            && p.sequence > sequence
        {
            self.counters.arrival_max_gap_us = self
                .counters
                .arrival_max_gap_us
                .max(now.saturating_duration_since(previous).as_micros() as u64);
        }
        if self
            .arrival
            .is_none_or(|(sequence, _)| p.sequence > sequence)
        {
            self.arrival = Some((p.sequence, now));
        }
        if self.next.is_some_and(|next| p.sequence < next) {
            self.counters.late += 1;
            // Loss and lateness differ: recently missed audio that subsequently
            // arrives proves the current deadline was too short. Add a bounded
            // frame of cushion, at most twice a second. Never replay that frame.
            if self.next.is_some_and(|next| next - p.sequence <= LIMIT)
                && self.cushion < MAX_JITTER
                && self.last_expansion.is_none_or(|last| {
                    now.saturating_duration_since(last) >= Duration::from_millis(500)
                })
            {
                let extra = Duration::from_millis(FRAME_MS);
                self.cushion += extra;
                self.due = self.due.map(|due| due + extra);
                self.last_expansion = Some(now);
                self.counters.target_delay_ms = self.cushion.as_millis() as u64;
                self.counters.jitter_expansions += 1;
            }
            return;
        }
        if self
            .next
            .is_none_or(|next| p.sequence.saturating_sub(next) > LIMIT)
        {
            self.queue.clear();
            self.next = Some(p.sequence);
            self.due = Some(now + self.cushion);
            self.missing = 0;
            self.prime = Some(now);
            self.drift = Drift::default();
            self.ratio = 1.0;
            self.counters.clock_correction_ppm = 0;
            self.counters.resets += 1;
        }
        if self.queue.contains_key(&p.sequence) {
            self.counters.duplicate += 1;
            return;
        }
        if self.queue.len() >= LIMIT as usize {
            self.counters.late += 1;
            return;
        }
        self.queue.insert(p.sequence, (now, p.payload));
        self.counters.max_queued = self.counters.max_queued.max(self.queue.len());
    }
    pub fn poll(&mut self, now: Instant) -> Option<Frame> {
        let due = self.due?;
        if now < due {
            return None;
        }
        if now.saturating_duration_since(due) > STALL {
            // Re-prime after scheduler stalls; never catch up with a burst of old sound.
            self.queue.clear();
            self.next = None;
            self.due = None;
            self.missing = 0;
            self.prime = None;
            self.drift = Drift::default();
            self.ratio = 1.0;
            self.counters.clock_correction_ppm = 0;
            self.counters.resets += 1;
            return Some(Frame::Silence);
        }
        let next = self.next?;
        self.next = next.checked_add(1);
        let data = self.queue.remove(&next);
        // The two computers' monotonic clocks are independent too. Track the
        // sender's cadence slowly rather than filling/draining a fixed buffer.
        // Warm up first; a missing packet is not evidence of oscillator drift.
        if data.is_some()
            && self
                .prime
                .is_some_and(|p| now.duration_since(p) >= Duration::from_secs(2))
        {
            let target = (self.cushion.as_millis() as usize / FRAME_MS as usize + 1) * FRAME;
            self.ratio = self.drift.update((self.queue.len() + 1) * FRAME, target);
            self.counters.clock_correction_ppm = self.drift.ppm();
        }
        self.due = Some(due + Duration::from_secs_f64(FRAME_MS as f64 / 1_000.0 * self.ratio));
        if let Some((arrival, data)) = data {
            self.residence = Some(now.saturating_duration_since(arrival));
            self.missing = 0;
            return Some(Frame::Data(data));
        }
        self.counters.gaps += 1;
        self.missing = self.missing.saturating_add(1);
        Some(if self.missing <= 3 {
            Frame::Conceal
        } else {
            Frame::Silence
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn packet(sequence: u64) -> Packet {
        Packet {
            run: 1,
            channels: 2,
            sequence,
            payload: vec![sequence as u8],
        }
    }
    #[test]
    fn late_bursts_expand_only_a_bounded_cushion_without_replaying_history() {
        let start = Instant::now();
        let mut p = Playout::new(1, 2);
        for cycle in 0..20u64 {
            let now = start + Duration::from_millis(cycle * 600);
            let seq = cycle * 100;
            p.push(packet(seq), now);
            let due = p.due.unwrap();
            assert!(matches!(p.poll(due), Some(Frame::Data(_))));
            p.push(packet(seq), due + Duration::from_millis(1));
            p.push(packet(seq), due + Duration::from_millis(2));
            assert!(p.cushion <= MAX_JITTER);
            assert_eq!(p.next, Some(seq + 1));
        }
        assert_eq!(p.counters.target_delay_ms, 90);
        assert_eq!(p.counters.jitter_expansions, 6);
        assert_eq!(p.counters.late, 40);
    }
    #[test]
    fn recurrent_wifi_sized_bursts_stop_causing_continuous_late_audio() {
        fn simulate(adaptive: bool) -> Counters {
            let start = Instant::now();
            let mut p = Playout::new(1, 2);
            if !adaptive {
                p.last_expansion = Some(start + Duration::from_secs(100));
            }
            let mut arrivals: Vec<_> = (0..1000u64)
                .map(|n| {
                    let burst = if n >= 100 && n % 100 < 10 { 50 } else { 0 };
                    (n * 10 + burst, n)
                })
                .collect();
            arrivals.sort_unstable();
            let mut index = 0;
            let mut last = None;
            for ms in (0..10_000u64).step_by(2) {
                let now = start + Duration::from_millis(ms);
                while index < arrivals.len() && arrivals[index].0 <= ms {
                    p.push(packet(arrivals[index].1), now);
                    index += 1;
                }
                while let Some(frame) = p.poll(now) {
                    if let Frame::Data(bytes) = frame {
                        // Payload wraps, but successful media must never be replayed
                        // in immediate succession by jitter recovery.
                        assert_ne!(last, Some(bytes[0]));
                        last = Some(bytes[0]);
                    }
                }
                assert!(p.queue.len() <= LIMIT as usize);
            }
            p.counters
        }
        let fixed = simulate(false);
        let adaptive = simulate(true);
        assert!(fixed.late > 20);
        assert!(
            adaptive.late * 3 < fixed.late,
            "fixed={}; adaptive={}",
            fixed.late,
            adaptive.late
        );
        assert!(adaptive.target_delay_ms <= 90);
    }
    #[test]
    fn reorder_and_duplicate_never_replay_audio_and_wrong_runs_cannot_reset_clock() {
        let now = Instant::now();
        let mut p = Playout::new(1, 2);
        for n in [0, 2, 1, 1] {
            p.push(packet(n), now);
        }
        for n in 0..3 {
            assert!(
                matches!(p.poll(now+JITTER+Duration::from_millis(n*10)),Some(Frame::Data(ref b)) if b==&[n as u8])
            );
        }
        p.push(packet(0), now);
        let mut other = packet(100);
        other.run = 2;
        p.push(other, now);
        assert_eq!(p.counters.duplicate, 1);
        assert_eq!(p.counters.late, 1);
        assert_eq!(p.counters.wrong_stream, 1);
    }
    #[test]
    fn short_loss_conceals_then_mutes_and_a_stall_drops_old_queue() {
        let now = Instant::now();
        let mut p = Playout::new(1, 1);
        let mut first = packet(0);
        first.channels = 1;
        p.push(first, now);
        assert!(matches!(p.poll(now + JITTER), Some(Frame::Data(_))));
        for n in 1..4 {
            assert!(matches!(
                p.poll(now + JITTER + Duration::from_millis(n * 10)),
                Some(Frame::Conceal)
            ));
        }
        assert!(matches!(
            p.poll(now + JITTER + Duration::from_millis(40)),
            Some(Frame::Silence)
        ));
        assert!(matches!(
            p.poll(now + Duration::from_secs(2)),
            Some(Frame::Silence)
        ));
        assert!(p.poll(now + Duration::from_secs(2)).is_none());
        let mut fresh = packet(200);
        fresh.channels = 1;
        p.push(fresh, now + Duration::from_secs(2));
        assert!(p.poll(now + Duration::from_secs(2)).is_none());
        assert!(matches!(
            p.poll(now + Duration::from_secs(2) + JITTER),
            Some(Frame::Data(_))
        ));
    }
    #[test]
    fn burst_after_large_gap_is_bounded_and_restarts_with_fresh_sequence() {
        let now = Instant::now();
        let mut p = Playout::new(1, 2);
        for n in 0..200 {
            p.push(packet(n), now);
            assert!(p.queue.len() <= 12);
        }
        assert!(p.counters.resets > 1);
        assert!(p.counters.max_queued <= 12);
    }

    #[test]
    fn independent_peer_clock_skew_does_not_empty_or_overfill_playout() {
        for skew in [-1_000.0, 1_000.0] {
            let start = Instant::now();
            let mut p = Playout::new(1, 2);
            let mut next = 0;
            let mut played = 0;
            // Two simulated minutes; fixed cadence drifts by twelve packets.
            for us in (0..120_000_000_u64).step_by(1_000) {
                let now = start + Duration::from_micros(us);
                let due = (us as f64 / 10_000.0 * (1.0 + skew / 1_000_000.0)) as u64;
                while next <= due {
                    p.push(packet(next), now);
                    next += 1;
                }
                if let Some(frame) = p.poll(now) {
                    assert!(
                        matches!(frame, Frame::Data(_)),
                        "skew {skew}, time {us}, {:?}",
                        p.counters
                    );
                    played += 1;
                }
            }
            assert!(played > 11_900);
            assert_eq!(p.counters.resets, 1);
            assert_eq!(p.counters.late, 0);
            assert!(p.counters.max_queued <= 7, "{:?}", p.counters);
            assert!((p.counters.clock_correction_ppm as f64 + skew).abs() < 400.0);
        }
    }
}
