# X11 tray proof

Small native XEmbed probe, not the configuration application. Uses x11rb;
no bridge daemon, input injection, grabs, or focus requests.

```sh
cargo run -p yalis-x11-tray-probe -- --info
cargo run -p yalis-x11-tray-probe -- --inspect
timeout --kill-after=1s 8s target/debug/yalis-x11-tray-probe --embed-proof
```

Default/`--info` creates no X11 connection or window. `--inspect` reads only the
tray selection owner and its class/name. `--embed-proof` creates one temporary
icon, requests docking, and allows five seconds for XEmbed notification,
reparenting, a viewable window, and repaint. It checks that keyboard focus stayed
unchanged and removes its own resources. Other platforms reject native modes.

References: [system tray protocol](https://specifications.freedesktop.org/systemtray/latest/),
[XEmbed](https://specifications.freedesktop.org/xembed/latest/),
[x11rb 0.13.2](https://docs.rs/x11rb/0.13.2/x11rb/).
