#![cfg(windows)]
#![allow(unsafe_code)] // Test-only pointer snapshot/restoration; production FFI remains in native.

use std::{
    path::Path,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::POINT,
    UI::WindowsAndMessaging::{GetCursorPos, SetCursorPos},
};
use yalis_windows_input::{NativeEvent, NativeSink, Win32Sink};
use yalis_windows_session::{GuardedSink, ProcessLink, native::WindowsCapture};

struct RestorePointer(POINT);
impl Drop for RestorePointer {
    fn drop(&mut self) {
        unsafe {
            SetCursorPos(self.0.x, self.0.y);
        }
    }
}

#[test]
#[ignore = "Native guardian with passive hooks and balanced one-pixel movements; authorized native test only"]
fn native_guardian_round_trips_with_passive_capture_and_real_mouse_reports() {
    let mut origin = POINT::default();
    assert_ne!(unsafe { GetCursorPos(&mut origin) }, 0);
    let _restore = RestorePointer(origin);
    let mut capture = WindowsCapture::open().unwrap();
    let (link, hello) = ProcessLink::spawn(
        Path::new(env!("CARGO_BIN_EXE_yalis-windows-session")),
        false,
    )
    .unwrap();
    let mut sink = GuardedSink::new(link, Win32Sink, hello).unwrap();
    let mut maximum = Duration::ZERO;
    for index in 0..128 {
        capture.pump().unwrap();
        let started = Instant::now();
        let result = sink.emit(&[NativeEvent::Motion {
            x: if index % 2 == 0 { 1 } else { -1 },
            y: 0,
        }]);
        maximum = maximum.max(started.elapsed());
        result.unwrap_or_else(|error| {
            panic!(
                "Native guardian/hook round trip {index} failed after {} us: {error}",
                started.elapsed().as_micros()
            )
        });
    }
    sink.shutdown().unwrap();
    eprintln!(
        "Native guardian: 128 balanced one-pixel reports; max_round_trip_us={}",
        maximum.as_micros()
    );
}
