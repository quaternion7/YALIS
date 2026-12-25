//! The host microphone must stop on target loss. pacat properties alone
//! cannot prevent a standalone PulseAudio server from moving a live stream.
use super::{IoCounters, PcmPacket, pcm_bytes};
use crate::{FRAME, FRAME_MS, RATE, Result, invalid};
use libpulse_binding::{
    context::{self, Context},
    def::BufferAttr,
    mainloop::standard::Mainloop,
    proplist::Proplist,
    sample::{Format, Spec},
    stream::{self, SeekMode, Stream},
};
use std::{
    sync::{Arc, atomic::Ordering, mpsc},
    thread,
    time::{Duration, Instant},
};

const START_TIMEOUT: Duration = Duration::from_secs(3);
const FRAME_BYTES: u32 = (FRAME * 2) as u32;

pub(super) fn start(
    target: &str,
    channels: u8,
    counters: Arc<IoCounters>,
) -> Result<mpsc::SyncSender<PcmPacket>> {
    if target.is_empty() || target.contains('\0') {
        return Err(invalid("Missing or invalid microphone sink"));
    }
    let target = target.to_owned();
    let (tx, rx) = mpsc::sync_channel(4);
    let (ready, opened) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("yalis-pulse-feed".into())
        .spawn(move || {
            let mut feed = match Feed::open(&target, channels, false) {
                Ok(feed) => feed,
                Err(error) => {
                    let _ = ready.send(Err(error));
                    return;
                }
            };
            counters
                .endpoint_us
                .store(2 * FRAME_MS * 1000, Ordering::Relaxed);
            if ready.send(Ok(())).is_ok() && feed.run(rx, &counters).is_err() {
                counters.device_error_kind.store(7, Ordering::Relaxed);
                counters.device_errors.fetch_add(1, Ordering::Relaxed);
            }
        })?;
    opened.recv_timeout(START_TIMEOUT + Duration::from_secs(1))??;
    Ok(tx)
}

// Keep all Pulse objects on the writer thread and release them in this order.
struct Feed {
    stream: Stream,
    context: Context,
    events: Mainloop,
}

fn dispatch(events: &mut Mainloop) -> Result<()> {
    if !events.iterate(false).is_success() {
        return Err(invalid("Microphone audio server stopped"));
    }
    Ok(())
}

fn wait_until(deadline: Instant) -> Result<()> {
    if Instant::now() >= deadline {
        return Err(invalid("Audio sink stopped responding"));
    }
    thread::sleep(Duration::from_millis(1));
    Ok(())
}

/// Pin capture to the named source. In particular, loss of a USB mic must
/// never redirect the stream to a different physical microphone.
pub(super) fn record(
    target: &str,
    mut samples: rtrb::Producer<[f32; 2]>,
    counters: Arc<IoCounters>,
) -> Result<()> {
    let (ready, opened) = mpsc::sync_channel(1);
    let target = target.to_owned();
    thread::Builder::new()
        .name("yalis-mic-input".into())
        .spawn(move || {
            let mut feed = match Feed::open(&target, 1, true) {
                Ok(feed) => feed,
                Err(error) => {
                    let _ = ready.send(Err(error));
                    return;
                }
            };
            counters
                .endpoint_us
                .store(2 * FRAME_MS * 1000, Ordering::Relaxed);
            if ready.send(Ok(())).is_err() {
                return;
            }
            while !samples.is_abandoned() {
                if feed.read(&mut samples, &counters).is_err() {
                    counters.device_errors.fetch_add(1, Ordering::Relaxed);
                    break;
                }
            }
        })?;
    opened.recv_timeout(START_TIMEOUT + Duration::from_secs(1))?
}

impl Feed {
    fn read(
        &mut self,
        samples: &mut rtrb::Producer<[f32; 2]>,
        counters: &IoCounters,
    ) -> Result<()> {
        self.pump()?;
        match self.stream.peek()? {
            stream::PeekResult::Empty => {
                thread::sleep(Duration::from_millis(1));
                return Ok(());
            }
            stream::PeekResult::Hole(_) => {}
            stream::PeekResult::Data(bytes) => {
                for s in bytes.chunks_exact(2) {
                    if samples
                        .push([i16::from_le_bytes([s[0], s[1]]) as f32 / 32768.0, 0.0])
                        .is_err()
                    {
                        counters.dropped_samples.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
        }
        self.stream.discard()?;
        Ok(())
    }

    fn open(target: &str, channels: u8, recording: bool) -> Result<Self> {
        let deadline = Instant::now() + START_TIMEOUT;
        let mut events = Mainloop::new().ok_or_else(|| invalid("No PulseAudio loop"))?;
        let mut context =
            Context::new(&events, "YALIS").ok_or_else(|| invalid("No PulseAudio context"))?;
        context.connect(None, context::FlagSet::NOAUTOSPAWN, None)?;
        loop {
            dispatch(&mut events)?;
            match context.get_state() {
                context::State::Ready => break,
                context::State::Failed | context::State::Terminated => {
                    return Err(invalid("PulseAudio connection failed"));
                }
                _ => wait_until(deadline)?,
            }
        }
        let spec = Spec {
            format: Format::S16le,
            channels,
            rate: RATE,
        };
        let mut props = Proplist::new().ok_or_else(|| invalid("No stream properties"))?;
        let (app, name) = if recording {
            ("dev.yalis.audio.mic-capture", "YALIS shared microphone")
        } else if channels == 1 {
            (
                "dev.yalis.audio.microphone-feed",
                "YALIS Host Microphone feed",
            )
        } else {
            ("dev.yalis.audio.client-output", "YALIS client audio")
        };
        for (key, value) in [
            ("application.id", app),
            ("module-stream-restore.id", app),
            ("node.dont-fallback", "true"),
            ("node.dont-reconnect", "true"),
            ("node.dont-move", "true"),
            ("state.restore-target", "false"),
        ] {
            props
                .set_str(key, value)
                .map_err(|_| invalid("Invalid microphone property"))?;
        }
        let mut stream = Stream::new_with_proplist(&mut context, name, &spec, None, &mut props)
            .ok_or_else(|| invalid("No PulseAudio stream"))?;
        let buffer = BufferAttr {
            maxlength: u32::MAX,
            tlength: FRAME_BYTES * 2 * u32::from(channels),
            prebuf: u32::MAX,
            minreq: u32::MAX,
            fragsize: if recording { FRAME_BYTES * 2 } else { u32::MAX },
        };
        if recording {
            stream.connect_record(
                Some(target),
                Some(&buffer),
                stream::FlagSet::DONT_MOVE | stream::FlagSet::ADJUST_LATENCY,
            )?;
        } else {
            stream.connect_playback(
                Some(target),
                Some(&buffer),
                stream::FlagSet::DONT_MOVE | stream::FlagSet::ADJUST_LATENCY,
                None,
                None,
            )?;
        }
        loop {
            dispatch(&mut events)?;
            match stream.get_state() {
                stream::State::Ready => break,
                stream::State::Failed | stream::State::Terminated => {
                    return Err(invalid("Audio sink unavailable"));
                }
                _ => wait_until(deadline)?,
            }
        }
        if stream.get_device_name().as_deref() != Some(target) {
            return Err(invalid("Audio sink mismatch"));
        }
        let mut feed = Self {
            stream,
            context,
            events,
        };
        if recording {
            return Ok(feed);
        }
        // A newly created null sink can still have a two-second idle period
        // queued. Prime it with silence before announcing media readiness.
        feed.write(
            &vec![0; 2 * FRAME_BYTES as usize * usize::from(channels)],
            deadline,
        )?;
        Ok(feed)
    }

    fn pump(&mut self) -> Result<()> {
        dispatch(&mut self.events)?;
        if self.stream.get_state() != stream::State::Ready
            || self.context.get_state() != context::State::Ready
        {
            return Err(invalid("Audio sink disconnected"));
        }
        Ok(())
    }

    fn run(&mut self, rx: mpsc::Receiver<PcmPacket>, counters: &IoCounters) -> Result<()> {
        loop {
            let packet = match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(packet) => packet,
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    self.pump()?;
                    continue;
                }
            };
            counters
                .queued_frames
                .fetch_sub(FRAME as u64, Ordering::Relaxed);
            let bytes = pcm_bytes(packet, false);
            self.write(&bytes, Instant::now() + Duration::from_secs(1))?;
        }
    }

    fn write(&mut self, mut pending: &[u8], deadline: Instant) -> Result<()> {
        // Pulse can grant less than one 10 ms packet, especially during
        // prebuffering. Waiting for a whole packet can stall it forever.
        while !pending.is_empty() {
            self.pump()?;
            let credit = self
                .stream
                .writable_size()
                .ok_or_else(|| invalid("No audio buffer"))?;
            let count = (credit & !1).min(pending.len());
            if count == 0 {
                wait_until(deadline)?;
                continue;
            }
            self.stream
                .write_copy(&pending[..count], 0, SeekMode::Relative)?;
            pending = &pending[count..];
        }
        self.pump()
    }
}

impl Drop for Feed {
    fn drop(&mut self) {
        let _ = self.stream.disconnect();
        self.context.disconnect();
    }
}
