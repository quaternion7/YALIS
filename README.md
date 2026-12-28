# YALIS

**Yet Another LAN Input Switch**

Use the same keyboard, mouse, headphones and microphone across computers on your LAN.

[Download for Windows & Linux](https://github.com/quaternion7/YALIS/releases/latest) · [Installation & pairing](docs/INSTALL.md) · [Manual](https://github.com/quaternion7/YALIS/wiki)

![YALIS showing two connected computers, with input on the laptop and audio sharing active.](docs/images/devices.png)

## Motivation and features

I built YALIS after other switches missed keystrokes, repeated letters or made my mouse feel sluggish.
I also wanted to keep my headset on when switching computers.

- 🖥️ **Multiple devices** — Pair once, stay connected and control one computer at a time.
- ⌨️ **Keyboard switching** — Tap **F12** to switch back. Hold it and press a number to pick a device.
- 🖱️ **Edges and corners** — Move to a screen edge to switch. Require a key or pause switching for games.
- 📋 **Clipboard** — Press **Ctrl+F12** to paste from another device.
- 📁 **File transfer** — Copy a file or its path, then choose **Paste path** or **Save file** on the other desktop.
- 🎧 **Headphones** — Hear several clients at once on the host. Set each volume separately.
- 🎙️ **Microphone** — Use the host mic in client apps, even while controlling another computer.

## Downloads

[Get the latest release](https://github.com/quaternion7/YALIS/releases/latest) on both computers. [Verify the downloads](docs/INSTALL.md#verify-the-download) before installing.

| Platform | Choose this asset | Install |
| --- | --- | --- |
| Windows 10 or later · x64 | `…-windows-x86_64-setup.exe` | Run setup and open **YALIS** from Start. |
| Linux · x86-64 | `…-linux-x86_64.tar.gz` | Extract and run `./setup` as your desktop user. Check [input permissions](docs/INSTALL.md#linux-input-permissions). |

## Quick start

1. Choose **Host** on the computer with your keyboard and mouse. Choose **Client** on the other.
2. Use **Copy details** on each computer and **Paste details** on the other. Compare the public keys.
3. Select **Trust peer and connect** on both. Press **F12** to switch and again to return.

[Step-by-step setup](docs/INSTALL.md#pair-two-computers) · [Shortcuts and audio](docs/DESKTOP.md) · [Update settings](docs/INSTALL.md#updates-on-this-computer)

## Platform support

I use a Windows host and a Linux X11 client every day.

| Platform | Host | Client |
| --- | --- | --- |
| Windows | Daily use | Experimental |
| Linux · X11 | Experimental | Daily use |
| KDE Plasma Wayland | Experimental | Experimental · Plasma 5 and 6 VMs |
| Android | Unavailable | Experimental · [source only](android/README.md) |

- **Linux host** requires [keyboard and mouse selection](docs/INSTALL.md#linux-host-inputs).
- **Plasma** requires XWayland. Other Wayland desktops are unverified.
- **Windows client** needs a [virtual audio cable](docs/DESKTOP.md#windows-client-microphone) only to receive the host mic.

## Manual

[YALIS wiki](https://github.com/quaternion7/YALIS/wiki) · [Desktop controls](docs/DESKTOP.md) · [Test coverage](docs/VALIDATION.md#2-platform-matrix)

## Help and feedback

[Report a bug or request a feature](https://github.com/quaternion7/YALIS/issues). For a bug report, include these details.

- OS, YALIS version and role on each device.
- Steps to reproduce, expected result and what happened.
- For intermittent problems, the local time and short, redacted logs from both ends.

## Development and contributions

[Contributor guide](https://github.com/quaternion7/YALIS/wiki/Development-and-contributions) · [Build from source](docs/BUILD.md) · [Experimental Android client](android/README.md)

## Technical details

- **Built in Rust** — Each client has an authenticated QUIC connection to the host.
- **Input reliability** — Ordered streams carry key and button events. Datagrams carry recent input state to recover from delayed releases.
- **Keyboard layout and repeat** — The receiving computer uses its own settings.
- **Updates** — Official builds verify signed releases and ask before downloading and installing.

[Input protocol](docs/PROTOCOL.md) · [System requirements](docs/INSTALL.md) · [Update verification](docs/RELEASE.md#desktop-update-channel)

## License

[MIT](LICENSE). Third-party components retain their own licenses.

## Support my work

[Buy me a coffee on Ko-fi](https://ko-fi.com/quaternion7).
