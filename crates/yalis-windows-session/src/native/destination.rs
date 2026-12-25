use super::{SessionProcess, active_session, uptime_ms};
use crate::{GuardedSink, ProcessLink};
use std::{
    cell::Cell,
    io::{self, Read, Write},
    rc::Rc,
    sync::mpsc,
    thread,
    time::Duration,
};
use yalis_core::{Change, Epoch};
use yalis_runtime::{ClientWorker, worker_frame};
use yalis_service::{RepeatSettings, WorkerMode, validate_session_hello};
use yalis_windows_input::{
    MonotonicClock, NativeEvent, NativeSink, Win32Sink, WindowsBackend, destination_repeat,
};
use yalis_wire::{Frame, MAX_FRAME, REQUIRED_CAPABILITIES, decode};
struct Broker {
    sink: GuardedSink<ProcessLink, Win32Sink>,
    sas: Rc<Cell<bool>>,
}
impl NativeSink for Broker {
    fn emit(&mut self, events: &[NativeEvent]) -> io::Result<()> {
        let mut pending = Vec::new();
        for event in events {
            if matches!(event, NativeEvent::SecureAttention) {
                if !pending.is_empty() {
                    self.sink.emit(&pending)?;
                    pending.clear();
                }
                self.sas.set(true);
            } else {
                pending.push(*event);
            }
        }
        if !pending.is_empty() {
            self.sink.emit(&pending)?;
        }
        Ok(())
    }
    fn poll(&mut self) -> io::Result<()> {
        self.sink.poll()
    }
}
type Actor = ClientWorker<WindowsBackend<Broker>>;
pub(super) struct NativeDestination {
    actor: Option<Actor>,
    epoch: Option<Epoch>,
    repeat: RepeatSettings,
    sas: Rc<Cell<bool>>,
}
impl NativeDestination {
    pub fn new(repeat: RepeatSettings) -> io::Result<Self> {
        repeat.validate()?;
        super::validate_input_desktop()?;
        Ok(Self {
            actor: None,
            epoch: None,
            repeat,
            sas: Rc::new(Cell::new(false)),
        })
    }
    pub fn retire(&mut self) -> io::Result<()> {
        if let Some(actor) = self.actor.as_mut() {
            actor.backend_mut().sink_mut().sink.shutdown()?;
        }
        self.actor.take();
        self.epoch = None;
        self.sas.set(false);
        Ok(())
    }
    pub fn cycle(&mut self, frames: Vec<Frame>) -> io::Result<Vec<Frame>> {
        let mut output = Vec::new();
        for frame in frames {
            if let Some(actor) = &mut self.actor {
                if let Frame::Probe { epoch, .. } = &frame {
                    if Some(*epoch) == self.epoch {
                        output.push(frame);
                        continue;
                    }
                }
                if matches!(&frame, Frame::Prepare(_))
                    || matches!(&frame,Frame::Records{records,..}if records.iter().any(|r|matches!(r.change,Change::Down{..})))
                {
                    actor
                        .backend_mut()
                        .set_timing(destination_repeat(self.repeat)?);
                }
                output.extend(actor.receive(frame, uptime_ms()));
            } else {
                let Frame::Hello { epoch, .. } = &frame else {
                    return Err(io::Error::other("Destination requires private Hello"));
                };
                validate_session_hello(&frame, *epoch, WorkerMode::Native)
                    .map_err(io::Error::other)?;
                let timing = destination_repeat(self.repeat)?;
                let (link, hello) = ProcessLink::spawn(&std::env::current_exe()?, false)?;
                let backend = WindowsBackend::new(
                    Broker {
                        sink: GuardedSink::new(link, Win32Sink, hello)?,
                        sas: self.sas.clone(),
                    },
                    MonotonicClock::default(),
                    timing,
                );
                self.actor =
                    Some(ClientWorker::new(epoch.session, backend).map_err(io::Error::other)?);
                self.epoch = Some(*epoch);
                output.push(Frame::Hello {
                    epoch: *epoch,
                    capabilities: REQUIRED_CAPABILITIES,
                });
            }
        }
        if let Some(actor) = &mut self.actor {
            output.extend(actor.poll_backend(uptime_ms()));
        }
        if output.len() > 64 {
            return Err(io::Error::other("Destination output limit"));
        }
        Ok(output)
    }
    pub fn take_sas(&self) -> bool {
        self.sas.replace(false)
    }
}
impl Drop for NativeDestination {
    fn drop(&mut self) {
        if let Some(actor) = &mut self.actor {
            actor.disconnect();
        }
    }
}
fn read_frame(input: &mut impl Read) -> io::Result<Frame> {
    let mut size = [0; 4];
    input.read_exact(&mut size)?;
    let size = u32::from_be_bytes(size) as usize;
    if size == 0 || size > MAX_FRAME {
        return Err(io::Error::other("Destination frame limit"));
    }
    let mut bytes = vec![0; size];
    input.read_exact(&mut bytes)?;
    decode(&bytes).map_err(io::Error::other)
}
/// Private Session-0 adapter supervised by ClientSession. Its input owner and
/// guardian run independently in the verified active desktop/session.
pub fn run_proxy() -> io::Result<()> {
    super::validate_private_stdio()?;
    let executable = std::env::current_exe()?;
    let session = active_session().ok_or_else(|| io::Error::other("No active console session"))?;
    let mut child = SessionProcess::spawn(&executable, session, "Default")?;
    if child.desktop != "Default" {
        let desktop = child.desktop.clone();
        child.stop()?;
        child = SessionProcess::spawn(&executable, session, &desktop)?;
    }
    // Settings come from the fixed, service-owned package, never stdin/peer.
    let directory = yalis_service::windows_state::protected_directory(&executable)?;
    let config =
        yalis_service::PilotConfig::load_application(&directory).map_err(io::Error::other)?;
    child.configure_client(config.settings.repeat)?;
    let (send, receive) = mpsc::sync_channel(64);
    thread::spawn(move || {
        let mut input = io::stdin();
        loop {
            let result = read_frame(&mut input);
            let ended = result.is_err();
            if send.send(result).is_err() || ended {
                break;
            }
        }
    });
    let (writer, output) = mpsc::sync_channel::<Vec<Frame>>(8);
    thread::spawn(move || {
        let mut output_file = io::stdout();
        while let Ok(frames) = output.recv() {
            for frame in frames {
                if worker_frame(&frame)
                    .and_then(|b| output_file.write_all(&b))
                    .and_then(|_| output_file.flush())
                    .is_err()
                {
                    return;
                }
            }
        }
    });
    let result = (|| {
        loop {
            let mut frames = Vec::new();
            for _ in 0..64 {
                match receive.try_recv() {
                    Ok(Ok(frame)) => frames.push(frame),
                    Ok(Err(error)) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
                    Ok(Err(error)) => return Err(error),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(_) => return Ok(()),
                }
            }
            let status = child.poll_client(frames)?;
            if status.desktop != child.desktop || active_session() != Some(session) {
                return Err(io::Error::other(
                    "Input desktop/session changed; destination revoked",
                ));
            }
            if status.request_secure_attention {
                child.send_sas()?;
            }
            let frames = status
                .destination
                .into_iter()
                .map(|b| decode(&b).map_err(io::Error::other))
                .collect::<io::Result<Vec<_>>>()?;
            if !frames.is_empty() {
                writer
                    .try_send(frames)
                    .map_err(|_| io::Error::other("Destination output blocked"))?;
            }
            thread::sleep(Duration::from_millis(2));
        }
    })();
    crate::diagnostics::with_cleanup(result, [("destination", child.stop())])
}
