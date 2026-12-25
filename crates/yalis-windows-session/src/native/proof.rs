use crate::{GuardedSink, ProcessLink};
use std::{
    io, thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::UI::{
    Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE},
    WindowsAndMessaging::{
        GetClassNameW, GetForegroundWindow, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTEXT,
    },
};
use yalis_core::{Backend, Change, Input};
use yalis_windows_input::{
    MonotonicClock, RepeatSettings, Win32Sink, WindowsBackend, destination_repeat,
};

fn observer_focused() -> bool {
    let mut class = [0u16; 128];
    // SAFETY: Read-only foreground/window-class queries with fixed storage.
    let count = unsafe {
        GetClassNameW(
            GetForegroundWindow(),
            class.as_mut_ptr(),
            class.len() as i32,
        )
    };
    count > 0 && String::from_utf16_lossy(&class[..count as usize]) == "YalisRepeatObserver"
}
/// Development-only fixed A hold. Requires the existing focused YALIS observer,
/// no physical A hold, explicit flags, and separate user approval before running.
pub fn prove_api_repeat() -> io::Result<()> {
    super::validate_input_desktop()?;
    if !observer_focused() || unsafe { GetAsyncKeyState(0x41) } < 0 {
        return Err(io::Error::other(
            "Focus the YALIS repeat observer and release physical A first",
        ));
    }
    let timing = destination_repeat(RepeatSettings::System {})?;
    let (link, hello) = ProcessLink::spawn(&std::env::current_exe()?, false)?;
    let sink = GuardedSink::new(link, Win32Sink, hello)?;
    let mut backend = WindowsBackend::new(sink, MonotonicClock::default(), timing);
    if !observer_focused() {
        return Err(io::Error::other("Observer focus changed before proof"));
    }
    backend.apply(&[Change::Down {
        input: Input::key(4),
        press: 1,
    }])?;
    let started = Instant::now();
    let result = (|| {
        while started.elapsed() < Duration::from_millis(1200) {
            if !observer_focused() || unsafe { GetAsyncKeyState(i32::from(VK_ESCAPE)) } < 0 {
                return Err(io::Error::other("Proof aborted: focus loss or Escape"));
            }
            backend.poll()?;
            thread::sleep(Duration::from_millis(2));
        }
        backend.apply(&[Change::Up {
            input: Input::key(4),
            press: 1,
        }])
    })();
    backend.release_all()?;
    drop(backend);
    println!(
        r#"{{"proof":"guarded_api_repeat","delay_us":{},"interval_us":{},"held_after_cleanup":0,"service_or_secure_desktop_acceptance":false}}"#,
        timing.delay_us(),
        timing.interval_us()
    );
    result
}

/// Fixed, bounded capture-only proof. No injection or transport authority.
/// Run only after approval; the user presses/releases A in the owned observer.
pub fn prove_source_capture() -> io::Result<()> {
    super::validate_input_desktop()?;
    if !observer_focused() || (1..=255).any(|vk| unsafe { GetAsyncKeyState(vk) } < 0) {
        return Err(io::Error::other(
            "Focus the observer and release all input first",
        ));
    }
    let mut capture = super::WindowsCapture::open()?;
    capture.pump()?;
    capture.suppress_for_cycle()?;
    let title: Vec<u16> = "YALIS capture proof: HOLD A, then RELEASE (6-second limit)"
        .encode_utf16()
        .chain(Some(0))
        .collect();
    // SAFETY: The foreground was verified as the observer. No input is inserted.
    if unsafe {
        SendMessageTimeoutW(
            GetForegroundWindow(),
            WM_SETTEXT,
            0,
            title.as_ptr() as isize,
            SMTO_ABORTIFHUNG,
            20,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let started = super::uptime_ms();
    let mut downs = 0;
    let mut ups = 0;
    let mut other = 0;
    let result = (|| {
        while super::uptime_ms().saturating_sub(started) < 6000 {
            if !observer_focused() {
                return Err(io::Error::other(
                    "Capture proof aborted: observer focus lost",
                ));
            }
            for event in capture.pump()? {
                use yalis_runtime::PhysicalInput;
                match event.input {
                    PhysicalInput::Down(input) if input == Input::key(4) => downs += 1,
                    PhysicalInput::Up(input) if input == Input::key(4) => ups += 1,
                    PhysicalInput::Down(input) if input == Input::key(0x29) => {
                        return Err(io::Error::other("Capture proof aborted: Escape"));
                    }
                    _ => other += 1,
                }
            }
            if ups != 0 {
                return if downs == 1 && ups == 1 && other == 0 {
                    Ok(())
                } else {
                    Err(io::Error::other(
                        "Capture proof saw unexpected physical input",
                    ))
                };
            }
            capture.suppress_for_cycle()?;
            thread::sleep(Duration::from_millis(2));
        }
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "No balanced A hold within six seconds",
        ))
    })();
    capture.local_delivery();
    drop(capture);
    println!(
        "{}",
        serde_json::json!({
            "proof": "source_capture_suppression", "raw_downs": downs, "raw_ups": ups,
            "other_inputs": other, "passed": result.is_ok(), "creates_input": false,
            "service_or_secure_desktop_acceptance": false,
        })
    );
    result
}
