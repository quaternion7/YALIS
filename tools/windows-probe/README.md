# Windows repeat probe

Development measurement tool. Not an input backend or global keyboard monitor.
The normal workspace tests never open its interactive window.

```powershell
# Read-only; also the default when no arguments are supplied.
cargo run -p yalis-windows-probe --locked -- --info

# Takes focus: run only after the user confirms the interactive test.
cargo run -p yalis-windows-probe --locked -- --observe-repeat --interactive
```

`--info` reads `SPI_GETKEYBOARDDELAY` (0-3) and `SPI_GETKEYBOARDSPEED` (0-31).
These are native settings, not measured millisecond intervals. No window,
hook, injection, capture, registry write, driver, or service is created.
`backend_verified` is always false.

Interactive mode opens one Win32 window. Once focused, hold **A** for about one
second and release it. It closes on A release, Escape, focus loss, window close,
or a 15-second window timer. The timer depends on a responsive message loop;
it is not an independent driver watchdog. The probe refuses to start a test
while A is already down. It changes no repeat settings and injects no input.

Output contains aggregate initial-down, repeat-message, repeat-unit, and up
counts; first/last timings; observed repeat-message gap extrema; unrelated
message count; and anomalies. Coalesced repeat counts are not individual timing
samples. Only A is measured; other keys are counted without storing their
identity or text. Interrupted observations retain an explicit termination reason.

`balanced_hold` means exactly one initial down and one up, no anomalies, and no
unrelated key messages. It does not prove native origin or even require repeat:
a short tap can be balanced. `native_origin_attested` is always false.

Windows documents the repeat count and previous-state bits in
[`WM_KEYDOWN`](https://learn.microsoft.com/en-us/windows/win32/inputdev/wm-keydown).
An actual backend proof also needs a paired feeder trace showing one injected
down, no repeat generation, and one up. The observer's flags alone cannot
distinguish that from repeated application injection or posted messages.
Secure-key handling, process-death cleanup, source suppression, and virtual
device identity need separate tests.

The aggregate audit and CLI guards are tested on Linux and Windows. Native FFI
is limited to `src/windows.rs`; that module has a narrow `unsafe_code` exception
for Win32 calls and callback state, while the protocol crates still forbid
unsafe Rust. No FFI is needed for the aggregate tests.

See [Validation](../../docs/VALIDATION.md) for native-input acceptance gates.
