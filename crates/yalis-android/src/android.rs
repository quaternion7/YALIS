//! JNI owns only strings and one explicitly transferred socket FD.
use crate::{
    Error, ReceiverConfig, STOP,
    hid::{HidState, ReportBatch},
    public_identity, run_receiver_with_interactions, set_status, status,
};
use jni::{
    JNIEnv,
    objects::{JClass, JString},
    sys::{jboolean, jint, jlong, jstring},
};
use std::{
    io::{Read, Write},
    net::TcpStream,
    os::fd::{FromRawFd, OwnedFd},
    path::Path,
    sync::atomic::Ordering,
    time::{Duration, Instant},
};
use yalis_core::{Backend, Change};
static INPUT_HELD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

struct HelperBackend {
    socket: TcpStream,
    state: HidState,
    retired: bool,
    broken: bool,
    last_progress: Instant,
    timing_since: Instant,
    command_count: u64,
    command_total_us: u128,
    command_max_us: u128,
    applied_operations: u64,
    key_downs: u64,
    key_ups: u64,
}
impl HelperBackend {
    fn new(socket: TcpStream) -> Result<Self, Error> {
        socket.set_read_timeout(Some(Duration::from_secs(3)))?;
        socket.set_write_timeout(Some(Duration::from_secs(1)))?;
        let mut backend = Self {
            socket,
            state: HidState::default(),
            retired: false,
            broken: false,
            last_progress: Instant::now(),
            timing_since: Instant::now(),
            command_count: 0,
            command_total_us: 0,
            command_max_us: 0,
            applied_operations: 0,
            key_downs: 0,
            key_ups: 0,
        };
        if let Err(error) = backend.command(&[1, 0]) {
            if backend.shutdown().is_err() {
                return Err(std::io::Error::other(
                    "UHID startup cleanup unconfirmed; replacement blocked",
                )
                .into());
            }
            return Err(error.into());
        }
        INPUT_HELD.store(false, Ordering::Release);
        Ok(backend)
    }
    fn command(&mut self, packet: &[u8]) -> std::io::Result<()> {
        if self.retired || self.broken {
            return Err(std::io::Error::other("UHID owner retired"));
        }
        let mut response = [255];
        let started = Instant::now();
        let result = self
            .socket
            .write_all(&(packet.len() as u32).to_be_bytes())
            .and_then(|_| self.socket.write_all(packet))
            .and_then(|_| self.socket.read_exact(&mut response));
        let elapsed = started.elapsed().as_micros();
        self.command_count += 1;
        self.command_total_us += elapsed;
        self.command_max_us = self.command_max_us.max(elapsed);
        if self.timing_since.elapsed() >= Duration::from_secs(5) || result.is_err() {
            crate::log_event(format!(
                "Helper timing: commands={}; rpc_mean_us={}; rpc_max_us={}; failed={}; applied_ops={}; key_downs={}; key_ups={}",
                self.command_count,
                self.command_total_us / u128::from(self.command_count),
                self.command_max_us,
                result.is_err(),
                self.applied_operations,
                self.key_downs,
                self.key_ups,
            ));
            self.timing_since = Instant::now();
            self.command_count = 0;
            self.command_total_us = 0;
            self.command_max_us = 0;
            self.applied_operations = 0;
            self.key_downs = 0;
            self.key_ups = 0;
        }
        if let Err(error) = result {
            self.broken = true;
            crate::interactions::publish_input(false);
            return Err(error);
        }
        if response == [1] {
            self.retired = true;
            crate::interactions::publish_input(false);
            return Err(std::io::Error::other(
                "UHID owner retired after confirmed cleanup",
            ));
        }
        if response != [0] {
            self.broken = true;
            crate::interactions::publish_input(false);
            return Err(std::io::Error::other("UHID owner cleanup unconfirmed"));
        }
        self.last_progress = Instant::now();
        Ok(())
    }
    fn shutdown(&mut self) -> std::io::Result<()> {
        if self.retired {
            return Ok(());
        }
        if !self.broken && self.command(&[5, 0]).is_ok() {
            self.retired = true;
            return Ok(());
        }
        if self.retired {
            return Ok(());
        }
        // Never append another command after a partial/ambiguous frame. EOF
        // asks the independent guardian to retire its owner. Only its receipt
        // after waitFor() permits replacement; zero may be the outstanding RPC.
        let _ = self.socket.shutdown(std::net::Shutdown::Write);
        for _ in 0..2 {
            let mut receipt = [255];
            self.socket.read_exact(&mut receipt)?;
            match receipt[0] {
                1 => {
                    self.retired = true;
                    return Ok(());
                }
                0 => {}
                _ => break,
            }
        }
        Err(std::io::Error::other("UHID owner cleanup unconfirmed"))
    }
}
impl Backend for HelperBackend {
    type Error = std::io::Error;
    fn apply(&mut self, changes: &[Change]) -> std::io::Result<()> {
        INPUT_HELD.store(true, Ordering::Release);
        let mut batch = ReportBatch::default();
        let mut presses = [0u16; 4];
        for change in changes {
            let previous = self.state.unsupported;
            let before = self.state.modifiers();
            let reports = self.state.apply(change);
            let pressed = self.state.modifiers() & !before;
            for (bit, count) in presses.iter_mut().enumerate() {
                if pressed & (1 << bit) != 0 {
                    *count = count.wrapping_add(1);
                }
            }
            if self.state.unsupported != previous && self.state.unsupported.is_power_of_two() {
                crate::log_event(format!(
                    "Unsupported HID operations ignored; count={}",
                    self.state.unsupported
                ));
            }
            for report in reports {
                if let Some(packet) = batch.push(report, self.state.held()) {
                    self.command(&packet)?;
                }
            }
        }
        if let Some(packet) = batch.finish() {
            self.command(&packet)?;
        }
        INPUT_HELD.store(self.state.held(), Ordering::Release);
        crate::interactions::accepted_modifiers(self.state.modifiers(), presses);
        self.applied_operations += changes.len() as u64;
        self.key_downs += changes
            .iter()
            .filter(|c| {
                matches!(
                    c,
                    Change::Down {
                        input: yalis_core::Input::Key { .. },
                        ..
                    }
                )
            })
            .count() as u64;
        self.key_ups += changes
            .iter()
            .filter(|c| {
                matches!(
                    c,
                    Change::Up {
                        input: yalis_core::Input::Key { .. },
                        ..
                    }
                )
            })
            .count() as u64;
        Ok(())
    }
    fn release_all(&mut self) -> std::io::Result<()> {
        self.state.release();
        self.command(&[3, 0])?;
        INPUT_HELD.store(false, Ordering::Release);
        crate::interactions::accepted_modifiers(0, [0; 4]);
        crate::interactions::publish_input(false);
        Ok(())
    }
    fn poll(&mut self) -> std::io::Result<()> {
        if self.last_progress.elapsed() >= Duration::from_millis(20) {
            self.command(&[4, u8::from(self.state.held())])
        } else {
            Ok(())
        }
    }
}
impl Drop for HelperBackend {
    fn drop(&mut self) {
        crate::interactions::publish_input(false);
        let _ = self.shutdown();
        let _ = self.socket.shutdown(std::net::Shutdown::Both);
    }
}

fn string(env: &mut JNIEnv<'_>, value: JString<'_>) -> Result<String, Error> {
    Ok(env.get_string(&value)?.into())
}
fn reply(env: &mut JNIEnv<'_>, text: &str) -> jstring {
    match env.new_string(text) {
        Ok(s) => s.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}

// JNI export names/signatures are fixed by NativeBridge.java. No native pointer
// or authority handle is exposed to Java/UI/network callers.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_yalis_android_NativeBridge_identity(
    mut env: JNIEnv<'_>,
    _: JClass<'_>,
    directory: JString<'_>,
) -> jstring {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let directory = string(&mut env, directory)?;
        public_identity(Path::new(&directory))
    }));
    match result {
        Ok(Ok(text)) => reply(&mut env, &text),
        _ => {
            let _ = env.throw_new("java/io/IOException", "YALIS identity unavailable");
            std::ptr::null_mut()
        }
    }
}
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_yalis_android_NativeBridge_run(
    mut env: JNIEnv<'_>,
    _: JClass<'_>,
    config: JString<'_>,
    fd: jint,
) -> jstring {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<(), Error> {
        if fd < 0 {
            return Err(std::io::Error::other("Missing authenticated helper socket").into());
        }
        // SAFETY: Java transfers one detached duplicate exactly once; Rust owns
        // its close on every success, parse-error and panic-unwind path.
        let owned = unsafe { OwnedFd::from_raw_fd(fd) };
        let config: ReceiverConfig = serde_json::from_str(&string(&mut env, config)?)?;
        config.validate()?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let mut backend = HelperBackend::new(TcpStream::from(owned))?;
        let result = runtime.block_on(run_receiver_with_interactions(
            config,
            &mut backend,
            &STOP,
            Some(crate::interactions::hub().clone()),
        ));
        backend.shutdown().map_err(|_| {
            std::io::Error::other("UHID owner cleanup unconfirmed; replacement blocked")
        })?;
        result
    }));
    let text = match result {
        Ok(Ok(())) => "Stopped".to_owned(),
        Ok(Err(e)) => format!("Receiver stopped: {e}"),
        Err(_) => "Receiver stopped: native panic contained; cleanup unconfirmed".to_owned(),
    };
    set_status(&text);
    reply(&mut env, &text)
}
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_yalis_android_NativeBridge_status(
    mut env: JNIEnv<'_>,
    _: JClass<'_>,
) -> jstring {
    reply(&mut env, &status())
}
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_yalis_android_NativeBridge_events(
    mut env: JNIEnv<'_>,
    _: JClass<'_>,
) -> jstring {
    reply(&mut env, &crate::take_events())
}
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_yalis_android_NativeBridge_connected(
    _: JNIEnv<'_>,
    _: JClass<'_>,
) -> jboolean {
    u8::from(crate::connected())
}
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_yalis_android_NativeBridge_stop(_: JNIEnv<'_>, _: JClass<'_>) {
    STOP.store(true, Ordering::Release);
}
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_yalis_android_NativeBridge_begin(_: JNIEnv<'_>, _: JClass<'_>) {
    let _ = crate::take_events();
    set_status("");
    STOP.store(false, Ordering::Release);
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_yalis_android_NativeBridge_interactions(
    mut env: JNIEnv<'_>,
    _: JClass<'_>,
    poll: JString<'_>,
) -> jstring {
    let result =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<String, Error> {
            let text = string(&mut env, poll)?;
            if text.len() > yalis_wire::interaction::INTERACTION_PACKET_LIMIT + 1024 {
                return Err(std::io::Error::other("UI poll size limit").into());
            }
            let poll: yalis_wire::interaction::InteractionPoll = serde_json::from_str(&text)?;
            let result = crate::interactions::hub().poll(poll)?;
            Ok(serde_json::to_string(&result)?)
        }));
    match result {
        Ok(Ok(text)) => reply(&mut env, &text),
        _ => reply(&mut env, "{\"error\":\"Optional interaction unavailable\"}"),
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_yalis_android_NativeBridge_audio(
    mut env: JNIEnv<'_>,
    _: JClass<'_>,
    poll: JString<'_>,
) -> jstring {
    let result =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<String, Error> {
            let text = string(&mut env, poll)?;
            if text.len() > 24 * 1024 {
                return Err(std::io::Error::other("Audio enrollment size limit").into());
            }
            let poll: yalis_transport::AudioPoll = serde_json::from_str(&text)?;
            Ok(serde_json::to_string(&crate::audio::poll(poll)?)?)
        }));
    match result {
        Ok(Ok(text)) => reply(&mut env, &text),
        _ => reply(&mut env, "{\"error\":\"Optional audio unavailable\"}"),
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_yalis_android_NativeBridge_inputIdle(
    _: JNIEnv<'_>,
    _: JClass<'_>,
) -> jboolean {
    u8::from(!INPUT_HELD.load(Ordering::Acquire))
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_yalis_android_NativeBridge_edgeInput(
    _: JNIEnv<'_>,
    _: JClass<'_>,
) -> jlong {
    crate::interactions::edge_input() as jlong
}
