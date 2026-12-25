use crate::{
    audio::{IoCounters, Sink, Source},
    packet::Packet,
    playout::{Frame, Playout},
    tls::Hello,
    *,
};
use serde::Serialize;
use std::{
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
    time::{Duration, Instant},
};

// Endpoints exchange interval means on the media connection. No clock synchronization
// required. Driver, external device and recording-app buffers are outside this estimate.
#[derive(Default)]
struct Mean {
    total: f64,
    count: usize,
}
impl Mean {
    fn add(&mut self, n: f64) {
        self.total += n;
        self.count += 1;
    }
    fn ms(&self) -> Option<u32> {
        (self.count > 0).then(|| (self.total / self.count as f64).round() as u32)
    }
}
#[derive(Default)]
struct LatencyWindow {
    capture: Mean,
    playback: Mean,
}
impl LatencyWindow {
    fn finish(self) -> Timing {
        Timing {
            capture: self.capture.ms(),
            playback: self.playback.ms(),
        }
    }
}
#[derive(Default, Clone, Copy, Debug, PartialEq)]
struct Timing {
    capture: Option<u32>,
    playback: Option<u32>,
}
impl Timing {
    fn encode(self, run: u64) -> Vec<u8> {
        let mut data = b"YAT1".to_vec();
        data.extend(run.to_be_bytes());
        for n in [self.capture, self.playback] {
            data.extend(n.unwrap_or(u32::MAX).to_be_bytes());
        }
        data
    }
    fn decode(data: &[u8], run: u64) -> Option<Self> {
        if data.len() != 20 || data[..4] != *b"YAT1" || data[4..12] != run.to_be_bytes() {
            return None;
        }
        let ms = |offset| {
            let n = u32::from_be_bytes(data[offset..offset + 4].try_into().unwrap());
            (n < 60_000).then_some(n)
        };
        Some(Self {
            capture: ms(12),
            playback: ms(16),
        })
    }
}
fn queue_ms(io: &IoCounters) -> f64 {
    io.queued_frames.load(Ordering::Relaxed) as f64 * 1000. / RATE as f64
        + io.endpoint_us.load(Ordering::Relaxed) as f64 / 1000.
}
fn estimate(capture: Option<u32>, playback: Option<u32>, network: f64) -> Option<u32> {
    Some((capture? as f64 + playback? as f64 + network).round() as u32)
}
#[derive(Default, Debug, Serialize)]
pub struct Summary {
    pub elapsed_ms: u64,
    pub peer_closed: bool,
    pub sent: u64,
    pub received_frames: u64,
    pub source_skips: u64,
    pub invalid_packets: u64,
    pub decode_errors: u64,
    pub send_errors: u64,
    pub rms: f64,
    pub peak: f32,
    pub source_dropped_samples: u64,
    pub source_underrun_samples: u64,
    pub sink_dropped_samples: u64,
    pub sink_underrun_samples: u64,
    pub source_startup_discarded_samples: u64,
    pub source_startup_silence_samples: u64,
    pub sink_startup_silence_samples: u64,
    pub device_errors: u64,
    pub source_clock: crate::audio::ClockMetrics,
    pub sink_clock: crate::audio::ClockMetrics,
    pub playout: crate::playout::Counters,
}
fn channels(n: u8) -> opus::Channels {
    if n == 1 {
        opus::Channels::Mono
    } else {
        opus::Channels::Stereo
    }
}
pub async fn run(
    connection: &quinn::Connection,
    local: &Hello,
    remote: &Hello,
    source: &str,
    sink: &str,
    duration: Duration,
) -> Result<Summary> {
    run_with_level(
        connection,
        local,
        remote,
        source,
        sink,
        duration,
        Arc::new(AtomicU8::new(crate::level::UNITY)),
    )
    .await
}
pub async fn run_with_level(
    connection: &quinn::Connection,
    local: &Hello,
    remote: &Hello,
    source: &str,
    sink: &str,
    duration: Duration,
    level: Arc<AtomicU8>,
) -> Result<Summary> {
    let mut gain = crate::level::Gain::new(level.load(Ordering::Acquire));
    let transmitting = source != "none";
    let setup = Instant::now();
    let input = Arc::new(IoCounters::default());
    let output = Arc::new(IoCounters::default());
    // Opening a hardware adapter is explicit and occurs only after mTLS + format negotiation.
    let mut source = Source::open(source, local.channels as usize, input.clone())?;
    let mut sink = Sink::open(sink, remote.channels as usize, output.clone())?;
    let mut encoder =
        opus::Encoder::new(RATE, channels(local.channels), opus::Application::LowDelay)?;
    encoder.set_bitrate(opus::Bitrate::Bits(if local.host {
        48_000
    } else {
        96_000
    }))?;
    encoder.set_vbr(false)?;
    encoder.set_complexity(5)?;
    let mut decoder = opus::Decoder::new(RATE, channels(remote.channels))?;
    // A fast peer must not fill the media queue while the other opens WASAPI.
    tokio::time::timeout(Duration::from_secs(5), async {
        let (mut tx, mut rx) = if local.host {
            connection.accept_bi().await?
        } else {
            connection.open_bi().await?
        };
        tx.write_all(b"ready").await?;
        tx.finish()?;
        if rx.read_to_end(5).await? != b"ready" {
            return Err(invalid("Audio media readiness rejected"));
        }
        Ok::<_, Error>(())
    })
    .await
    .map_err(|_| invalid("Audio device readiness timed out"))??;
    source.begin_media();
    eprintln!(
        "{}",
        serde_json::json!({"event":"audio_media_ready","setup_ms":setup.elapsed().as_millis()})
    );
    let mut playout = Playout::new(remote.run, remote.channels);
    let timing_enabled = connection
        .handshake_data()
        .and_then(|d| d.downcast::<quinn::crypto::rustls::HandshakeData>().ok())
        .is_some_and(|d| d.protocol.as_deref() == Some(crate::tls::TIMING_ALPN));
    let codec_ms = encoder.get_lookahead()? as f64 * 1000. / RATE as f64;
    let mut latency = LatencyWindow::default();
    let mut peer_timing = None;
    let mut summary = Summary::default();
    let start = Instant::now();
    let until = tokio::time::sleep(duration);
    tokio::pin!(until);
    let mut tx = tokio::time::interval(Duration::from_millis(FRAME_MS));
    tx.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut clock = tokio::time::interval(Duration::from_millis(2));
    clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut stats = tokio::time::interval(Duration::from_secs(5));
    stats.tick().await;
    let mut encoded = [0; 488];
    let mut decoded = vec![0.0; FRAME * remote.channels as usize];
    let mut next = 0;
    let mut square = 0.0;
    let mut samples = 0_u64;
    'media: loop {
        // Adapter loss (including the owned Android PCM pipe) must retire the
        // optional media owner promptly, not wait for the five-second report.
        if input.device_errors.load(Ordering::Relaxed)
            + output.device_errors.load(Ordering::Relaxed)
            > 0
        {
            return Err(std::io::Error::other(format!(
                "Selected audio endpoint failed; capture={}; playback={}",
                crate::audio::error_kind(input.device_error_kind.load(Ordering::Relaxed)),
                crate::audio::error_kind(output.device_error_kind.load(Ordering::Relaxed))
            ))
            .into());
        }
        tokio::select! {
            _ = &mut until => break,
            _ = connection.closed() => {summary.peer_closed=true;break;},
            _ = tx.tick(), if transmitting => {
                let slot = (start.elapsed().as_millis() / FRAME_MS as u128) as u64;
                if slot < next { continue; }
                // Windows may wake at ~15 ms even for a 10 ms timer. Preserve
                // short callback batches, but never catch up an old backlog.
                let first = next.max(slot.saturating_sub(2));
                summary.source_skips += first - next;
                next = slot + 1;
                for sequence in first..=slot {
                    let length = encoder.encode_float(&source.frame()?, &mut encoded)?;
                    let data = Packet {
                        run: local.run,
                        sequence,
                        channels: local.channels,
                        payload: encoded[..length].to_vec(),
                    }.encode()?;
                    match connection.send_datagram(data.into()) {
                        Ok(())=>{
                            summary.sent+=1;
                            latency.capture.add(queue_ms(&input) + FRAME_MS as f64 / 2. + codec_ms);
                        },
                        Err(quinn::SendDatagramError::ConnectionLost(_))=>{summary.peer_closed=true;break 'media;},
                        Err(_)=>summary.send_errors+=1,
                    }
                }
            },
            packet = connection.read_datagram() => {
                let Ok(data) = packet else {summary.peer_closed=true;break;};
                if timing_enabled && data.starts_with(b"YAT1") {
                    if let Some(value) = Timing::decode(&data, remote.run) {
                        peer_timing = Some((Instant::now(), value));
                    }
                    continue;
                }
                match Packet::decode(&data) {
                    Ok(packet) => playout.push(packet, Instant::now()),
                    Err(_) => summary.invalid_packets += 1,
                }
            },
            _ = clock.tick() => for _ in 0..3 {
                let Some(frame) = playout.poll(Instant::now()) else { break };
                decoded.fill(0.0);
                let result = match frame {
                    Frame::Data(bytes) => {
                        if let Some(held) = playout.residence {
                            latency.playback.add(held.as_secs_f64() * 1000. + queue_ms(&output));
                        }
                        decoder.decode_float(&bytes, &mut decoded, false)
                    },
                    Frame::Conceal => decoder.decode_float(&[], &mut decoded, false),
                    Frame::Silence => Ok(FRAME),
                };
                if result.ok() != Some(FRAME) {
                    summary.decode_errors += 1;
                    decoded.fill(0.0);
                }
                gain.apply(&mut decoded,remote.channels as usize,level.load(Ordering::Acquire));
                for &sample in &decoded {
                    summary.peak = summary.peak.max(sample.abs());
                    square += (sample as f64).powi(2);
                    samples += 1;
                }
                summary.received_frames += 1;
                sink.frame(decoded.clone(), &output)?;
            },
            _ = stats.tick() => {
                let network = connection.stats();
                let local_timing = std::mem::take(&mut latency).finish();
                if timing_enabled {
                    let _ = connection.send_datagram(local_timing.encode(local.run).into());
                }
                let peer = peer_timing.filter(|(when, _)| when.elapsed() < Duration::from_secs(12)).map(|(_, t)| t).unwrap_or_default();
                let network_ms = connection.rtt().as_secs_f64() * 500.;
                let outgoing = estimate(local_timing.capture, peer.playback, network_ms);
                let incoming = estimate(peer.capture, local_timing.playback, network_ms);
                let (output_ms, microphone_ms) = if local.host { (incoming, outgoing) } else { (outgoing, incoming) };
                eprintln!("{}", serde_json::json!({
                    "event": "audio_timing",
                    "client_output_ms": output_ms,
                    "host_microphone_ms": microphone_ms,
                    "rtt_ms": connection.rtt().as_secs_f64()*1000.0,
                    "sent": summary.sent,
                    "receive_volume_percent": level.load(Ordering::Acquire),
                    "source_skips": summary.source_skips,
                    "received_frames": summary.received_frames,
                    "peak": summary.peak,
                    "rms": if samples>0 {(square / samples as f64).sqrt()}else{0.0},
                    "source_clock": input.clock(),
                    "sink_clock": output.clock(),
                    "capture_device_warnings": input.device_warnings.load(Ordering::Relaxed),
                    "playback_device_warnings": output.device_warnings.load(Ordering::Relaxed),
                    "playout": playout.counters,
                    "lost_packets": network.path.lost_packets,
                    "congestion_events": network.path.congestion_events,
                }));
            }
        }
    }
    summary.elapsed_ms = start.elapsed().as_millis() as u64;
    summary.rms = if samples > 0 {
        (square / samples as f64).sqrt()
    } else {
        0.0
    };
    summary.playout = playout.counters;
    summary.source_dropped_samples = input.dropped_samples.load(Ordering::Relaxed);
    summary.source_underrun_samples = input.underrun_samples.load(Ordering::Relaxed);
    summary.sink_dropped_samples = output.dropped_samples.load(Ordering::Relaxed);
    summary.sink_underrun_samples = output.underrun_samples.load(Ordering::Relaxed);
    summary.source_startup_discarded_samples =
        input.startup_discarded_samples.load(Ordering::Relaxed);
    summary.source_startup_silence_samples = input.startup_silence_samples.load(Ordering::Relaxed);
    summary.sink_startup_silence_samples = output.startup_silence_samples.load(Ordering::Relaxed);
    summary.device_errors =
        input.device_errors.load(Ordering::Relaxed) + output.device_errors.load(Ordering::Relaxed);
    summary.source_clock = input.clock();
    summary.sink_clock = output.clock();
    Ok(summary)
}
