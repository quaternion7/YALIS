//! Finite proof adapters. Callbacks only touch preallocated SPSC sample rings.
//! No disk recording, default-device changes, or endpoint installation.
#[cfg(feature = "native-devices")]
use crate::pacing::Playback;
use crate::pacing::{self, Capture};
use crate::*;
#[cfg(feature = "native-devices")]
use cpal::{
    FromSample, Sample, SizedSample,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
#[cfg(feature = "native-devices")]
use rtrb::Producer;
use rtrb::{Consumer, RingBuffer};
use std::{
    io::{Read, Write},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering},
        mpsc,
    },
};

#[cfg(feature = "native-devices")]
use std::time::{Duration, Instant};
#[cfg(feature = "native-devices")]
type NativeStream = cpal::Stream;
#[cfg(not(feature = "native-devices"))]
type NativeStream = ();

#[cfg(all(target_os = "linux", feature = "native-devices"))]
mod pulse;

fn monitor_command(target: &str) -> std::process::Command {
    let mut command = std::process::Command::new("parec");
    let (name, id) = ("YALIS shared output", "dev.yalis.audio.output-capture");
    command
        .args([
            "--record",
            "--raw",
            "--format=s16le",
            "--rate=48000",
            "--channels=2",
            "--latency-msec=20",
            "--client-name=YALIS",
            "--property=node.dont-fallback=true",
            "--property=node.dont-reconnect=true",
            "--property=node.dont-move=true",
            "--property=state.restore-target=false",
        ])
        .arg(format!("--stream-name={name}"))
        .arg(format!("--property=application.id={id}"))
        .arg(format!("--property=module-stream-restore.id={id}"))
        .arg(format!("--device={target}"));
    command
}
#[cfg(not(feature = "native-devices"))]
pub fn devices() -> Result<()> {
    Err(invalid("Native device enumeration is unavailable"))
}
#[cfg(not(feature = "native-devices"))]
pub fn defaults() -> Result<()> {
    Err(invalid("Native device enumeration is unavailable"))
}

#[derive(Default)]
pub struct IoCounters {
    pub dropped_samples: AtomicU64,
    pub underrun_samples: AtomicU64,
    pub device_errors: AtomicU64,
    pub device_error_kind: AtomicU64,
    pub device_warnings: AtomicU64,
    pub startup_silence_samples: AtomicU64,
    pub startup_discarded_samples: AtomicU64,
    pub underrun_events: AtomicU64,
    pub reprimes: AtomicU64,
    pub queued_frames: AtomicU64,
    pub endpoint_us: AtomicU64,
    pub correction_ppm: AtomicI64,
    pub callback_max_gap_us: AtomicU64,
    pub callback_stalls: AtomicU64,
    pub running: AtomicBool,
}

#[cfg(feature = "native-devices")]
fn device_event(counters: &IoCounters, error: cpal::Error) {
    use cpal::ErrorKind::*;
    // CPAL explicitly keeps these streams active. A scheduling refusal or
    // transient xrun must not tear down every direction of a working route.
    let kind = match error.kind() {
        DeviceChanged | RealtimeDenied | Xrun => {
            counters.device_warnings.fetch_add(1, Ordering::Relaxed);
            return;
        }
        DeviceBusy => 1,
        DeviceNotAvailable => 2,
        HostUnavailable => 3,
        InvalidInput => 4,
        PermissionDenied => 5,
        ResourceExhausted => 6,
        StreamInvalidated => 7,
        UnsupportedConfig => 8,
        UnsupportedOperation => 9,
        BackendError => 10,
        _ => 11,
    };
    counters.device_error_kind.store(kind, Ordering::Relaxed);
    counters.device_errors.fetch_add(1, Ordering::Relaxed);
}
pub fn error_kind(code: u64) -> &'static str {
    match code {
        0 => "pipe/unknown",
        1 => "device-busy",
        2 => "device-unavailable",
        3 => "host-unavailable",
        4 => "invalid-input",
        5 => "permission-denied",
        6 => "resource-exhausted",
        7 => "stream-invalidated",
        8 => "unsupported-config",
        9 => "unsupported-operation",
        10 => "backend-error",
        _ => "other",
    }
}
#[derive(Default, Debug, serde::Serialize)]
pub struct ClockMetrics {
    pub queued_frames: u64,
    pub correction_ppm: i64,
    pub underrun_events: u64,
    pub reprimes: u64,
    pub callback_max_gap_us: u64,
    pub callback_stalls: u64,
    pub underrun_samples: u64,
    pub dropped_samples: u64,
}
impl IoCounters {
    pub fn clock(&self) -> ClockMetrics {
        ClockMetrics {
            queued_frames: self.queued_frames.load(Ordering::Relaxed),
            correction_ppm: self.correction_ppm.load(Ordering::Relaxed),
            underrun_events: self.underrun_events.load(Ordering::Relaxed),
            reprimes: self.reprimes.load(Ordering::Relaxed),
            callback_max_gap_us: self.callback_max_gap_us.load(Ordering::Relaxed),
            callback_stalls: self.callback_stalls.load(Ordering::Relaxed),
            underrun_samples: self.underrun_samples.load(Ordering::Relaxed),
            dropped_samples: self.dropped_samples.load(Ordering::Relaxed),
        }
    }
}

#[cfg(feature = "native-devices")]
pub fn devices() -> Result<()> {
    let host = cpal::default_host();
    for (direction, devices) in [
        ("input", host.input_devices()?.collect::<Vec<_>>()),
        ("output", host.output_devices()?.collect()),
    ] {
        for (index, device) in devices.iter().enumerate() {
            let output = direction == "output";
            let default = if output {
                host.default_output_device()
            } else {
                host.default_input_device()
            };
            let format = if output {
                device.default_output_config()
            } else {
                device.default_input_config()
            }
            .ok();
            // WASAPI default handles are sentinels, not equal to enumerated
            // specific handles. Compare the resolved stable endpoint IDs.
            let id = device.id()?;
            let is_default = default.and_then(|d| d.id().ok()).as_ref() == Some(&id);
            println!(
                "{}",
                serde_json::json!({"direction":direction,"index":index,"name":device.to_string(),"id":id.to_string(),
                    "default":is_default,"format":format.map(|c|serde_json::json!({"rate":c.sample_rate(),"channels":c.channels(),"sample":c.sample_format().to_string()}))})
            );
        }
    }
    Ok(())
}
/// Active WASAPI endpoints and defaults without opening any audio streams or
/// probing sample formats. Called by the isolated inventory process.
#[cfg(all(windows, feature = "native-devices"))]
pub fn endpoints() -> Result<()> {
    let host = cpal::default_host();
    let input = host.default_input_device().and_then(|d| d.id().ok());
    let output = host.default_output_device().and_then(|d| d.id().ok());
    for device in host.devices()? {
        let id = device.id()?;
        let (direction, default) = if device.supports_input() {
            ("input", input.as_ref())
        } else if device.supports_output() {
            ("output", output.as_ref())
        } else {
            continue;
        };
        println!(
            "{}",
            serde_json::json!({"id":id.to_string(), "direction":direction,
            "name":device.to_string(), "default":default == Some(&id)})
        );
    }
    Ok(())
}
#[cfg(feature = "native-devices")]
pub fn defaults() -> Result<()> {
    let host = cpal::default_host();
    for (direction, device) in [
        ("input", host.default_input_device()),
        ("output", host.default_output_device()),
    ] {
        if let Some(device) = device {
            println!(
                "{}",
                serde_json::to_string(&crate::app::Device {
                    id: device.id()?.to_string(),
                    name: device.to_string(),
                    direction: direction.into(),
                })?
            );
        }
    }
    Ok(())
}
#[cfg(feature = "native-devices")]
fn device(selector: &str, output: bool) -> Result<cpal::Device> {
    let host = cpal::default_host();
    if selector == "default" {
        return (if output {
            host.default_output_device()
        } else {
            host.default_input_device()
        })
        .ok_or_else(|| invalid("Default audio device is unavailable"));
    }
    if let Some(id) = selector.strip_prefix('@') {
        let devices = if output {
            host.output_devices()?.collect::<Vec<_>>()
        } else {
            host.input_devices()?.collect()
        };
        return devices
            .into_iter()
            .find(|d| d.id().is_ok_and(|v| v.to_string() == id))
            .ok_or_else(|| invalid("Selected audio endpoint is unavailable"));
    }
    let index = selector.parse::<usize>()?;
    let devices = if output {
        host.output_devices()?.collect::<Vec<_>>()
    } else {
        host.input_devices()?.collect()
    };
    devices
        .into_iter()
        .nth(index)
        .ok_or_else(|| invalid("Selected audio device is unavailable; enumerate again"))
}
#[cfg(feature = "native-devices")]
fn config(device: &cpal::Device, output: bool) -> Result<cpal::SupportedStreamConfig> {
    let config = if output {
        device.default_output_config()?
    } else {
        device.default_input_config()?
    };
    if config.sample_rate() != RATE || !(1..=2).contains(&config.channels()) {
        return Err(invalid(
            "Audio requires a native 48 kHz mono/stereo device; no OS setting was changed",
        ));
    }
    eprintln!(
        "{}",
        serde_json::json!({"device":device.to_string(),"sample_rate":config.sample_rate(),"channels":config.channels(),"format":config.sample_format().to_string()})
    );
    Ok(config)
}
#[cfg(feature = "native-devices")]
fn capture<T>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    channels: usize,
    mut ring: Producer<[f32; 2]>,
    counters: Arc<IoCounters>,
) -> Result<cpal::Stream>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let native = config.channels as usize;
    let error = counters.clone();
    let mut last = Instant::now();
    Ok(device.build_input_stream(
        config,
        move |data: &[T], info| {
            let ts = info.timestamp();
            counters.endpoint_us.store(
                ts.callback.duration_since(ts.capture).as_micros() as u64,
                Ordering::Relaxed,
            );
            let now = Instant::now();
            let gap = now.duration_since(last).as_micros() as u64;
            counters
                .callback_max_gap_us
                .fetch_max(gap, Ordering::Relaxed);
            if gap > 100_000 {
                counters.callback_stalls.fetch_add(1, Ordering::Relaxed);
            }
            last = now;
            for frame in data.chunks_exact(native) {
                let left = f32::from_sample(frame[0]);
                let right = if native == 2 {
                    f32::from_sample(frame[1])
                } else {
                    left
                };
                let pair = if channels == 1 {
                    [(left + right) * 0.5, 0.0]
                } else {
                    [left, right]
                };
                if ring.push(pair).is_err() {
                    counters
                        .dropped_samples
                        .fetch_add(channels as u64, Ordering::Relaxed);
                }
            }
        },
        move |event| device_event(&error, event),
        Some(Duration::from_secs(2)),
    )?)
}
#[cfg(feature = "native-devices")]
struct RenderState {
    last: Instant,
    primed: bool,
    started: bool,
}
#[cfg(feature = "native-devices")]
impl RenderState {
    fn new(now: Instant) -> Self {
        Self {
            last: now,
            primed: false,
            started: false,
        }
    }
    fn fill<T: Sample + FromSample<f32>>(
        &mut self,
        data: &mut [T],
        channels: usize,
        ring: &mut Consumer<[f32; 2]>,
        counters: &IoCounters,
        now: Instant,
    ) {
        let gap = now.duration_since(self.last).as_micros() as u64;
        counters
            .callback_max_gap_us
            .fetch_max(gap, Ordering::Relaxed);
        if gap > 100_000 {
            let queued = ring.slots();
            for _ in 0..queued {
                let _ = ring.pop();
            }
            counters
                .dropped_samples
                .fetch_add((queued * channels) as u64, Ordering::Relaxed);
            self.primed = false;
            counters.running.store(false, Ordering::Relaxed);
            counters.callback_stalls.fetch_add(1, Ordering::Relaxed);
            counters.reprimes.fetch_add(1, Ordering::Relaxed);
        }
        self.last = now;
        // This independent cushion absorbs device callback/timer phasing.
        if !self.primed && ring.slots() >= pacing::CUSHION {
            self.primed = true;
            self.started = true;
            counters.running.store(true, Ordering::Relaxed);
        }
        let mut silence = 0;
        for frame in data.chunks_exact_mut(channels) {
            let pair = match if self.primed { ring.pop().ok() } else { None } {
                Some(pair) => pair,
                None => {
                    if self.primed {
                        self.primed = false;
                        counters.running.store(false, Ordering::Relaxed);
                        counters.reprimes.fetch_add(1, Ordering::Relaxed);
                    }
                    silence += channels;
                    [0.0; 2]
                }
            };
            for (sample, value) in frame.iter_mut().zip(pair) {
                *sample = T::from_sample(value.clamp(-1.0, 1.0));
            }
        }
        if silence > 0 {
            let count = if self.started {
                counters.underrun_events.fetch_add(1, Ordering::Relaxed);
                &counters.underrun_samples
            } else {
                &counters.startup_silence_samples
            };
            count.fetch_add(silence as u64, Ordering::Relaxed);
        }
        counters
            .queued_frames
            .store(ring.slots() as u64, Ordering::Relaxed);
    }
}
#[cfg(feature = "native-devices")]
fn output<T>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    mut ring: Consumer<[f32; 2]>,
    counters: Arc<IoCounters>,
) -> Result<cpal::Stream>
where
    T: SizedSample + FromSample<f32>,
{
    let error = counters.clone();
    let channels = config.channels as usize;
    let mut state = RenderState::new(Instant::now());
    Ok(device.build_output_stream(
        config,
        move |data: &mut [T], info| {
            let ts = info.timestamp();
            counters.endpoint_us.store(
                ts.playback.duration_since(ts.callback).as_micros() as u64,
                Ordering::Relaxed,
            );
            state.fill(data, channels, &mut ring, &counters, Instant::now());
        },
        move |event| device_event(&error, event),
        Some(Duration::from_secs(2)),
    )?)
}
pub struct OwnedChild(pub std::process::Child);
impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
pub enum Source {
    Silent {
        channels: usize,
    },
    Tone {
        position: u64,
        frequency: f32,
        channels: usize,
    },
    Buffered {
        _stream: Option<NativeStream>,
        _process: Option<OwnedChild>,
        ring: Consumer<[f32; 2]>,
        pacing: Box<Capture>,
        channels: usize,
        counters: Arc<IoCounters>,
        started: bool,
    },
}
impl Source {
    pub fn open(spec: &str, channels: usize, counters: Arc<IoCounters>) -> Result<Self> {
        if spec == "none" {
            return Ok(Self::Silent { channels });
        }
        if spec == "tone" {
            return Ok(Self::Tone {
                position: 0,
                frequency: if channels == 1 { 660.0 } else { 440.0 },
                channels,
            });
        }
        let (mut producer, ring) = RingBuffer::new(pacing::CAPACITY);
        let pacing = Box::new(Capture::new(channels)?);
        #[cfg(all(target_os = "linux", feature = "native-devices"))]
        if let Some(target) = spec.strip_prefix("pulse-source:") {
            if channels != 1
                || target.is_empty()
                || target.starts_with("yalis_")
                || target.starts_with('@')
                || target.ends_with(".monitor")
            {
                return Err(invalid("Invalid Host microphone source"));
            }
            pulse::record(target, producer, counters.clone())?;
            return Ok(Self::Buffered {
                _stream: None,
                _process: None,
                ring,
                pacing,
                channels,
                counters,
                started: false,
            });
        }
        let mut process = None;
        let stream =
            if spec == "stdin" || spec == "stdin-owned" || spec.starts_with("pulse-monitor:") {
                let mut input: Box<dyn Read + Send> =
                    if let Some(sink) = spec.strip_prefix("pulse-monitor:") {
                        counters.endpoint_us.store(20_000, Ordering::Relaxed);
                        let mut child = monitor_command(&format!("{sink}.monitor"))
                            .stdout(std::process::Stdio::piped())
                            .stderr(std::process::Stdio::null())
                            .spawn()?;
                        let out = child
                            .stdout
                            .take()
                            .ok_or_else(|| invalid("Missing capture pipe"))?;
                        process = Some(OwnedChild(child));
                        Box::new(out)
                    } else {
                        Box::new(std::io::stdin())
                    };
                let errors = counters.clone();
                let monitored = process.is_some() || spec == "stdin-owned";
                std::thread::spawn(move || {
                    let mut bytes = vec![0; FRAME * channels * 2];
                    loop {
                        if input.read_exact(&mut bytes).is_err() {
                            if monitored {
                                errors.device_errors.fetch_add(1, Ordering::Relaxed);
                            }
                            break;
                        }
                        for samples in bytes.chunks_exact(channels * 2) {
                            let left =
                                i16::from_le_bytes([samples[0], samples[1]]) as f32 / 32768.0;
                            let right = if channels == 2 {
                                i16::from_le_bytes([samples[2], samples[3]]) as f32 / 32768.0
                            } else {
                                0.0
                            };
                            if producer.push([left, right]).is_err() {
                                errors
                                    .dropped_samples
                                    .fetch_add(channels as u64, Ordering::Relaxed);
                            }
                        }
                    }
                });
                None
            } else {
                #[cfg(not(feature = "native-devices"))]
                {
                    return Err(invalid("Native audio adapter unavailable on this platform"));
                }
                #[cfg(feature = "native-devices")]
                {
                    let (kind, index) = spec.split_once(':').ok_or_else(|| {
                        invalid("Source must be tone, stdin, mic:N or loopback:N")
                    })?;
                    if kind != "mic" && kind != "loopback" {
                        return Err(invalid("Unknown source"));
                    }
                    if kind == "loopback" && !cfg!(windows) {
                        return Err(invalid(
                            "Use a selected Pulse sink monitor through stdin on Linux",
                        ));
                    }
                    let device = device(index, kind == "loopback")?;
                    let config = config(&device, kind == "loopback")?;
                    let stream = match config.sample_format() {
                        cpal::SampleFormat::F32 => capture::<f32>(
                            &device,
                            config.into(),
                            channels,
                            producer,
                            counters.clone(),
                        )?,
                        cpal::SampleFormat::I16 => capture::<i16>(
                            &device,
                            config.into(),
                            channels,
                            producer,
                            counters.clone(),
                        )?,
                        cpal::SampleFormat::U16 => capture::<u16>(
                            &device,
                            config.into(),
                            channels,
                            producer,
                            counters.clone(),
                        )?,
                        _ => return Err(invalid("Unsupported native sample format")),
                    };
                    stream.play()?;
                    Some(stream)
                }
            };
        Ok(Self::Buffered {
            _stream: stream,
            _process: process,
            ring,
            pacing,
            channels,
            counters,
            started: false,
        })
    }
    /// Discard only device-initialization material before the media clock starts.
    pub fn begin_media(&mut self) {
        if let Self::Buffered {
            ring,
            channels,
            counters,
            pacing,
            ..
        } = self
        {
            let count = ring.slots();
            for _ in 0..count {
                let _ = ring.pop();
            }
            counters.startup_discarded_samples.fetch_add(
                (count * *channels) as u64 + counters.dropped_samples.swap(0, Ordering::Relaxed),
                Ordering::Relaxed,
            );
            pacing.reset();
        }
    }
    pub fn frame(&mut self) -> Result<Vec<f32>> {
        match self {
            Self::Silent { channels } => Ok(vec![0.0; FRAME * *channels]),
            Self::Tone {
                position,
                frequency,
                channels,
            } => {
                let mut frame = Vec::with_capacity(FRAME * *channels);
                for _ in 0..FRAME {
                    let value =
                        (*position as f32 * std::f32::consts::TAU * *frequency / RATE as f32).sin()
                            * 0.02;
                    *position += 1;
                    for _ in 0..*channels {
                        frame.push(value);
                    }
                }
                Ok(frame)
            }
            Self::Buffered {
                ring,
                pacing,
                channels,
                counters,
                started,
                ..
            } => {
                let queued = ring.slots();
                if queued > FRAME * 8 {
                    let discard = queued - pacing::CUSHION;
                    for _ in 0..discard {
                        let _ = ring.pop();
                    }
                    counters
                        .dropped_samples
                        .fetch_add((discard * *channels) as u64, Ordering::Relaxed);
                    counters.reprimes.fetch_add(1, Ordering::Relaxed);
                    pacing.reset();
                }
                let running = pacing.running();
                let frame = pacing.read(ring)?;
                counters
                    .queued_frames
                    .store(ring.slots() as u64, Ordering::Relaxed);
                counters
                    .correction_ppm
                    .store(pacing.ppm(), Ordering::Relaxed);
                if let Some(frame) = frame {
                    *started = true;
                    return Ok(frame);
                }
                let count = if *started {
                    counters.underrun_events.fetch_add(1, Ordering::Relaxed);
                    if running {
                        counters.reprimes.fetch_add(1, Ordering::Relaxed);
                    }
                    &counters.underrun_samples
                } else {
                    &counters.startup_silence_samples
                };
                count.fetch_add((FRAME * *channels) as u64, Ordering::Relaxed);
                Ok(vec![0.0; FRAME * *channels])
            }
        }
    }
}
/// PCM timestamp is captured before the writer queue/OS pipe can delay it.
pub struct PcmPacket {
    samples: Vec<f32>,
    created_ns: u64,
}
#[cfg(target_os = "android")]
fn pcm_time_ns() -> u64 {
    let time = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64
}
#[cfg(not(target_os = "android"))]
fn pcm_time_ns() -> u64 {
    0
}
fn pcm_bytes(packet: PcmPacket, timed: bool) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(packet.samples.len() * 2 + if timed { 12 } else { 0 });
    if timed {
        bytes.extend_from_slice(&0x59504d31_u32.to_be_bytes());
        bytes.extend_from_slice(&packet.created_ns.to_be_bytes());
    }
    bytes.extend(
        packet
            .samples
            .into_iter()
            .flat_map(|v| ((v.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes()),
    );
    bytes
}
pub enum Sink {
    Stats,
    Pcm {
        sender: mpsc::SyncSender<PcmPacket>,
    },
    #[cfg(feature = "native-devices")]
    Native {
        _stream: cpal::Stream,
        ring: Producer<[f32; 2]>,
        source_channels: usize,
        native_channels: usize,
        pacing: Box<Playback>,
        reprimes: u64,
    },
}
impl Sink {
    pub fn open(spec: &str, channels: usize, counters: Arc<IoCounters>) -> Result<Self> {
        #[cfg(not(feature = "native-devices"))]
        let _ = channels;
        if spec == "stats" {
            return Ok(Self::Stats);
        }
        let timed = spec == "stdout-timed";
        if timed && (!cfg!(target_os = "android") || channels != 1) {
            return Err(invalid("Timed PCM requires Android mono output"));
        }
        #[cfg(all(target_os = "linux", feature = "native-devices"))]
        if let Some(target) = spec.strip_prefix("pulse-playback:") {
            if channels != 1 && channels != 2 {
                return Err(invalid("Expected mono microphone or stereo output"));
            }
            return Ok(Self::Pcm {
                sender: pulse::start(target, channels as u8, counters)?,
            });
        }
        if spec == "stdout" || timed {
            let mut output = std::io::stdout();
            let errors = counters.clone();
            let (tx, rx) = mpsc::sync_channel::<PcmPacket>(4);
            std::thread::spawn(move || {
                while let Ok(frame) = rx.recv() {
                    errors
                        .queued_frames
                        .fetch_sub(FRAME as u64, Ordering::Relaxed);
                    let bytes = pcm_bytes(frame, timed);
                    if output.write_all(&bytes).is_err() {
                        errors.device_errors.fetch_add(1, Ordering::Relaxed);
                        break;
                    }
                }
            });
            return Ok(Self::Pcm { sender: tx });
        }
        #[cfg(not(feature = "native-devices"))]
        {
            Err(invalid("Native audio adapter unavailable on this platform"))
        }
        #[cfg(feature = "native-devices")]
        {
            let selector = spec
                .strip_prefix("device:")
                .ok_or_else(|| invalid("Sink must be stats, stdout or device:N"))?;
            let device = device(selector, true)?;
            let config = config(&device, true)?;
            let native_channels = config.channels() as usize;
            let pacing = Box::new(Playback::new(native_channels)?);
            let (ring, consumer) = RingBuffer::new(pacing::CAPACITY);
            let stream = match config.sample_format() {
                cpal::SampleFormat::F32 => {
                    output::<f32>(&device, config.into(), consumer, counters.clone())?
                }
                cpal::SampleFormat::I16 => {
                    output::<i16>(&device, config.into(), consumer, counters.clone())?
                }
                cpal::SampleFormat::U16 => {
                    output::<u16>(&device, config.into(), consumer, counters.clone())?
                }
                _ => return Err(invalid("Unsupported native sample format")),
            };
            stream.play()?;
            Ok(Self::Native {
                _stream: stream,
                ring,
                source_channels: channels,
                native_channels,
                pacing,
                reprimes: 0,
            })
        }
    }
    pub fn frame(&mut self, frame: Vec<f32>, counters: &IoCounters) -> Result<()> {
        match self {
            Self::Stats => {}
            Self::Pcm { sender: tx } => {
                counters
                    .queued_frames
                    .fetch_add(FRAME as u64, Ordering::Relaxed);
                if tx
                    .try_send(PcmPacket {
                        samples: frame,
                        created_ns: pcm_time_ns(),
                    })
                    .is_err()
                {
                    counters
                        .queued_frames
                        .fetch_sub(FRAME as u64, Ordering::Relaxed);
                    counters
                        .dropped_samples
                        .fetch_add(FRAME as u64, Ordering::Relaxed);
                }
            }
            #[cfg(feature = "native-devices")]
            Self::Native {
                ring,
                source_channels,
                native_channels,
                pacing,
                reprimes,
                ..
            } => {
                let epoch = counters.reprimes.load(Ordering::Relaxed);
                if epoch != *reprimes {
                    pacing.reset();
                    *reprimes = epoch;
                }
                let dropped = pacing.write(
                    &frame,
                    *source_channels,
                    *native_channels,
                    ring,
                    counters.running.load(Ordering::Relaxed),
                )?;
                counters
                    .dropped_samples
                    .fetch_add(dropped as u64, Ordering::Relaxed);
                counters
                    .correction_ppm
                    .store(pacing.ppm(), Ordering::Relaxed);
                counters.queued_frames.store(
                    (ring.buffer().capacity() - ring.slots()) as u64,
                    Ordering::Relaxed,
                );
            }
        }
        Ok(())
    }
}

#[cfg(all(test, feature = "native-devices"))]
mod tests {
    use super::*;
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "Creates/removes an owned null sink and feeds silence only; never captures a microphone"]
    fn native_pulse_target_removal_never_falls_back_to_speakers() {
        use std::process::Command;
        fn pulse(args: &[&str]) -> String {
            let result = Command::new("pactl").args(args).output().unwrap();
            assert!(result.status.success(), "Pulse control failed");
            String::from_utf8(result.stdout).unwrap().trim().into()
        }
        struct Module(String);
        impl Drop for Module {
            fn drop(&mut self) {
                let _ = Command::new("pactl")
                    .args(["unload-module", &self.0])
                    .output();
            }
        }
        let defaults = (pulse(&["get-default-sink"]), pulse(&["get-default-source"]));
        let target = format!("yalis_route_proof_{}", std::process::id());
        let module = Module(pulse(&[
            "load-module",
            "module-null-sink",
            &format!("sink_name={target}"),
            "sink_properties='priority.session=0'",
        ]));
        let sinks: serde_json::Value =
            serde_json::from_str(&pulse(&["--format=json", "list", "sinks"])).unwrap();
        let index = sinks
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["name"] == target)
            .unwrap()["index"]
            .as_u64()
            .unwrap();
        let counters = Arc::new(IoCounters::default());
        let mut sink =
            Sink::open(&format!("pulse-playback:{target}"), 1, counters.clone()).unwrap();
        sink.frame(vec![0.0; FRAME], &counters).unwrap();
        let pid = std::process::id().to_string();
        let stream = || {
            let streams: serde_json::Value =
                serde_json::from_str(&pulse(&["--format=json", "list", "sink-inputs"])).unwrap();
            streams
                .as_array()
                .unwrap()
                .iter()
                .find(|s| s["properties"]["application.process.id"].as_str() == Some(pid.as_str()))
                .cloned()
        };
        let until = Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(s) = stream() {
                assert_eq!(s["sink"].as_u64(), Some(index));
                break;
            }
            assert!(Instant::now() < until, "Owned silence stream did not link");
            std::thread::sleep(Duration::from_millis(25));
        }
        // Exercise the actual writer long enough to exhaust its initial credit.
        for _ in 0..30 {
            sink.frame(vec![0.0; FRAME], &counters).unwrap();
            std::thread::sleep(Duration::from_millis(FRAME_MS));
        }
        assert_eq!(counters.device_errors.load(Ordering::Relaxed), 0);
        assert_eq!(counters.dropped_samples.load(Ordering::Relaxed), 0);
        drop(module); // Reproduce the target-loss path that caused the feedback.
        let until = Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(s) = stream() {
                // Pulse reports PA_INVALID_INDEX during asynchronous unlink,
                // before retiring the stream. An unlinked feed is safe.
                assert!(
                    matches!(s["sink"].as_u64(), Some(value) if value == index || value == u64::from(u32::MAX)),
                    "Mic feed fell back to another output"
                );
            }
            if counters.device_errors.load(Ordering::Relaxed) > 0 {
                break;
            }
            assert!(
                Instant::now() < until,
                "Target loss did not retire the feed"
            );
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(Sink::open(&format!("pulse-playback:{target}"), 1, counters.clone()).is_err());
        assert_eq!(
            (pulse(&["get-default-sink"]), pulse(&["get-default-source"])),
            defaults
        );
    }
    #[test]
    fn recoverable_device_notifications_do_not_end_a_stream() {
        let counters = IoCounters::default();
        for kind in [
            cpal::ErrorKind::Xrun,
            cpal::ErrorKind::RealtimeDenied,
            cpal::ErrorKind::DeviceChanged,
        ] {
            device_event(&counters, cpal::Error::new(kind));
        }
        assert_eq!(counters.device_errors.load(Ordering::Relaxed), 0);
        assert_eq!(counters.device_warnings.load(Ordering::Relaxed), 3);
        device_event(&counters, cpal::Error::new(cpal::ErrorKind::DeviceBusy));
        assert_eq!(counters.device_errors.load(Ordering::Relaxed), 1);
        assert_eq!(
            error_kind(counters.device_error_kind.load(Ordering::Relaxed)),
            "device-busy"
        );
    }

    #[test]
    fn native_playback_tracks_skewed_callbacks_without_dropouts() {
        for skew in [-800.0, 800.0] {
            let (mut producer, mut consumer) = RingBuffer::new(pacing::CAPACITY);
            let mut pacing = Playback::new(2).unwrap();
            let start = Instant::now();
            let mut render = RenderState::new(start);
            let counters = IoCounters::default();
            let frame = [0.02, -0.02].repeat(FRAME);
            let mut next = 0;
            let mut consumed = 0;
            for step in 0..960_000_u64 {
                let us = step * 125;
                if us % 15_625 == 0 {
                    let slot = us / 10_000;
                    for _ in next..=slot {
                        let dropped = pacing
                            .write(
                                &frame,
                                2,
                                2,
                                &mut producer,
                                counters.running.load(Ordering::Relaxed),
                            )
                            .unwrap();
                        assert_eq!(dropped, 0);
                    }
                    next = slot + 1;
                }
                if us % 4_000 == 0 {
                    let total = (us as f64 * 0.048 * (1.0 + skew / 1_000_000.0)) as usize;
                    let mut data = vec![0.0; (total - consumed) * 2];
                    consumed = total;
                    render.fill(
                        &mut data,
                        2,
                        &mut consumer,
                        &counters,
                        start + Duration::from_micros(us),
                    );
                    assert!(data.iter().all(|v: &f32| v.is_finite()));
                    assert!(data.chunks_exact(2).all(|p| (p[0] + p[1]).abs() < 0.00001));
                }
            }
            assert!(render.started);
            assert_eq!(
                counters.underrun_samples.load(Ordering::Relaxed),
                0,
                "skew {skew}"
            );
            assert_eq!(counters.reprimes.load(Ordering::Relaxed), 0);
            assert!((pacing.ppm() as f64 - skew).abs() < 300.0);
        }
    }

    #[test]
    fn callback_stall_flushes_stale_audio_then_rebuffers() {
        let (mut producer, mut consumer) = RingBuffer::new(pacing::CAPACITY);
        let start = Instant::now();
        let mut render = RenderState::new(start);
        let counters = IoCounters::default();
        for _ in 0..pacing::CUSHION {
            producer.push([0.5, -0.5]).unwrap();
        }
        let mut data = [0.0_f32; 128];
        render.fill(&mut data, 2, &mut consumer, &counters, start);
        assert_eq!(data[0], 0.5);
        render.fill(
            &mut data,
            2,
            &mut consumer,
            &counters,
            start + Duration::from_millis(250),
        );
        assert!(data.iter().all(|&v| v == 0.0));
        assert_eq!(consumer.slots(), 0);
        assert_eq!(counters.callback_stalls.load(Ordering::Relaxed), 1);
        for _ in 0..pacing::CUSHION {
            producer.push([0.1, -0.1]).unwrap();
        }
        render.fill(
            &mut data,
            2,
            &mut consumer,
            &counters,
            start + Duration::from_millis(254),
        );
        assert_eq!(data[0], 0.1);
        assert!(counters.running.load(Ordering::Relaxed));
    }
}

#[cfg(test)]
mod pcm_pipe_tests {
    use super::*;
    #[test]
    fn timed_pcm_retains_enqueue_time_and_raw_format_stays_compatible() {
        let raw = pcm_bytes(
            PcmPacket {
                samples: vec![-1.0, 0.0, 1.0],
                created_ns: 12345,
            },
            false,
        );
        let framed = pcm_bytes(
            PcmPacket {
                samples: vec![-1.0, 0.0, 1.0],
                created_ns: 12345,
            },
            true,
        );
        assert_eq!(raw, [1, 128, 0, 0, 255, 127]);
        assert_eq!(&framed[..4], &0x59504d31_u32.to_be_bytes());
        assert_eq!(&framed[4..12], &12345_u64.to_be_bytes());
        assert_eq!(&framed[12..], raw.as_slice());
    }
}
