# Disposable desktop checks

Use an x86-64 Linux builder with Docker and KVM. Run from the repository root.
Allow 15 GiB of free disk for Debian packages, staging and the sparse disk,
plus a separate Rust build directory if compiling fixtures.

```sh
tools/desktop-vm/run.sh
YALIS_UI="$PWD/dist/linux/yalis" tools/desktop-vm/run.sh x11 kde
```

The basic run boots Openbox, Weston, Plasma and GNOME one at a time. It probes
the compositor and, when supplied, maps the YALIS executable on available X
displays. Native launch is reported separately. A process surviving the launch
timeout alone cannot establish native display support.

## Feature checks

Build in a disposable Debian 12 development environment with the Linux build
dependencies, Rust 1.95 and Python 3. The script uses one Cargo job and stages
executables in a new directory. Keep that directory and Cargo's target directory
inside disposable storage. The runner leaves both caller-owned paths intact.

```sh
mkdir -p target
tools/desktop-vm/build-fixtures.sh "$PWD/target/vm-fixtures"
export YALIS_FIXTURES="$PWD/target/vm-fixtures"
tools/desktop-vm/run.sh plasma-seat plasma-xwayland
tools/desktop-vm/run.sh x11 weston-native weston kde gnome
# Same Linux binaries on Debian 13 with Plasma 6
YALIS_PLASMA=6 tools/desktop-vm/run.sh plasma-seat plasma-xwayland
```

The fixture and Linux package builds enable `wayland-ui` for the native window
and KWin seat observer alongside X11. Use `YALIS_FIXTURES` or `YALIS_UI`,
never both. The Plasma 6 image accepts only the KDE profiles with fixtures.
It uses the builder's CA bundle to fetch signed Debian packages.

| Profile | Checks |
| --- | --- |
| `plasma-seat` | KWin on virtual DRM, native GTK receiver, multi-device Client, selector, clipboard, tray and duplex audio |
| `plasma-xwayland` | Core input sequence with an XWayland receiver to isolate focus-dependent failures |
| `x11` | Xvfb, Openbox, tray icon, cancel a file offer, duplex audio and setup |
| `weston-native` | Wayland window with XWayland disabled |
| `weston` | Weston on virtual DRM with an input seat for the XWayland clipboard bridge |
| `kde`, `gnome` | Virtual KWin and headless Mutter, native window and XWayland probes |

Feature runs check user-service startup and uinput device creation. Wayland
windows must set a title and attach a buffer. Tests prefixed with `x_` exercise
X11, including on Wayland. A visible XEmbed window alone does not verify the
menu or icon in a compositor's panel.

The Plasma seat tests use a synthetic Host source, generated identities and
real QUIC over guest loopback. The normal Client service and worker deliver
keyboard, pointer and wheel events to the focused receiver. It checks the exact
typed text, shortcut suppression, Ctrl+F12 paste and Ctrl at the right edge.
The Host checks the return route independently and tries a held F12+F2 even
when the edge test fails. A service restart checks reuse of the saved pairing.
Both Plasma seat profiles compare the focused receiver's Ctrl state with the
X11 pointer mask. They also change the virtual mouse speed, read it back from
KWin and restore the initial speed with flat acceleration.

The native receiver compares PNG pixels and moves focus to a second window during a delayed text paste.
The second window must receive no Ctrl+V. The guest's accessibility bus drives
the GTK save dialog and tray menu. The Host compares the saved bytes against
its original binary payload. A live rule change exercises Shift at the bottom
left corner with switching disabled and enabled. The Host disconnects the
active Client, allows it back and verifies new input reaches the receiver
without a manual Client restart.

### Linux Host checks

On X11 and Plasma, a separate fixture opens the regular Host service with a
private evdev keyboard/mouse pair on one event node. F12 sends input to a
Linux Client over loopback and returns it to the Host. Independent observers
check the selected destination and silence on the opposite route. The Host
tray uses a Ctrl + bottom-left rule. Xvfb takes the pointer and Ctrl from
XTest. Plasma reads the virtual seat. After the service exits, the fixture
reacquires the test device.

### Plasma Client requirements

KWin controls the virtual mouse profile. While connected, the desktop agent
loads a session-only script that reports edge bands and an opaque active-window
ID over the user bus. The input worker supplies the applied modifiers locally.
The guest checks script removal on disconnect. A missing focus ID blocks
automatic paste. XWayland is still required for the desktop agent, clipboard
and selector. The virtual seat covers one display and does not qualify physical Host
capture, multiple displays, or native edge switching on other compositors.

Audio runs send generated stereo from a PipeWire monitor to the Host worker
and a different test tone from the Host to a virtual microphone. They measure
both channels and the microphone before and after halving receiver volume,
then check the workers exit. A second pass exercises a Linux Host with a
remapped test source and a dedicated stereo sink. A separate check removes
a playback target.

Inspect `YALIS_CHECK` lines for individual results. A failed assertion prevents
`YALIS_VM_OK` for that profile and returns a nonzero overall exit. The remaining
profiles still run. Openbox and virtual KWin run the Linux setup script twice
with different build markers, reject a corrupt bundle, then roll back and
uninstall. They verify that settings and both identity files survive. This
uses local fixtures with identical executables. Hardware capture on the Host,
real headsets, LAN conditions and signed release downloads require separate runs.

## Isolation

Only package preparation uses the network. Each guest starts from a clean
Debian 12 or 13 snapshot with one virtual CPU, no NIC and no host input or audio
devices. Only the guest grants the test login access to its virtual input
devices. The builder has a one-CPU, 1.25 GiB memory limit without extra swap.
The runner removes its container and any base image it fetched on exit.
