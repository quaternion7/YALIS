use crate::{GUARD_PACKET_LIMIT, GuardLink, GuardReply, GuardRequest, Guardian};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    io::{self, Read, Write},
    path::Path,
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver, SyncSender},
    thread,
    time::{Duration, Instant},
};
use yalis_windows_input::NativeSink;

/// No requests have been sent during startup. A confirmed child exit therefore
/// also certifies that this failed startup owns no injected input.
#[derive(Debug)]
struct StartupFailure {
    cause: String,
    cleanup_confirmed: bool,
}
impl std::fmt::Display for StartupFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Guardian startup failed; {}; cleanup_confirmed={}",
            self.cause, self.cleanup_confirmed
        )
    }
}
impl std::error::Error for StartupFailure {}
fn startup_failure(cause: impl std::fmt::Display, cleanup: io::Result<()>) -> io::Error {
    io::Error::other(StartupFailure {
        cause: match &cleanup {
            Ok(()) => cause.to_string(),
            Err(e) => format!("{cause}; termination: {e}"),
        },
        cleanup_confirmed: cleanup.is_ok(),
    })
}
#[cfg(any(windows, test))]
pub(crate) fn startup_cleanup(error: &io::Error) -> Option<bool> {
    error
        .get_ref()?
        .downcast_ref::<StartupFailure>()
        .map(|e| e.cleanup_confirmed)
}

/// Local monotonic receipt evidence, never supplied by a peer or an IPC frame.
pub(crate) struct ReceivedReply {
    pub(crate) received_at: Instant,
    pub(crate) result: io::Result<GuardReply>,
}
impl ReceivedReply {
    pub(crate) fn new(result: io::Result<GuardReply>) -> Self {
        Self {
            received_at: Instant::now(),
            result,
        }
    }
    pub(crate) fn resolve(
        self,
        ready_deadline: Instant,
        observed_deadline: Instant,
    ) -> io::Result<(GuardReply, Instant)> {
        if self.received_at >= ready_deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!(
                    "Guardian reply arrived late; late_us={}",
                    self.received_at.duration_since(ready_deadline).as_micros()
                ),
            ));
        }
        if Instant::now() >= observed_deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Guardian consumer exceeded scheduling budget",
            ));
        }
        self.result.map(|reply| (reply, self.received_at))
    }
}

pub fn read_packet<T: DeserializeOwned>(reader: &mut impl Read) -> io::Result<T> {
    let mut size = [0; 4];
    reader.read_exact(&mut size)?;
    let size = u32::from_be_bytes(size) as usize;
    if size == 0 || size > GUARD_PACKET_LIMIT {
        return Err(io::Error::other("Private packet length limit"));
    }
    let mut bytes = vec![0; size];
    reader.read_exact(&mut bytes)?;
    serde_json::from_slice(&bytes).map_err(io::Error::other)
}
pub fn packet<T: Serialize>(value: &T) -> io::Result<Vec<u8>> {
    let bytes = serde_json::to_vec(value).map_err(io::Error::other)?;
    if bytes.is_empty() || bytes.len() > GUARD_PACKET_LIMIT {
        return Err(io::Error::other("Private packet length limit"));
    }
    let mut framed = Vec::with_capacity(bytes.len() + 4);
    framed.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    framed.extend(bytes);
    Ok(framed)
}

/// Uses only a fixed package-owned executable and private inherited pipes.
/// Blocking pipe reads/writes live on bounded background lanes; the input loop
/// has its own RPC deadline and can terminate the exact owned child on a stall.
pub struct ProcessLink {
    child: Child,
    writer: Option<SyncSender<Vec<u8>>>,
    reader: Receiver<ReceivedReply>,
    exchanges: u64,
    max_round_trip_us: u128,
    above_ten_ms: u64,
    idle_replies_after_active_budget: u64,
    max_reply_ready_us: u128,
    max_consumer_lag_us: u128,
    timely_replies_observed_after_rpc_deadline: u64,
    #[cfg(windows)]
    wake: crate::native::ReplyWake,
}
impl ProcessLink {
    pub fn spawn(executable: &Path, model: bool) -> io::Result<(Self, GuardReply)> {
        #[cfg(windows)]
        let wake = crate::native::ReplyWake::new().map_err(|e| startup_failure(e, Ok(())))?;
        let mut command = Command::new(executable);
        command
            .args([
                if model {
                    "--guard-model"
                } else {
                    "--guard-native"
                },
                "--inherited-stdio",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if let Some(receipt) = crate::cleanup::context() {
            command.args(["--cleanup-id", receipt.id()]);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000);
        }
        let mut child = command.spawn().map_err(|e| startup_failure(e, Ok(())))?;
        let mut input = child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("Missing guard input"))?;
        let mut output = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("Missing guard output"))?;
        let (writer, rx) = mpsc::sync_channel::<Vec<u8>>(1);
        thread::spawn(move || {
            while let Ok(bytes) = rx.recv() {
                if input.write_all(&bytes).is_err() {
                    break;
                }
            }
        });
        let (tx, reader) = mpsc::sync_channel(1);
        #[cfg(windows)]
        let notify = wake.clone();
        thread::spawn(move || {
            loop {
                let result = read_packet(&mut output);
                let ended = result.is_err();
                if tx.send(ReceivedReply::new(result)).is_err() {
                    break;
                }
                #[cfg(windows)]
                if notify.notify().is_err() {
                    break;
                }
                if ended {
                    break;
                }
            }
        });
        let mut link = Self {
            child,
            writer: Some(writer),
            reader,
            exchanges: 0,
            max_round_trip_us: 0,
            above_ten_ms: 0,
            idle_replies_after_active_budget: 0,
            max_reply_ready_us: 0,
            max_consumer_lag_us: 0,
            timely_replies_observed_after_rpc_deadline: 0,
            #[cfg(windows)]
            wake,
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        let result = link
            .receive_reply(deadline, deadline)
            .and_then(|(hello, _)| {
                if hello.model_only == model && hello.sequence == 0 && hello.challenge == 1 {
                    Ok(hello)
                } else {
                    Err(io::Error::other("Invalid guardian startup hello"))
                }
            });
        match result {
            Ok(hello) => Ok((link, hello)),
            Err(error) => {
                let cleanup = link.terminate(Duration::from_millis(crate::GUARD_REAP_MS));
                Err(startup_failure(error, cleanup))
            }
        }
    }
    pub fn id(&self) -> u32 {
        self.child.id()
    }
    fn receive_reply(
        &self,
        ready_deadline: Instant,
        observed_deadline: Instant,
    ) -> io::Result<(GuardReply, Instant)> {
        #[cfg(windows)]
        {
            self.wake
                .receive(&self.reader, ready_deadline, observed_deadline)
        }
        #[cfg(not(windows))]
        {
            let reply = self
                .reader
                .recv_timeout(ready_deadline.saturating_duration_since(Instant::now()))
                .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "Guardian RPC expired"))?;
            reply.resolve(ready_deadline, observed_deadline)
        }
    }
}
impl GuardLink for ProcessLink {
    fn exchange(&mut self, request: GuardRequest, timeout: Duration) -> io::Result<GuardReply> {
        let started = Instant::now();
        let ready_deadline = started + timeout;
        let observed_deadline =
            started + Duration::from_millis(yalis_windows_input::NATIVE_IO_BUDGET_MS);
        let event_count = request.events.len();
        self.writer
            .as_ref()
            .ok_or_else(|| io::Error::other("Guard pipe closed"))?
            .try_send(packet(&request)?)
            .map_err(|_| io::Error::other("Guard writer unavailable or full"))?;
        let result = self.receive_reply(ready_deadline, observed_deadline);
        let finished = Instant::now();
        let elapsed = finished.duration_since(started).as_micros();
        self.exchanges = self.exchanges.saturating_add(1);
        self.max_round_trip_us = self.max_round_trip_us.max(elapsed);
        self.above_ten_ms = self
            .above_ten_ms
            .saturating_add(u64::from(elapsed >= 10_000));
        if let Ok((_, received_at)) = &result {
            if timeout == Duration::from_millis(crate::GUARD_IDLE_RPC_MS)
                && *received_at >= started + Duration::from_millis(crate::GUARD_RPC_MS)
            {
                self.idle_replies_after_active_budget =
                    self.idle_replies_after_active_budget.saturating_add(1);
            }
            self.max_reply_ready_us = self
                .max_reply_ready_us
                .max(received_at.saturating_duration_since(started).as_micros());
            self.max_consumer_lag_us = self
                .max_consumer_lag_us
                .max(finished.saturating_duration_since(*received_at).as_micros());
            if finished >= ready_deadline {
                self.timely_replies_observed_after_rpc_deadline = self
                    .timely_replies_observed_after_rpc_deadline
                    .saturating_add(1);
            }
        }
        result.map(|(reply, _)| reply).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!(
                    "{error}; guardian_round_trip_us={}; budget_us={}; event_count={event_count}",
                    elapsed,
                    timeout.as_micros(),
                ),
            )
        })
    }
    fn terminate(&mut self, timeout: Duration) -> io::Result<()> {
        self.writer.take();
        if self.child.try_wait()?.is_some() {
            return Ok(());
        }
        if let Err(error) = self.child.kill()
            && self.child.try_wait()?.is_none()
        {
            return Err(error);
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            self.wake
                .wait_for_exit(self.child.as_raw_handle(), timeout)?;
            self.child
                .try_wait()?
                .ok_or_else(|| io::Error::other("Guardian exit signal unconfirmed"))?;
            Ok(())
        }
        #[cfg(not(windows))]
        {
            let start = Instant::now();
            loop {
                if self.child.try_wait()?.is_some() {
                    return Ok(());
                }
                if start.elapsed() >= timeout {
                    return Err(io::Error::other(
                        "Guardian termination unconfirmed; rescue forbidden",
                    ));
                }
                thread::sleep(Duration::from_millis(1));
            }
        }
    }
}
impl Drop for ProcessLink {
    fn drop(&mut self) {
        let _ = self.terminate(Duration::from_millis(crate::GUARD_REAP_MS));
        #[cfg(windows)]
        if let Ok(image) = std::env::current_exe()
            && let Ok(directory) = crate::cleanup::helper_directory(&image)
        {
            if directory.is_dir() {
                // Aggregate only, after termination; never log native input or
                // perform filesystem IO in the capture/guardian exchange loop.
                let metrics = serde_json::json!({
                    "exchanges": self.exchanges,
                    "max_round_trip_us": self.max_round_trip_us,
                    "above_ten_ms": self.above_ten_ms,
                    "budget_us": crate::GUARD_RPC_MS * 1000,
                    "idle_budget_us": crate::GUARD_IDLE_RPC_MS * 1000,
                    "idle_replies_after_active_budget": self.idle_replies_after_active_budget,
                    "max_reply_ready_us": self.max_reply_ready_us,
                    "max_consumer_lag_us": self.max_consumer_lag_us,
                    "timely_replies_observed_after_rpc_deadline": self.timely_replies_observed_after_rpc_deadline,
                });
                let _ = std::fs::write(
                    directory.join("guardian-rpc-metrics.json"),
                    format!("{metrics}\n"),
                );
            }
        }
    }
}

/// Entry in the injection process. stdin/stdout are private inherited pipes;
/// caller validates that native mode is on the service-selected desktop.
pub fn run_guard<S: NativeSink>(sink: S, model_only: bool) -> io::Result<()> {
    let clock = || {
        #[cfg(windows)]
        {
            crate::native::uptime_ms()
        }
        #[cfg(not(windows))]
        {
            static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
            START.get_or_init(Instant::now).elapsed().as_millis() as u64
        }
    };
    let (tx, rx) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let mut reader = io::stdin().lock();
        loop {
            let request = read_packet::<GuardRequest>(&mut reader);
            let ended = request.is_err();
            if tx.send(request).is_err() || ended {
                break;
            }
        }
    });
    let (writer, out) = mpsc::sync_channel::<Vec<u8>>(1);
    thread::spawn(move || {
        let mut stdout = io::stdout().lock();
        while let Ok(bytes) = out.recv() {
            if stdout
                .write_all(&bytes)
                .and_then(|_| stdout.flush())
                .is_err()
            {
                break;
            }
        }
    });
    // Thread creation is unarmed setup, not input ownership. Start the existing
    // Owner challenge lease starts only after both private pipe lanes exist.
    if let Some(receipt) = crate::cleanup::context() {
        receipt.write(false)?;
    }
    let started = clock();
    let mut guard = Guardian::new(sink, 0, model_only);
    writer
        .try_send(packet(&guard.hello())?)
        .map_err(|_| io::Error::other("Guard output unavailable"))?;
    let result = (|| loop {
        let now = clock().saturating_sub(started);
        guard.tick(now)?;
        match rx.recv_timeout(Duration::from_millis(2)) {
            Ok(Ok(request)) => {
                let now = clock().saturating_sub(started);
                let reply = guard.receive(request, now)?;
                guard.tick(clock().saturating_sub(started))?;
                writer
                    .try_send(packet(&reply)?)
                    .map_err(|_| io::Error::other("Guard output backpressure"))?;
            }
            Ok(Err(error)) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
            Ok(Err(error)) => return Err(error),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(_) => return Err(io::Error::other("Guard input closed")),
        }
    })();
    let cleanup = guard.release();
    if cleanup.is_ok()
        && let Some(receipt) = crate::cleanup::context()
    {
        receipt.write(true)?;
    }
    crate::diagnostics::with_cleanup(result, [("guardian input", cleanup)])
}

#[cfg(test)]
mod reply_tests {
    use super::*;
    fn reply(at: Instant) -> ReceivedReply {
        ReceivedReply {
            received_at: at,
            result: Ok(GuardReply {
                sequence: 7,
                challenge: 9,
                model_only: true,
            }),
        }
    }
    #[test]
    fn a_timely_reply_survives_a_late_consumer_without_extending_the_lease() {
        let now = Instant::now();
        let ready = now - Duration::from_millis(10);
        assert_eq!(
            reply(ready - Duration::from_millis(1))
                .resolve(ready, now + Duration::from_secs(1))
                .unwrap()
                .0
                .sequence,
            7
        );
        assert!(
            reply(ready)
                .resolve(ready, now + Duration::from_secs(1))
                .is_err()
        );
        assert!(
            reply(ready - Duration::from_millis(1))
                .resolve(ready, now - Duration::from_millis(1))
                .is_err()
        );
    }
    #[test]
    fn delayed_idle_reply_still_has_a_strict_deadline() {
        let now = Instant::now();
        let start = now - Duration::from_millis(594);
        let active = start + Duration::from_millis(crate::GUARD_RPC_MS);
        let idle = start + Duration::from_millis(crate::GUARD_IDLE_RPC_MS);
        let observed = start + Duration::from_millis(yalis_windows_input::NATIVE_IO_BUDGET_MS);
        assert!(reply(now).resolve(active, observed).is_err());
        assert!(reply(now).resolve(idle, observed).is_ok());
        assert!(reply(idle).resolve(idle, observed).is_err());
    }

    #[test]
    fn the_reported_twenty_seven_ms_round_trip_fits_the_native_budget() {
        let now = Instant::now();
        let start = now - Duration::from_millis(27);
        assert_eq!(
            reply(now)
                .resolve(
                    start + Duration::from_millis(crate::GUARD_RPC_MS),
                    start + Duration::from_millis(yalis_windows_input::NATIVE_IO_BUDGET_MS)
                )
                .unwrap()
                .0
                .sequence,
            7
        );
        assert_eq!(yalis_core::LEASE_MS, 250);
        assert_eq!(yalis_core::CLEANUP_MS, 20);
    }

    #[test]
    fn startup_exit_before_hello_is_recoverable_without_a_second_injector() {
        // The test harness rejects --guard-model without creating an injector.
        // Exercise the actual private reader and exact-child termination path.
        let failure = match ProcessLink::spawn(&std::env::current_exe().unwrap(), true) {
            Err(error) => error,
            Ok(_) => panic!("Test harness unexpectedly became a guardian"),
        };
        assert_eq!(startup_cleanup(&failure), Some(true));
        assert!(failure.to_string().contains("cleanup_confirmed=true"));
        let unconfirmed =
            startup_failure("hello failed", Err(io::Error::other("exit unconfirmed")));
        assert_eq!(startup_cleanup(&unconfirmed), Some(false));
        assert_eq!(
            startup_cleanup(&io::Error::other("unrelated failure")),
            None
        );
    }
}
