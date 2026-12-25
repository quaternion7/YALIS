use rustix::{
    event::{PollFd, PollFlags, poll},
    fs::{FileType, OFlags, fcntl_getfl, fcntl_setfl, fstat},
    time::{ClockId, Timespec, clock_gettime},
};
use std::{
    fs::File,
    io::{self, Read, Write},
    os::fd::AsFd,
};
use yalis_core::Epoch;
use yalis_linux_input::{DeviceKind, LinuxBackend, NativeEvent, NativeSink, UinputSink};
use yalis_runtime::{ClientWorker, WORKER_MODEL_CAPABILITY, WorkerInbox, worker_frame};
use yalis_wire::{Frame, MAX_FRAME, REQUIRED_CAPABILITIES};

enum Sink {
    Native(UinputSink),
    Model { frames: u64, downs: u64, ups: u64 },
}
impl NativeSink for Sink {
    fn emit(&mut self, device: DeviceKind, events: &[NativeEvent]) -> io::Result<()> {
        match self {
            Self::Native(sink) => sink.emit(device, events),
            Self::Model { frames, downs, ups } => {
                *frames += 1;
                for event in events {
                    if event.kind == 1 && event.value == 1 {
                        *downs += 1;
                    }
                    if event.kind == 1 && event.value == 0 {
                        *ups += 1;
                    }
                }
                Ok(())
            }
        }
    }
    fn retire(&mut self) {
        if let Self::Native(sink) = self {
            sink.retire();
        }
    }
}

fn millis() -> u64 {
    // BOOTTIME includes suspend, so a resumed worker checks expiry before data.
    let time = clock_gettime(ClockId::Boottime);
    (time.tv_sec as u64).saturating_mul(1000) + time.tv_nsec as u64 / 1_000_000
}

fn nonblocking(fd: impl AsFd) -> io::Result<()> {
    if !matches!(
        FileType::from_raw_mode(fstat(&fd)?.st_mode),
        FileType::Fifo | FileType::Socket
    ) {
        return Err(io::Error::other(
            "Input worker requires private inherited pipes or sockets",
        ));
    }
    let flags = fcntl_getfl(&fd)?;
    fcntl_setfl(fd, flags | OFlags::NONBLOCK)?;
    Ok(())
}

fn enqueue(output: &mut Vec<u8>, frames: Vec<Frame>) -> io::Result<()> {
    for frame in frames {
        let encoded = worker_frame(&frame)?;
        if output.len() + encoded.len() > MAX_FRAME * 2 {
            return Err(io::Error::other("Worker output backpressure limit"));
        }
        output.extend_from_slice(&encoded);
    }
    Ok(())
}

use yalis_linux_input::modifier_mask;

pub fn run(model: bool) -> io::Result<()> {
    // Raw duplicated descriptors: std::io::Stdout's line buffer can withhold a
    // binary probe indefinitely, even after Write reports success.
    let mut input = File::from(rustix::io::dup(io::stdin())?);
    let mut output = File::from(rustix::io::dup(io::stdout())?);
    nonblocking(&input)?;
    nonblocking(&output)?;
    let mut inbox = WorkerInbox::default();
    let mut pending = Vec::new();
    let mut actor: Option<ClientWorker<LinuxBackend<Sink>>> = None;
    let mut hello_epoch = None;
    let report_modifiers =
        !model && std::env::var_os(yalis_runtime::WORKER_MODIFIERS_ENV).is_some();
    let mut last_modifiers = 0;
    let started = millis();
    let result = (|| {
        loop {
            let now = millis().saturating_sub(started);
            if let Some(actor) = &mut actor {
                enqueue(&mut pending, actor.tick(now))?;
            } else if now >= 5000 {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Worker hello timeout",
                ));
            }
            let mut bytes = [0u8; 4096];
            match input.read(&mut bytes) {
                Ok(0) => {
                    return if inbox.is_empty() {
                        Ok(())
                    } else {
                        Err(io::Error::other("Truncated worker frame"))
                    };
                }
                Ok(count) => {
                    for frame in inbox.push(&bytes[..count])? {
                        let now = millis().saturating_sub(started);
                        if let Frame::Probe { epoch, id } = &frame
                            && epoch.route == 0
                            && Some(*epoch) == hello_epoch
                        {
                            // Private supervisor challenge, not a network lease.
                            // Echo only from this live input loop, never a cached
                            // healthy flag in the service/network process.
                            enqueue(
                                &mut pending,
                                vec![Frame::Probe {
                                    epoch: *epoch,
                                    id: *id,
                                }],
                            )?;
                            continue;
                        }
                        if let Some(actor) = &mut actor {
                            enqueue(&mut pending, actor.receive(frame, now))?;
                        } else if let Frame::Hello {
                            epoch: Epoch { session, route: 0 },
                            capabilities,
                        } = frame
                        {
                            if capabilities & REQUIRED_CAPABILITIES != REQUIRED_CAPABILITIES {
                                return Err(io::Error::other("Incompatible worker hello"));
                            }
                            let sink = if model {
                                Sink::Model {
                                    frames: 0,
                                    downs: 0,
                                    ups: 0,
                                }
                            } else {
                                Sink::Native(UinputSink::create()?)
                            };
                            actor = Some(
                                ClientWorker::new(session, LinuxBackend::new(sink))
                                    .map_err(io::Error::other)?,
                            );
                            let epoch = Epoch { session, route: 0 };
                            hello_epoch = Some(epoch);
                            enqueue(
                                &mut pending,
                                vec![Frame::Hello {
                                    epoch,
                                    capabilities: REQUIRED_CAPABILITIES
                                        | if model { WORKER_MODEL_CAPABILITY } else { 0 },
                                }],
                            )?;
                        } else {
                            return Err(io::Error::other("Expected worker hello before input"));
                        }
                    }
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
                Err(error) => return Err(error),
            }
            if report_modifiers && let Some(worker) = &actor {
                let mask = modifier_mask(worker.backend().held());
                if mask != last_modifiers && pending.len() + 5 <= MAX_FRAME * 2 {
                    pending.extend_from_slice(
                        &(yalis_runtime::MODIFIER_PACKET_LEN as u32).to_be_bytes(),
                    );
                    pending.push(mask);
                    last_modifiers = mask;
                }
            }
            if !pending.is_empty() {
                match output.write(&pending) {
                    Ok(0) => {
                        return Err(io::Error::new(
                            io::ErrorKind::WriteZero,
                            "Worker output closed",
                        ));
                    }
                    Ok(count) => {
                        pending.drain(..count);
                    }
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                        ) => {}
                    Err(error) => return Err(error),
                }
            }
            let mut polls = [
                PollFd::new(&input, PollFlags::IN),
                PollFd::new(
                    &output,
                    if pending.is_empty() {
                        PollFlags::empty()
                    } else {
                        PollFlags::OUT
                    },
                ),
            ];
            match poll(
                &mut polls,
                Some(&Timespec {
                    tv_sec: 0,
                    tv_nsec: 5_000_000,
                }),
            ) {
                Ok(_) => (),
                Err(error) if error == rustix::io::Errno::INTR => (),
                Err(error) => return Err(error.into()),
            }
        }
    })();
    if let Some(actor) = &mut actor {
        actor.disconnect();
        let backend = actor.backend();
        if let Sink::Model { frames, downs, ups } = backend.sink() {
            eprintln!(
                r#"{{"model_only":true,"frames":{frames},"downs":{downs},"ups":{ups},"held_after_cleanup":{}}}"#,
                backend.held().len()
            );
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use yalis_core::Input;

    #[test]
    fn only_applied_hid_modifiers_count_and_both_sides_hold_the_same_bit() {
        let mut held = yalis_core::Held::from([(Input::key(4), 1), (Input::Button(1), 2)]);
        for offset in 0..4 {
            let left = Input::key(0xe0 + offset);
            let right = Input::key(0xe4 + offset);
            held.insert(left, 3);
            held.insert(right, 4);
            assert_eq!(modifier_mask(&held), 1 << offset);
            held.remove(&left);
            assert_eq!(modifier_mask(&held), 1 << offset);
            held.remove(&right);
            assert_eq!(modifier_mask(&held), 0);
        }
    }
}
