# Desktop installation

Download the Windows x64 installer or Linux x86-64 archive from the
[Downloads section](../README.md#downloads). Install the same version on both computers.

## Windows

Run the setup executable, approve elevation, then open **YALIS** from Start.
Setup installs the tray, service, and audio worker under Program Files. The
service starts in manual startup mode. Its two inbound UDP firewall rules
apply to the Private profile and local subnet. Choose **Start with the system**
and **Connect automatically** in the app.

Run a newer setup to upgrade. Running the same setup reinstalls its payload.
To switch back to the previous installed package, run the setup executable
with `/ROLLBACK`. Setup also accepts `/S` for unattended installation.
Use **Settings → Apps → YALIS → Uninstall** to remove it. Identity and peer
settings stay in the system's ProgramData YALIS directory. User preferences
stay in LocalAppData.

## Linux

Use an x86-64 desktop with a systemd user session and glibc 2.36 or later.
The same archive runs on X11 and on KDE Plasma Wayland.
The tray needs GTK 3, X11/XKB, EGL/OpenGL and an XEmbed tray or Plasma's
XEmbed bridge for its panel icon.

**Plasma Wayland is experimental.** Leave XWayland enabled for the tray,
selector and clipboard. The settings window can run natively. While connected,
YALIS loads a temporary KWin script for edge detection and to identify the
focused window during paste. If the window cannot be verified, automatic
paste is cancelled. KWin applies sensitivity and flat acceleration to the
YALIS virtual mouse. Other Wayland desktops are unverified.

Optional desktop audio uses `libpulse`, `pactl` and `parec`
(`pulseaudio-utils` on Debian). Switch and connection sounds use libcanberra.
For PulseAudio or PipeWire's PulseAudio server, install `libcanberra-pulse`
on Debian. On Debian 12 the
runtime packages include `libgtk-3-0`, `libxkbcommon-x11-0`, `libxcursor1`,
`libegl1`, `libgl1`, a graphics driver, `libasound2`, `libpulse0` and `libudev1`.

Extract the archive and run `./setup` in the extracted folder as your desktop
user. Open **YALIS** from the applications menu. Setup starts the user service.
You can subsequently start it from the app when login startup is disabled.

| Action | Command |
| --- | --- |
| Upgrade | Run `./setup` from the newly extracted archive. |
| Roll back | `"$HOME/.local/lib/yalis/current/setup" rollback` |
| Uninstall | `"$HOME/.local/lib/yalis/current/setup" uninstall` |

Setup keeps the current build and one previous build. It preserves user-unit
startup choices and keeps identity, peer settings and desktop preferences in
`$XDG_CONFIG_HOME/yalis` (normally `~/.config/yalis`), including on uninstall.

### Linux input permissions

Both roles open `/dev/uinput` for reading and writing as the
desktop user. Check `test -r /dev/uinput && test -w /dev/uinput` in that login.
If the node is missing, ask the administrator to enable the kernel's uinput
module. On systemd-logind desktops with active-seat ACLs, an administrator can
use a device-specific rule in `/etc/udev/rules.d/70-yalis-uinput.rules`:

```udev
SUBSYSTEM=="misc", KERNEL=="uinput", TAG+="uaccess"
```

After installing the rule, the administrator can run:

```sh
sudo udevadm control --reload-rules
sudo udevadm trigger --action=add --subsystem-match=misc --sysname-match=uinput
```

Repeat the access check from the active graphical session. Access permits synthesizing input.
The installer leaves system device policy to the administrator.

### Linux Host inputs

Host mode is experimental. Before connecting, create
`$XDG_CONFIG_HOME/yalis/host-inputs` (normally `~/.config/yalis/host-inputs`).
List only the physical keyboard and relative mouse to share, one device per
line. Prefer persistent paths from `ls -l /dev/input/by-id/`. Replace these
example names with the devices on your machine.

```text
/dev/input/by-id/usb-Keyboard-event-kbd
/dev/input/by-id/usb-Mouse-event-mouse
```

Use up to eight distinct event nodes. Leave touchpads and spare controls
unselected. Reading a keyboard permits observing all its keystrokes. Ask your
administrator for access limited to the selected devices and active seat.
Setup grants no input permissions.

Pair through **Devices**. Release keys and buttons when connecting. While a
client is linked, the service grabs the selected devices exclusively and
delivers local input through its virtual keyboard and mouse. Disconnect before
editing the list. If needed, stop `yalis.service` from an independent control
path with `systemctl --user stop yalis.service`. Closing the window leaves the
service running.

## Updates on this computer

Open **Settings → Updates** to check manually or change automatic
checks. Each desktop saves its own choice. Builds configured for a release
channel enable checks by default. The available-update reminder shows the
installed and offered versions, download size and release notes.

**Download update** fetches and verifies the signed release's package while
sharing continues. **Install and restart** is a separate decision. Setup
briefly pauses sharing and audio, replaces the desktop and its helpers together,
and reopens YALIS. **Later** at either prompt keeps the current version running.
Opening the window again brings back the reminder. Windows asks for elevation
when applying the update. Manual rollback uses the platform instructions above.

## Existing development installations

Setup checks the service, install path and desktop registrations before taking
ownership. A conflict stops setup. Continue using the development updater on
that installation until a migration window is scheduled.

For migration, stop the old service and tray and retain its binaries,
registrations, startup choices and private state together for rollback. Remove
the old registrations using the method that installed them. On Linux, move the
old runtime aside and retain the existing YALIS configuration directory. On
Windows, provision the new install first, stop its service, then copy the old
settings, private key and certificate together into its protected ProgramData
directory using an administrator account. Keep the destination's inherited
file permissions. Start the service, verify the public identity against a
trusted peer and restore the desired startup choices before reconnecting.
Keep key material local. A failed migration should be recovered from the
original installation and its matching state.

See [first connection](DESKTOP.md#first-connection) for pairing.
