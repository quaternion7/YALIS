# Desktop installation

Use the same YALIS version on two computers on a trusted LAN.

| Computer | Choose this role | What it does |
| --- | --- | --- |
| Has the keyboard and mouse | **Host** | Sends input to the selected client |
| Receives keyboard and mouse input | **Client** | Uses the host’s input |

The most tested combination is **Windows host → Linux X11 client**.
For existing installations, see [updates](#updates-on-this-computer) or [migration](#existing-development-installations).

## Get the right package

1. Open the [latest stable release](https://github.com/quaternion7/YALIS/releases/latest).
2. Download **one** package per computer, plus `release.json` and `release.json.minisig` from that same release.
3. [Verify the download](#verify-the-download), then follow [Windows](#windows) or [Linux](#linux).
4. [Pair the two computers](#pair-two-computers) and check switching.

| System | Package (v0.1.0 example) |
| --- | --- |
| Windows 10 or later, x64 | `YALIS-0.1.0-windows-x86_64-setup.exe` |
| Linux x86-64, glibc 2.36+, systemd user session | `YALIS-0.1.0-linux-x86_64.tar.gz` |

For newer releases, substitute the downloaded version in the examples.
GitHub’s **Source code** archives, notices and software inventories are not installers.

> **Using an assistant?** Give it this guide, the OS and the role of each computer.
> Keep admin prompts and trust decisions with the user. Never send private keys,
> passwords or configuration folders. Stop on a verification error or an existing installation conflict.

## Verify the download

Run these commands in the download folder. Use [Minisign](https://jedisct1.github.io/minisign/)
and the YALIS public key below. Keep a trusted copy of the key for future checks.

```sh
minisign -V -P RWTF49Nkfdf/rZ5jdFPsop/WBKJNa5NyMkJmxL8WWwihg3ZC0y9nTD3A -m release.json -x release.json.minisig
```

Continue only if the signature verifies and the version matches the release you chose.
Find the **exact package filename** in `release.json` under `platforms` → `windows` or `linux` → `files`.
Compare its `sha256` and `size` (bytes) with the results below. Both must match.

**Windows · PowerShell**

```powershell
$file = 'YALIS-0.1.0-windows-x86_64-setup.exe'
(Get-FileHash -Algorithm SHA256 -LiteralPath $file).Hash
(Get-Item -LiteralPath $file).Length
```

**Linux · Terminal**

```sh
file=YALIS-0.1.0-linux-x86_64.tar.gz
sha256sum "$file"
wc -c < "$file"
```

## Windows

1. Run the verified `-setup.exe` and approve elevation. Version 0.1.0 has no Authenticode signature.
2. Open **YALIS** from Start. Setup installs the tray, service and audio worker under Program Files.
3. Check that both computers are on the same trusted LAN. Setup allows inbound UDP only on the **Private** profile from the local subnet.
4. Continue to [pairing](#pair-two-computers).

The service starts in manual mode. Setup also supports `/S` for unattended installation.

| Action | How |
| --- | --- |
| Upgrade or repair | Run a newer installer or rerun the same version. |
| Roll back | Run the installer with `/ROLLBACK` if a previous package is available. |
| Uninstall | **Settings → Apps → YALIS → Uninstall** |

Uninstall keeps identity and peers in `%ProgramData%\YALIS` and user preferences in `%LocalAppData%\YALIS`.

## Linux

**KDE Plasma Wayland** is experimental. Keep XWayland enabled.

1. In your desktop session, check `getconf GNU_LIBC_VERSION` (2.36+) and `systemctl --user show-environment >/dev/null` (exit code 0).
2. Check [input permissions](#linux-input-permissions) for either role.
3. From the download folder, run setup as your desktop user, **without sudo**.

```sh
tar -xzf YALIS-0.1.0-linux-x86_64.tar.gz
cd YALIS-0.1.0-linux-x86_64
./setup
```

4. Expect **YALIS installed**. For a **Linux host** only, [select the physical inputs](#linux-host-inputs).
5. Open **YALIS** from the applications menu and [pair the computers](#pair-two-computers).

<details>
<summary>Linux desktop requirements and optional audio packages</summary>


- **X11** — GTK 3, X11/XKB, EGL/OpenGL and an XEmbed tray for the panel icon.
- **KDE Plasma Wayland (experimental)** — Keep XWayland and Plasma’s XEmbed bridge enabled. The settings window can run natively. The tray, selector and clipboard use XWayland.
- **Plasma edges and paste** — A temporary KWin script detects edges and checks the focused window. Automatic paste stops if the window cannot be verified. KWin applies sensitivity and flat acceleration to the virtual mouse. Other Wayland desktops are unverified.
- **Optional desktop audio** — `libpulse`, `pactl` and `parec` (Debian tools package: `pulseaudio-utils`).
- **Event sounds** — libcanberra. For PulseAudio or PipeWire’s PulseAudio server on Debian, use `libcanberra-pulse`.

Debian 12 runtime packages include `libgtk-3-0`, `libxkbcommon-x11-0`, `libxcursor1`,
`libegl1`, `libgl1`, a graphics driver, `libasound2`, `libpulse0` and `libudev1`.

</details>

<details>
<summary>Linux upgrade, rollback and removal</summary>


| Action | Command |
| --- | --- |
| Upgrade | Run `./setup` from the newly extracted archive. |
| Roll back | `"$HOME/.local/lib/yalis/current/setup" rollback` |
| Uninstall | `"$HOME/.local/lib/yalis/current/setup" uninstall` |

Setup keeps the current build and one previous build. It preserves user-unit
startup choices and keeps identity, peer settings and desktop preferences in
`$XDG_CONFIG_HOME/yalis` (normally `~/.config/yalis`), including on uninstall.

</details>

### Linux input permissions

Run this as the desktop user. If it prints **Ready**, continue with setup.

```sh
test -r /dev/uinput && test -w /dev/uinput && echo Ready
```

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

## Pair two computers

1. Open YALIS on both computers. Click **Start service** if shown.
2. Choose **Host** on the computer with the keyboard and mouse and **Client** on the other.
3. **Host → Client** — Select **My connection details → Copy details** on the host. Send the block through a trusted channel. Select **Peer connection details → Paste details** on the client.
4. **Client → Host** — Copy the client’s details and paste them on the host. You can also enter the name, IP and port, and public certificate manually.
5. On each screen, compare the pasted public key with **Show public certificate** on the other computer. Only if both match, select **Trust peer and connect** on each computer.
6. Check **Devices**. Both computers should be online. Tap **F12** to move input to the client, then again to return. **Input here** follows the active device.

**Optional** — In Settings, choose **Start with the system** and **Connect automatically** independently.
Closing the window leaves the tray running. **Quit** disconnects sharing.
See [desktop controls](DESKTOP.md) for more devices, audio and shortcuts.

### If it does not connect

| Symptom | Check |
| --- | --- |
| Service unavailable | Click **Start service**. On Linux, check `systemctl --user status yalis.service`. |
| Peer stays offline | Confirm opposite roles, current LAN IPs and ports, and the correct peer certificate on both sides. Check the Windows firewall profile and guest Wi-Fi isolation. |
| Linux input fails | Recheck `/dev/uinput` in the active login. A Linux host also needs readable devices in `host-inputs`. |
| Windows client cannot use the host mic | Set up a [compatible virtual audio cable](DESKTOP.md#windows-client-microphone). |

## Updates on this computer

Open **Settings → Updates** on each computer.

- **Check for updates automatically** is on by default in official builds. Each computer saves its own choice.
- **Download update** verifies the signed release and downloaded package while sharing continues.
- **Install and restart** briefly pauses input and audio. Windows asks for elevation. YALIS reopens after installation.
- **Later** keeps the current version running. Open the window again to see the reminder.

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

After migration, confirm the saved peers in **Devices** before adding any new ones.
