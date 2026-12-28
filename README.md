# YALIS

**Yet Another LAN Input Switch** lets you use the same keyboard, mouse,
headphones and microphone across multiple devices on your LAN. Plug them into
your main computer (the **host**). Type on your laptop, hear its audio in your
headphones, and use your desk microphone on a call there.

YALIS is written in Rust. It uses two kinds of QUIC channels to keep input
consistent when packets arrive late.

![YALIS on Linux, with input on the laptop and audio and microphone sharing active with the Windows desk PC.](docs/images/devices.png)

## Motivation and features

I tried several LAN input switches. Some would repeat a letter I’d pressed
once, others would miss keystrokes, and sometimes the mouse felt sluggish.
I built YALIS because I wanted to type and move the mouse as if they were
plugged straight into the other computer. I also wanted to keep my headset on
when I switched.

- **Pair once.** Copy and paste connection details between devices, verify the
  public keys, and enable automatic reconnect if you want it. Multiple clients
  can stay connected while you control one at a time.
- **Switch from the keyboard.** Tap **F12** to go back to the last device. Hold
  it to see the device list, then press a number to jump there. You can remap
  the shortcut and set the device order.
- **Switch at a screen edge or corner.** Pick the destination for each edge or
  corner. Require a held key or temporarily turn edge switching off for a game.
- **Paste from another device.** Press **Ctrl+F12** to paste into the app you’re
  using. If several devices can supply the clipboard, choose the source. On desktop,
  copy a file or its path to paste the path as text or save the file on the other computer.
- **Hear client audio on the host.** Listen to multiple clients at once through
  your headphones and adjust each client’s volume separately.
- **Use the host microphone on a client.** On Linux, choose **YALIS Host
  Microphone** in your call or recording app. On Windows, use a compatible
  [virtual audio cable](docs/DESKTOP.md#windows-client-microphone).
  Audio keeps working when you switch the keyboard and mouse elsewhere.

## Platform support

YALIS was developed on a Windows host and a Linux X11 laptop. That’s the
combination I use every day.

| Platform | Host | Client |
| --- | --- | --- |
| Windows | Daily use | Experimental |
| Linux · X11 | Experimental | Daily use |
| Linux · KDE Plasma Wayland | Experimental | Experimental, tested in Plasma 5 and 6 VMs |
| Android | Unavailable | Experimental, [source only](android/README.md) |

For daily use, start with a **Windows host and Linux X11 client**. Linux hosts
need [explicit keyboard and mouse selection](docs/INSTALL.md#linux-host-inputs).
Plasma needs XWayland. Other Wayland desktops are unverified.

Both desktop clients can send audio. Windows clients need a compatible
virtual audio endpoint only to receive the host microphone. See the
[test matrix](docs/VALIDATION.md#2-platform-matrix).

## Downloads

[Download the latest release](https://github.com/quaternion7/YALIS/releases/latest)
and follow the verification instructions in the release notes.

- **Windows x64** · Run the `-setup.exe` installer and open YALIS from Start.
- **Linux x86-64** · Extract the `.tar.gz` archive and run `./setup` as your
  desktop user. Check [input permissions](docs/INSTALL.md#linux-input-permissions)
  before connecting.

Official desktop builds check for updates when you open the app, at most once
a day. You can turn checks off in Settings. YALIS asks before downloading and
again before installing. See [release verification](docs/RELEASE.md#desktop-update-channel).

## Manual

Start with the [YALIS manual on the wiki](https://github.com/quaternion7/YALIS/wiki) for installation, pairing
your first two computers, shortcuts and audio setup. The
[first connection guide](docs/DESKTOP.md#first-connection) is also in this repository.

## Help and feedback

Use [GitHub Issues](https://github.com/quaternion7/YALIS/issues) for bug reports and feature requests. For a
bug, include the YALIS version and OS on each device, which one was the host,
what you did, and what you expected to happen. For intermittent problems, the
local time of the incident and a short log excerpt from each end are especially
helpful.

## Development and contributions

See [Development and contributions on the wiki](https://github.com/quaternion7/YALIS/wiki/Development-and-contributions)
for contributor setup, testing and how to propose a change.

## Technical details

Each trusted client has its own authenticated QUIC connection to the host.
Reliable streams carry key and button events in order. Datagrams carry fresh
input state so a delayed release can catch up without replaying a keypress.
Each destination uses its own keyboard layout and repeat settings.
[Input protocol](docs/PROTOCOL.md)

Linux needs a systemd user session and access to `/dev/uinput`. See the
[desktop requirements](docs/INSTALL.md), [build from source](docs/BUILD.md),
or [build and sideload the experimental Android client](android/README.md).

## License

[MIT](LICENSE). Third-party components retain their own licenses.

## Support my work

If YALIS has earned a place on your desk, you can [buy me a coffee on Ko-fi](https://ko-fi.com/quaternion7).
