//! Opt-in, bounded diagnostic capture. Producers only update memory; the writer
//! owns all filesystem work and never participates in input authority.
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use yalis_core::Epoch;

pub const TIMING_MARKER: &str = "timing-capture.json";
const FILE_BYTES: u64 = 8 * 1024 * 1024;
const FILES: usize = 8;
const RETENTION_MS: u64 = 48 * 60 * 60 * 1000;
const NAMES: [&str; 10] = [
    "quic_rtt",
    "native_round_trip",
    "native_pending_age",
    "peer_update_late",
    "session_tick_late",
    "worker_write",
    "owner_loop_gap",
    "owner_poll",
    "source_cycle",
    "outside_source_cycle",
];

#[derive(Clone, Copy)]
pub enum TimingStage {
    QuicRtt,
    NativeRoundTrip,
    NativePendingAge,
    PeerUpdateLate,
    SessionTickLate,
    WorkerWrite,
    OwnerLoopGap,
    OwnerPoll,
    SourceCycle,
    OutsideSourceCycle,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Capture {
    schema: u32,
    until_unix_ms: u64,
}
#[derive(Default)]
struct Peer {
    at: Option<Instant>,
    sequence: Option<(Epoch, u64)>,
    period_us: u64,
}

pub struct TimingMetrics {
    active: AtomicBool,
    connected: AtomicBool,
    generation: AtomicU64,
    started: Instant,
    until: Instant,
    next_transport_us: AtomicU64,
    peaks: [AtomicU64; NAMES.len()],
    transport: [AtomicU64; 8],
    peer: Mutex<Peer>,
}
impl Default for TimingMetrics {
    fn default() -> Self {
        Self {
            active: AtomicBool::new(true),
            connected: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            started: Instant::now(),
            until: Instant::now() + Duration::from_secs(24 * 60 * 60),
            next_transport_us: AtomicU64::new(0),
            peaks: std::array::from_fn(|_| AtomicU64::new(0)),
            transport: std::array::from_fn(|_| AtomicU64::new(0)),
            peer: Mutex::new(Peer::default()),
        }
    }
}
impl TimingMetrics {
    pub fn active(&self) -> bool {
        self.active.load(Ordering::Relaxed) && Instant::now() < self.until
    }
    pub fn record(&self, stage: TimingStage, elapsed: Duration) {
        if self.active() {
            // Zero encodes "not sampled", so a genuine zero remains distinguishable.
            self.peaks[stage as usize]
                .fetch_max(micros(elapsed).saturating_add(1), Ordering::Relaxed);
        }
    }
    pub fn connected(&self, connected: bool) {
        self.connected.store(connected, Ordering::Relaxed);
        if connected {
            self.generation.fetch_add(1, Ordering::Relaxed);
        }
        for counter in &self.transport {
            counter.store(0, Ordering::Relaxed);
        }
        self.next_transport_us.store(0, Ordering::Relaxed);
        if let Ok(mut peer) = self.peer.try_lock() {
            *peer = Peer::default();
        }
    }
    pub fn network(&self, link: &yalis_transport::Link) {
        if !self.active() {
            return;
        }
        let now = micros(self.started.elapsed());
        let next = self.next_transport_us.load(Ordering::Relaxed);
        if now < next
            || self
                .next_transport_us
                .compare_exchange(
                    next,
                    now.saturating_add(250_000),
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                )
                .is_err()
        {
            return;
        }
        let stats = link.stats();
        let values = [
            stats.udp_tx.datagrams,
            stats.udp_rx.datagrams,
            stats.udp_tx.bytes,
            stats.udp_rx.bytes,
            stats.path.lost_packets,
            stats.path.congestion_events,
            stats.path.cwnd,
            micros(stats.path.min_rtt),
        ];
        for (target, value) in self.transport.iter().zip(values) {
            target.store(value, Ordering::Relaxed);
        }
    }
    pub fn peer_period(&self, ms: u64) {
        if let Ok(mut peer) = self.peer.try_lock() {
            if peer.period_us == 0 || ms == 0 {
                peer.at = (ms != 0).then(Instant::now);
                peer.sequence = None;
            }
            peer.period_us = ms * 1000;
        }
    }
    pub fn peer_update(&self, epoch: Epoch, seq: u64) {
        if !self.active() {
            return;
        }
        if let Ok(mut peer) = self.peer.try_lock() {
            if peer.period_us == 0
                || peer.sequence.is_some_and(|(old, n)| {
                    old.session == epoch.session
                        && (epoch.route < old.route || epoch.route == old.route && seq <= n)
                })
            {
                return;
            }
            let now = Instant::now();
            if let Some(at) = peer.at {
                self.record(
                    TimingStage::PeerUpdateLate,
                    Duration::from_micros(
                        micros(now.saturating_duration_since(at)).saturating_sub(peer.period_us),
                    ),
                );
            }
            peer.at = Some(now);
            peer.sequence = Some((epoch, seq));
        }
    }
    /// Read and reset diagnostic peaks only; UI observation is independent.
    pub fn snapshot(&self) -> Value {
        if let Ok(peer) = self.peer.try_lock()
            && peer.period_us != 0
            && let Some(at) = peer.at
        {
            self.record(
                TimingStage::PeerUpdateLate,
                Duration::from_micros(micros(at.elapsed()).saturating_sub(peer.period_us)),
            );
        }
        let peaks: serde_json::Map<String, Value> = NAMES
            .iter()
            .zip(&self.peaks)
            .map(|(name, peak)| {
                (
                    (*name).into(),
                    json!(peak.swap(0, Ordering::Relaxed).checked_sub(1)),
                )
            })
            .collect();
        let values: Vec<_> = self
            .transport
            .iter()
            .map(|v| v.load(Ordering::Relaxed))
            .collect();
        json!({"event":"sample", "time_unix_ms":unix_ms(), "elapsed_us":micros(self.started.elapsed()),
            "pid":std::process::id(), "generation":self.generation.load(Ordering::Relaxed),
            "connected":self.connected.load(Ordering::Relaxed), "max_us":peaks,
            "transport":{"udp_tx":values[0], "udp_rx":values[1], "tx_bytes":values[2], "rx_bytes":values[3],
                "lost_packets":values[4], "congestion_events":values[5], "cwnd_bytes":values[6], "min_rtt_us":values[7]}})
    }
}

pub fn start_timing(
    directory: &Path,
    status: Weak<Mutex<crate::DesktopStatus>>,
) -> io::Result<Option<Arc<TimingMetrics>>> {
    let marker = directory.join(TIMING_MARKER);
    let path = directory.join("logs/timing.jsonl");
    let bytes = match fs::read(&marker) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return resume_retention(path, status),
        Err(e) => return Err(e),
    };
    if bytes.len() > 1024 {
        return Err(io::Error::other("Timing marker length limit"));
    }
    let capture: Capture = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
    let remaining = capture.until_unix_ms.saturating_sub(unix_ms());
    if capture.schema != 1 || remaining > 24 * 60 * 60 * 1000 {
        return Err(io::Error::other(
            "Timing capture must expire within 24 hours",
        ));
    }
    if remaining == 0 {
        return resume_retention(path, status);
    }
    fs::create_dir_all(path.parent().unwrap())?;
    let metrics = Arc::new(TimingMetrics {
        until: Instant::now() + Duration::from_millis(remaining),
        ..TimingMetrics::default()
    });
    let writer = metrics.clone();
    std::thread::Builder::new().name("yalis-timing-log".into()).spawn(move || {
        let end = Instant::now() + Duration::from_millis(remaining);
        // Only the writer rotates or expires files during capture.
        expire_segments(&path, unix_ms());
        let mut cleanup = Instant::now();
        let result = (|| -> io::Result<()> {
            write_row(&path, &json!({"event":"started", "time_unix_ms":unix_ms(), "pid":std::process::id(),
                "until_unix_ms":capture.until_unix_ms, "retention_bytes":FILE_BYTES * FILES as u64}), FILE_BYTES, FILES)?;
            let mut last_sample = Instant::now();
            loop {
                let expected = Instant::now() + Duration::from_secs(1);
                std::thread::sleep(Duration::from_secs(1));
                if Instant::now() >= end || !marker.is_file() { break; }
                let Some(status) = status.upgrade() else { break; };
                if cleanup.elapsed() >= Duration::from_secs(15 * 60) {
                    expire_segments(&path, unix_ms());
                    cleanup = Instant::now();
                }
                let mut row = writer.snapshot();
                row["interval_us"] = json!(micros(last_sample.elapsed()));
                last_sample = Instant::now();
                row["writer_wake_late_us"] = json!(micros(Instant::now().saturating_duration_since(expected)));
                if let Ok(status) = status.try_lock() {
                    row["role"] = json!(status.role_name()); row["phase"] = json!(status.phase); row["route"] = json!(status.route);
                }
                write_row(&path, &row, FILE_BYTES, FILES)?;
            }
            write_row(&path, &json!({"event":"stopped", "time_unix_ms":unix_ms(), "pid":std::process::id()}), FILE_BYTES, FILES)
        })();
        writer.active.store(false, Ordering::Relaxed);
        if let Err(error) = result { eprintln!("Timing capture stopped: {error}"); }
        finish_retention(&path, status);
    })?;
    Ok(Some(metrics))
}
fn micros(d: Duration) -> u64 {
    d.as_micros().min(u128::from(u64::MAX)) as u64
}
fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u128::from(u64::MAX)) as u64
}
fn archive(path: &Path, index: usize) -> PathBuf {
    path.with_extension(format!("jsonl.{index}"))
}
fn resume_retention(
    path: PathBuf,
    owner: Weak<Mutex<crate::DesktopStatus>>,
) -> io::Result<Option<Arc<TimingMetrics>>> {
    if path.is_file() || (1..FILES).any(|i| archive(&path, i).is_file()) {
        std::thread::Builder::new()
            .name("yalis-timing-retention".into())
            .spawn(move || finish_retention(&path, owner))?;
    }
    Ok(None)
}

fn finish_retention(path: &Path, owner: Weak<Mutex<crate::DesktopStatus>>) {
    while owner.strong_count() != 0 && expire_segments(path, unix_ms()) {
        std::thread::sleep(Duration::from_secs(15 * 60));
    }
}

fn expire_segments(path: &Path, now: u64) -> bool {
    let mut remaining = false;
    for index in 0..FILES {
        let file = if index == 0 {
            path.to_owned()
        } else {
            archive(path, index)
        };
        if !fs::symlink_metadata(&file).is_ok_and(|m| m.is_file()) {
            continue;
        }
        let Ok(handle) = fs::File::open(&file) else {
            continue;
        };
        let mut line = String::new();
        if BufReader::new(handle.take(4096))
            .read_line(&mut line)
            .is_err()
        {
            continue;
        }
        let Ok(first) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let Some(at) = first["time_unix_ms"].as_u64() else {
            continue;
        };
        if !matches!(
            first["event"].as_str(),
            Some("started" | "sample" | "stopped")
        ) {
            continue;
        }
        if now.saturating_sub(at) >= RETENTION_MS {
            remaining |= fs::remove_file(file).is_err();
        } else {
            remaining = true;
        }
    }
    remaining
}
fn write_row(path: &Path, value: &Value, bytes: u64, files: usize) -> io::Result<()> {
    let mut row = serde_json::to_vec(value).map_err(io::Error::other)?;
    row.push(b'\n');
    if fs::metadata(path).is_ok_and(|m| m.len().saturating_add(row.len() as u64) > bytes) {
        let oldest = archive(path, files - 1);
        if oldest.exists() {
            fs::remove_file(oldest)?;
        }
        for index in (1..files - 1).rev() {
            let source = archive(path, index);
            if source.exists() {
                fs::rename(source, archive(path, index + 1))?;
            }
        }
        fs::rename(path, archive(path, 1))?;
    }
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)?.write_all(&row)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn component_peaks_are_independent_and_zero_is_not_a_missing_sample() {
        let metrics = TimingMetrics::default();
        metrics.record(TimingStage::NativeRoundTrip, Duration::from_millis(250));
        metrics.record(TimingStage::QuicRtt, Duration::ZERO);
        let row = metrics.snapshot();
        assert_eq!(row["max_us"]["native_round_trip"], 250_000);
        assert_eq!(row["max_us"]["quic_rtt"], 0);
        assert!(row["max_us"]["worker_write"].is_null());
        assert!(metrics.snapshot()["max_us"]["native_round_trip"].is_null());
        metrics.active.store(false, Ordering::Relaxed);
        metrics.record(TimingStage::NativeRoundTrip, Duration::from_millis(500));
        assert!(metrics.snapshot()["max_us"]["native_round_trip"].is_null());
    }
    #[test]
    fn rotation_is_bounded_and_text_uses_lf() {
        let directory = std::env::temp_dir().join(format!("yalis-timing-{}", std::process::id()));
        fs::create_dir(&directory).unwrap();
        let path = directory.join("timing.jsonl");
        for index in 0..20 {
            write_row(&path, &json!({"index":index}), 40, 3).unwrap();
        }
        assert!(fs::read_dir(&directory).unwrap().count() <= 3);
        for entry in fs::read_dir(&directory).unwrap() {
            let bytes = fs::read(entry.unwrap().path()).unwrap();
            assert!(!bytes.contains(&b'\r'));
            for line in bytes.split(|b| *b == b'\n').filter(|b| !b.is_empty()) {
                serde_json::from_slice::<Value>(line).unwrap();
            }
        }
        fs::remove_dir_all(directory).unwrap();
    }
    #[test]
    fn retention_prunes_only_recognized_expired_timing_segments() {
        let dir = std::env::temp_dir().join(format!("yalis-expiry-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("timing.jsonl");
        let old = json!({"event":"sample","time_unix_ms":1}).to_string();
        fs::write(archive(&path, 1), &old).unwrap();
        fs::write(archive(&path, 2), "unrelated").unwrap();
        fs::write(dir.join("service.jsonl"), &old).unwrap();
        fs::write(
            &path,
            json!({"event":"started","time_unix_ms":100_000}).to_string(),
        )
        .unwrap();
        assert!(expire_segments(&path, RETENTION_MS + 1));
        assert!(!archive(&path, 1).exists());
        assert!(path.exists());
        assert!(!expire_segments(&path, RETENTION_MS + 100_000));
        assert!(!path.exists());
        assert_eq!(fs::read_to_string(archive(&path, 2)).unwrap(), "unrelated");
        assert_eq!(fs::read_to_string(dir.join("service.jsonl")).unwrap(), old);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn opt_in_capture_stops_when_marker_is_removed() {
        let directory = std::env::temp_dir().join(format!("yalis-capture-{}", std::process::id()));
        fs::create_dir(&directory).unwrap();
        let status = Arc::new(Mutex::new(crate::DesktopStatus::idle(
            crate::Settings::initial(crate::ConfiguredRole::Client),
        )));
        assert!(
            start_timing(&directory, Arc::downgrade(&status))
                .unwrap()
                .is_none()
        );
        let marker = directory.join(TIMING_MARKER);
        fs::write(
            &marker,
            json!({"schema":1,"until_unix_ms":unix_ms()+10_000}).to_string(),
        )
        .unwrap();
        let metrics = start_timing(&directory, Arc::downgrade(&status))
            .unwrap()
            .unwrap();
        metrics.record(TimingStage::NativeRoundTrip, Duration::from_millis(200));
        let path = directory.join("logs/timing.jsonl");
        let until = Instant::now() + Duration::from_secs(4);
        while !fs::read_to_string(&path).is_ok_and(|s| s.contains("native_round_trip")) {
            assert!(Instant::now() < until, "Timing writer did not publish");
            std::thread::sleep(Duration::from_millis(10));
        }
        fs::remove_file(marker).unwrap();
        while metrics.active() {
            assert!(
                Instant::now() < until,
                "Removing the marker did not stop capture"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let text = fs::read_to_string(path).unwrap();
        assert!(text.contains("stopped") && text.contains("200000"));
        assert!(!text.contains("settings") && !text.contains("public_identity"));
        fs::remove_dir_all(directory).unwrap();
    }
}
