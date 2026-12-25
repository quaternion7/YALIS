# Specification

The requirements describe the project goals. For the features available in
the first release, see [platform support](../README.md#platform-support).

The terms MUST, MUST NOT, SHOULD, and MAY express requirement strength.

## 1. Identity and scope

The Host owns the physical keyboard and mouse. YALIS routes them to one
destination at a time. Each client has its own trust record. The Host owns the
device order and the shared switch shortcut. See [multi-peer routing](MULTI_PEER.md).

## 2. Requirements

| ID | Requirement |
| --- | --- |
| REQ-001 | The same application supports host and client roles on Windows and Linux. A role change requires an idle, locally controlled state. |
| REQ-002 | One configurable keyboard key or chord switches keyboard and mouse together. It triggers once per physical activation, never once per repeat. |
| REQ-003 | Both roles run as services, independently of the configuration/tray process. |
| REQ-004 | Starting automatically and connecting automatically are separate persistent options. Manual disconnect must not be undone by background reconnect. |
| REQ-005 | Startup, service restart, a new connection, and reconnection begin with the host as the active destination. Automatic connection never automatically switches input. |
| REQ-006 | Input handling prioritizes low latency, reliable transitions, consistent held state, and bounded failure recovery. |
| REQ-007 | Forward physical key identities, including left/right modifiers and OS-exposed system keys. Do not translate characters or correct layouts. |
| REQ-008 | Key repeat is generated locally at the destination, by the OS or YALIS. Default to that destination user/session's OS delay/rate settings; an explicit destination-local delay/rate override is allowed. Filter source repeats; never forward or replay repeat ticks. |
| REQ-009 | Track keys and mouse buttons through distinct press lifetimes. Switching, disconnecting, or failing must not leave YALIS-owned input held indefinitely. |
| REQ-010 | Preserve mouse relative movement, buttons, vertical/horizontal wheel units, and their ordering relative to discrete input. |
| REQ-011 | Forward Windows system keys and retain keyboard/mouse control of elevated applications and login/lock/UAC desktops, including secure attention. Unsupported paths must be reported explicitly, never silently treated as passed. |
| REQ-012 | Linux Host and Client support target X11 with XEmbed and experimental KDE Plasma Wayland with XWayland. Verify the configuration window and tray on each. |
| REQ-013 | Deployment must be simple: one Windows installer and one Linux package per supported target, containing or declaring all required components. End users must not need a compiler or manual service/driver assembly. |
| REQ-014 | Use Rust and QUIC with reliable input history and independent, unreliable state datagrams. Reuse established transport and cryptographic libraries. |
| REQ-015 | Reconciliation must preserve unseen short taps, reject duplicates and stale epochs, and prevent an early-released press from being resurrected. |
| REQ-016 | Freshness checks must work without synchronized wall clocks and must reject delayed traffic as a means of extending a held-state lease. |
| REQ-017 | Keep queues and replay history bounded. A resource limit or unresolved input gap causes an explicit fault rather than silent event loss or indefinite replay. |
| REQ-018 | Fault tests must cover both the protocol model and real QUIC/OS behavior in all four host/client OS combinations. |
| REQ-019 | Add no unrequested product features. Repository content, UI, comments, diagnostics, and commits are English and use LF text files. |
| REQ-020 | Only explicitly trusted peers may exchange input; configuration and service IPC must enforce OS access controls. |
| REQ-021 | Use Windows input APIs and service/session helpers. No custom input drivers or driver forks; no input-driver dependency is selected for the pilot. Any proposed driver dependency requires a new explicit decision. |
| REQ-022 | Play subtle local connect/disconnect/successful-switch tones from the interactive tray. Persistent local controls enable/disable playback, select a sound pack, and set volume on this computer only, including while connected. Soft remains the default pack; 40% retains the original amplitude exactly, with a 0-100% range. New packs require user preview approval before deployment. Playback must never block or fault the input service. |
| REQ-023 | Provide destination-local mouse sensitivity and disable acceleration for YALIS input. The X11 pilot applies a flat libinput profile and adjustable speed to its own virtual mouse only, including after device recreation. Windows API injection currently shares OS mouse settings; per-YALIS control there remains an open platform requirement. Do not silently change unrelated physical devices or global Windows settings. |
| REQ-024 | Provide a collapsed Connection quality section with one response-delay graph, in milliseconds, lower is better, covering the last 60 seconds. Collect/update only while the configuration window is visible, with no persisted history or new network probes. Measure network and input-processing stalls; identify the value as a responsiveness estimate rather than physical key-to-screen latency. Diagnostics must never participate in input authority or recovery decisions. |
| REQ-025 | Explicitly armed diagnostic sessions may capture separate component timings in the background for up to 24 hours, independently of the visible graph. Use bounded rotating files and independent I/O; preserve input behavior and exclude input contents. A separate finite development observer may compare direct network RTT, traffic/errors, CPU and scheduling to distinguish network congestion from native/application stalls. |

| REQ-026 | Optional screen edge/corner switching, configured locally per computer. The default selection is Left edge on either role, requiring Ctrl; the former automatic role-based selection migrates to Left edge. The feature starts disabled. Users may choose another edge/corner and no key, Ctrl, Shift, Alt or Super. A local toggle allows holding the modifier before reaching the edge/corner. With the toggle off (default), press the modifier after arriving; with no modifier configured, arrival activates directly. For multiple devices, configure a separate target rule per device on the sending device. Reject duplicate enabled edge/key mappings; a corner takes priority over an overlapping edge. Send an immediate scoped target request, retrying the same identity every 100 ms for at most one second while still at the edge; focus/scope changes cancel it. Use the ordinary source-authoritative switch/cleanup handshake; reject stale focus requests. Android observes real mouse hover through focus-scoped two-pixel overlay strips, using confirmed modifier state and a short arrival guard; system bars may intercept top/bottom corners. Native Android Left/Ctrl held-arrival and stationary-tap checks passed. Rearm only after leaving the edge, preventing repeated switches or arrival bounce. |
| REQ-027 | Tray status dot is gray while disconnected, blue while connected without stable local input focus, and green on the connected peer currently receiving input. Switching/recovery does not imply local focus. |
| REQ-028 | A configurable local shortcut (default Ctrl+F12) explicitly fetches a nonfocused trusted device clipboard and pastes into the currently focused computer with the system Ctrl+V action. With one other eligible source it pastes directly; with several it opens a source picker under the pointer on the focused device. Freeze source, destination and focus generation for each request. No continuous clipboard synchronization. Stage one supports UTF-8 text and PNG images, bounded to 8 MiB encoded and 64 MiB decoded. On file-capable desktops, an absolute path to a single regular file or a copied file selection offers Paste path or Save file. Saving requires a destination chosen on the focused desktop. Stream up to 1 GiB in bounded chunks to a temporary sibling and commit only after complete receipt. Rich/custom formats remain deferred. Ctrl+V itself is excluded as a trigger to prevent a paste feedback loop. Cancel on route/window focus change, disconnect or timeout; wait for keys to be released before paste. |
| REQ-029 | Optional clipboard/edge work uses the interactive background tray agent on desktop and a separate optional UI worker on Android, outside graphics on Windows and outside native input callbacks. Use a separate lower-priority mutually authenticated QUIC stream and bounded acknowledged local mailboxes. Its failure/backpressure must not close input sharing or grant input freshness. Never log clipboard contents, file paths, keys or image pixels. |
| REQ-030 | A host may maintain multiple explicitly trusted client connections, with at most one input destination including Host. Standby connection, trust or readiness failures must not interrupt another active destination. Connection arrival/readiness alone never changes focus. |
| REQ-031 | Use stable device IDs, exact per-device certificate pins and role policy; never infer trust from address, label, list index or connection order. Reject duplicate active connections for one device and ambiguous reused IDs/pins. Import existing configuration explicitly, preserving identity and user preferences; no silent live migration. |
| REQ-032 | The main configurable switch binding, F12 by default, returns to the last-used available device on tap. Holding it opens a centered selector on the focused device, including Android; releasing the initial hold leaves it open. A second activation, Enter/keypad Enter or clicking a highlighted item confirms; 1–9 or F1–F9 selects the corresponding stable-order entry immediately. Holding the switch shortcut and pressing 1–9 or F1–F9 during the initial hold selects immediately without waiting for the selector. Tab/Shift+Tab and mouse hover highlight; Escape cancels. Host owns an editable stable device order visible in configuration and selectors on all connected devices; unavailable entries keep their indices and cannot receive focus. Global direct per-device shortcut bindings remain deferred. This supersedes the former stable-cycle policy. |
| REQ-033 | Scope handoff, backend progress and cleanup to the exact selection/connection generation. Preparation grants no input. Retire old possible authority before committing another destination, including after a lost commit acknowledgement. Duplicate/stale callbacks cannot act twice or resurrect a route. A-to-B switching must not leak input through Host or migrate pre-switch holds; existing history, freshness and independent-cleanup rules still apply. |
| REQ-034 | Optional audio routes carry client output to Host playback and Host microphone input to clients, independently of input focus/authority. Windows Host supports simultaneous Linux and Android output with separate per-device consent, endpoints, status and recovery. Linux exposes received mic as selectable `YALIS Host Microphone`; Android uses opt-in UID-targeted app injection, not a globally selectable headset. Audio controls live under each peer in Devices; Android owns its local target-app choice. New routes default Off. Preserve saved devices and consent; never change OS defaults or silently replace missing endpoints. Reuse the Rust/QUIC/Opus engine and independent media owners; recoverable device notifications must not end streams. Live capture tests require consent. Windows Clients capture output and can receive the microphone through an existing compatible virtual audio pair. Never install a driver or fall back to physical speakers for microphone delivery. Broader Android app and call compatibility is unproven. See [desktop controls](DESKTOP.md) and [Android setup](../android/README.md). |
| REQ-035 | A configurable Host-capture shortcut toggles all edge/corner rules on the currently focused device only. Initially unassigned. Persist that device's last master enabled state independently of its saved rules; default enabled preserves existing behavior. Consume one terminal-key press per activation and ignore repeats; keep ordinary input, F12 and clipboard routing working. Disable cancels pending edge requests; enable requires leaving/re-entering an occupied edge. Send an explicit desired state to the exact authenticated UI connection, acknowledge its persisted state, and discard duplicate actions. Negotiate support so older experimental Android builds retain their other features. Desktop sound settings govern the approved ascending On / descending Off cues; Android-local event sounds remain deferred. Successful-switch pitch follows the full stable selector order, including Host and unavailable slots: zero-based slot n uses 0.80 + 0.20*n. Startup, retries, transient routing and reconnect baselines produce no extra switch/toggle cues. |

### Explicit exclusions

No video, remote audio beyond the scoped REQ-034 routes,
continuous clipboard synchronization, directory transfer,
peer discovery, cloud accounts, relays, Internet traversal,
simultaneous bidirectional control, gamepads, touch, macros, layout correction,
or general Wayland compositor support. Direct per-device switch shortcuts remain deferred. Each host/client combination has its own native acceptance criteria.

An added input playout/jitter buffer is not selected. It would add baseline latency
and requires a separate decision supported by measurements.

## 3. Selected stack

| Layer | Selection |
| --- | --- |
| Core and desktop orchestration | Rust stable and Cargo; shared domain/protocol code with platform backends |
| Transport | Quinn over UDP, using Tokio and rustls; QUIC streams and QUIC DATAGRAM support are required |
| Input capture | Dedicated platform input threads; no blocking network, UI, or file work inside input callbacks |
| Linux input | Rust evdev bindings and uinput virtual keyboard/mouse devices |
| Windows APIs and services | Microsoft Windows bindings, low-level capture hooks, SendInput, and windows-service; privileged session/desktop helpers and SendSAS where permitted |
| Configuration | serde and TOML, with schema validation and atomic persistence |
| Desktop configuration UI | Small Rust desktop process; egui/eframe is the preferred candidate, subject to the tray proof gate |
| Tray | Native Windows notification area and an X11-compatible Linux backend; an SNI-only implementation is insufficient for the initial target |
| Service supervision | Windows Service Control Manager and Linux systemd |

Exact dependency versions are recorded in Cargo.lock. The Windows pilot uses
standard platform APIs plus a service with session helpers, without an input-driver
package. This is an implementation choice, not proof that reserved system keys,
secure desktops or cleanup already pass; those requirements remain acceptance gates.

## 4. Input semantics

### Physical identity and layout

The protocol identifies keys by HID usage page and usage, with explicit native
scancode mappings at each endpoint. The mapping preserves physical identity,
including extended keys, rather than the character produced by a layout.
The OS layout, dead keys, IME, lock state, and composition remain OS-owned.
Do not inject Unicode text or silently synchronize Caps Lock/Num Lock states.
Firmware-only keys that the OS never exposes cannot be forwarded.

An unmapped physical key is a nonfatal capability limitation, not corrupt input
history. Keep the connection alive, omit that key's Remote transitions/repeats,
and record bounded, deduplicated mapping diagnostics. Local delivery stays
native. An unsupported key held natively keeps a switch Local until that key
and the shortcut are released; a press omitted while Remote stays quarantined
until release after returning Local. Never manufacture a remote key identity.
Lost accepted history, expired authority and uncertain cleanup still revoke the
route. This policy does not claim an unsupported system key was forwarded.

Switch shortcuts require their configured modifiers exactly: Ctrl+F12 does not
activate a plain F12 switch. Normal input still preserves left/right identity.

The host must filter source auto-repeat and deduplicate repeated down reports
without removing a real release followed by a new press. Multiple captured
physical devices sharing a normalized key need physical ownership tracking so
one device's release does not release another device's still-held key.

### Destination-local repeat

Inject one initial down and one terminal up for each accepted press. Source
repeat notifications never enter protocol history. Linux uses X11/uinput native
repeat by default. Windows may generate repeated downs locally with SendInput,
using the destination interactive user's SPI_GETKEYBOARDDELAY and
SPI_GETKEYBOARDSPEED settings. Never read only the SYSTEM service profile and
mistake its settings for the destination user's. Windows speed values describe
an approximate OS rate; publish the effective timing in developer diagnostics.
Read system settings at session/route start and refresh them after changes;
apply updated timing to subsequent presses without restarting a current hold.
Do not write OS settings. Enabled accessibility modes that cannot be honored
must produce an explicit unsupported-path fault instead of an invented timing.

The optional destination-local repeat setting is `system` (default), or a
custom delay of 1..5000 ms and a rate of 1..1000 Hz. An absent field in existing
settings means `system`. A custom setting changes only YALIS remote input, never
physical local input or the user's OS configuration. A Linux override must not
run an application timer alongside X11 native repeat; implementation must first
prove one repeat producer for the destination device.

Repeat eligibility is local backend policy: modifiers, lock keys and secure
attention are not typematic. The latest repeatable key owns the repeat timer;
modifier presses must not restart its delay. Duplicate traffic cannot restart
or multiply timers. Terminal up, early snapshot release, switch, disconnect,
lease expiry or backend failure cancels the corresponding timer before further
repeat output. Drain pending releases and check expiry before servicing a repeat
deadline. A late scheduler wake emits at most one current repeat, never a burst
for missed deadlines. Repeats do not enter network history or extend freshness.

Network delay can change the held duration seen at the destination. YALIS cannot
retract emitted repeats or guarantee physical timing across an arbitrary outage.
Recovery preserves discrete history and stops stale holds; it does not stretch
old holds or reconstruct missed repeats. Backend and independent watchdog
cleanup requirements remain unchanged by allowing destination-local timers.

### Host capture and local input

The host must be able to observe the switch binding while input is remote and
prevent routed input from also acting on the host. Exclude YALIS virtual and
injected devices to prevent capture/injection loops.

Linux should capture the selected physical keyboard/mouse exclusively and route
them through YALIS-owned local uinput devices while local. This gives local and
remote routing explicit ownership and avoids unmatched physical-device downs
when capture changes. Local routing must remain OS-native and low latency.
The backend must make original devices usable on service failure.

Windows capture/suppression must be proven separately from injection. A virtual
keyboard on the receiver does not prove host suppression or secure-desktop
routing. User-session hooks alone are not an accepted proof of the full
system-key requirement.

Physical Ctrl+Alt+Del on a Windows Host may
remain local, open the host security desktop and safely disconnect YALIS,
releasing owned input. After returning to the ordinary desktop, recover
automatically with input Host while connection intent remains enabled.
Suppressing or forwarding that physical source combination is not required. This exception does not waive REQ-011 for
a Windows Client receiving input in elevated applications or secure desktops.

Windows Local mouse delivery may remain native, while YALIS observes button
lifetimes without injecting copies. Suppress mouse delivery at the shortcut
boundary and throughout Remote/preparation/recovery, preserving the same held
input policy. Remote motion uses unaccelerated relative counts; source cursor
coordinates or source acceleration must not distort destination movement.
Movement hooks are not Raw Input packet indices. Preserve movement before the
button/wheel transition in the same raw packet; unrelated OS input paths use
their captured callback order. Do not invent history gaps from neutral movement
notifications or assume the two movement feeds are one-to-one.

The Windows client must retain keyboard and mouse control when an elevated
application or a login/lock/UAC desktop is active. Opening a system application
with a shortcut does not prove control inside that application or across a
secure-desktop transition. Verify these paths independently, without changing
OS security policy to manufacture a passing result.

The client must release only YALIS-owned injected input. It must not clear keys
held by a user's unrelated local keyboard or interfere with unrelated devices.

### Windows scheduling budgets

Do not reuse the post-expiry cleanup budget as a normal Windows RPC deadline.
The guardian must reply within 500 ms for any input batch or while it owns
a key or mouse button. Only an empty poll with no owned input gets 750 ms.
Neither deadline introduces a delay when the reply is ready. The independent
reader stamps receipt. The caller may consume a timely reply later within
the original 1,000 ms private IPC and native batch budget.
There is no intentional playout delay and no retry of a partially sent frame or
an input batch whose native result is uncertain.

Process ownership, the capture gate and service/worker progress use a separate
2,000 ms scheduling-stall budget, measured from challenge issue time. An echo
cannot renew this budget from delayed arrival time. Exact guardian-exit
confirmation allows 1,000 ms; rescue still requires confirmed process death.
The core's held-input freshness remains 250 ms when its input loop is scheduled.
This is not a 250 ms native-release guarantee if that process or the OS itself
stalls: the independent Windows process watchdog now has the two-second bound.
A delayed return must never rearm an expired capture gate. Native release timing
under load remains an explicit acceptance gate.

The Windows service waits directly on the private pipe's completion event.
Only the interactive helper dispatches Windows messages during pipe waits,
at most one per deadline check. Both endpoints keep the original operation
deadline. Route preparation allows up to 1,000 ms and grants no input authority
before commit.

### Automatic recovery

An empty committed route may retain its epoch for up to two seconds without a
fresh snapshot, while injection stays paused after 250 ms. Only a new valid probe
echo restores authority. Held input still expires after 250 ms; bounded gap,
history, journal and queue checks remain in force. See
[the protocol grace rules](PROTOCOL.md#empty-route-hiccup-grace).

A recoverable route timeout must not tear down a healthy authenticated QUIC
connection or restart native helpers. Log the cause, release old input, finish
the old epoch's bounded recovery and automatically Prepare/Commit a fresh epoch
if the user still selected Remote. Discard input queued during failed-epoch
recovery and quarantine all physical holds until release. The switch shortcut
can cancel that recovery and select Host. Never replay old presses.

Actual connection loss, service restart, role change or manual Disconnect still
returns to Host; Remote intent is retained only within the same authenticated
connection. Native/backend failure, capture loss, malformed/conflicting history
and clock regression still require retirement, never blind continuation.

A recoverable native/session failure keeps the service, tray and connect intent
alive. The Windows service retries after 500 ms, retaining the old owner until
its exact process has exited and matching-PID cleanup evidence confirms injector
termination and mirrored release. Unconfirmed cleanup cannot authorize a second
injector. Independent destination readers apply bounded backpressure. The
20 ms post-detection cleanup target is distinct from process/IPC deadlines and
is not a hard real-time guarantee under CPU starvation.

### Switching while keys are held

The selected policy is **release on switch**, not transfer of existing holds.
Release the old destination's YALIS-owned keys/buttons. Keys/buttons physically
held at the switch boundary, including the switch chord, are suppressed until
their physical release; only new activations enter the new destination.
This prevents inherited modifiers and unintended drag transfer.

The trigger key's down/up must not be typed into the new destination. Modifier
prefixes may already have reached the old destination before a chord is
recognized; their release must be balanced. Backend validation must cover menu
activation and reserved combinations. Unavailable switch bindings must be
rejected explicitly rather than remapped silently.

## 5. Services, UI, and connection lifecycle

The service owns transport, input routing, credentials, and recovery. The
desktop process owns configuration and tray presentation. Closing the desktop
process must not stop a healthy service or disconnect an active session.

On Windows, a native per-session controller owns the tray and local event
sounds. The GPU-rendered configuration window runs in a supervised child
process. A renderer crash must leave the controller and input service alive;
an open window is recreated with bounded exponential backoff. A hidden failed
window is recreated when next opened. Reopening YALIS reuses the existing
controller/window and never starts another input service. Quit tray stops the
controller and its rendering child, without restarting either or the service.

Windows may require a session helper in addition to its service. Linux's tray
process runs in the user's desktop session (X11 or Plasma with XWayland);
the service must not depend on the tray
event loop or a hardcoded DISPLAY. Local IPC must authenticate the configuring
OS user and enforce access controls.

Persistent settings cover only role, configured peer endpoint/trust, switch
binding, destination-local repeat, start automatically, and connect automatically.
Internal protocol budgets are not additional UI features in this baseline.

When the installed local service is stopped, the configuration window provides
**Start service**. Manual activation is independent of **Start automatically**:
it starts the existing OS-managed service without enabling startup, changing
automatic connection, or restarting an already-running owner. The UI shows
startup progress and actionable failures. An absent service and a running but
unreachable service must not be presented as a stopped service.

- **Start automatically:** enable the service at boot and the desktop tray
  process at login. When disabled, both remain manually launchable.
- **Connect automatically:** when the service starts, arm the host listener or
  start the client's connection attempts. When disabled, await manual Connect.
- The host listens; the client dials the configured host. Only one trusted peer
  is active. There is no discovery or implicit trust-on-first-contact.
- After an involuntary network loss, reconnect may resume connection attempts
  if connection intent remains active. A new connection remains locally routed.
- Manual Disconnect clears connection intent and stays disconnected until an
  explicit Connect or a later service start governed by connect automatically.
- Service Stop stays stopped. A supervisor may recover an unexpected crash but
  must not reinterpret a deliberate stop as a crash.
- Changing role or peer identity ends the current session and keeps input local.

The tray presents local/remote destination, connection readiness, and faults,
with access to the requested settings and connection controls. No other tray
features are implied by this baseline.

## 6. Deployment contract

### Windows

One installer must provision the service, desktop/session components, and
uninstall entries. No input-driver package is part of this Windows API design.
Installation may require administrator rights; ordinary use must not require a
terminal or compiler. Normal target installations must not require test-signing
mode or disabling Secure Boot.

Any required OS policy change for secure attention must be identified and
disclosed; do not silently weaken unrelated OS policy. Upgrade and uninstall
must release owned input and stop only YALIS-owned components.

### Linux

The first package targets x86-64 Linux desktops. It installs user service
units, desktop/tray entry points and binaries. The administrator controls
access to the input device as described in the [installation guide](INSTALL.md).

Do not add a separate tray-bridge daemon merely to compensate for an incompatible
tray choice. The package must work with the initial desktop's actual tray.

### Supported targets and evidence

The first validation targets are x86-64 Windows 10 22H2, Windows 11, and Linux
X11. Packaging and API/service support for each must be verified, not inferred
from an SDK compiling. KDE Plasma Wayland Client support is experimental.
ARM desktop builds, macOS and other Wayland compositors are outside this release.

## 7. Delivery gates

1. Freeze this specification baseline. No runtime code is part of this step.
2. After implementation authorization, prove destination-local repeat, Windows
   host-side system-key suppression, receiver secure-desktop input and independent
   cleanup, Linux native repeat, and the actual X11 tray before substantial UI work.
3. Implement and test the deterministic protocol model and codec vectors.
4. Validate QUIC fault behavior, then real input in all four OS combinations.
5. Validate simple install, startup settings, upgrade, stop, and uninstall.

An unpassed backend gate is a documented blocker to that support claim, not
permission to silently narrow system keys, reliability or privileged access.

## 8. References

- [QUIC transport](https://www.rfc-editor.org/rfc/rfc9000.html)
- [QUIC DATAGRAM behavior](https://www.rfc-editor.org/rfc/rfc9221.html#section-5)
- [Quinn connection API](https://docs.rs/quinn/latest/quinn/struct.Connection.html)
- [Linux uinput](https://docs.kernel.org/input/uinput.html)
- [Windows interactive services](https://learn.microsoft.com/en-us/windows/win32/services/interactive-services)
- [Windows SendInput](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-sendinput)
- [Windows system repeat settings](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-systemparametersinfow)
- [Windows secure attention](https://learn.microsoft.com/en-us/windows/win32/api/sas/nf-sas-sendsas)

## Optional interactive desktop features

Local edge/clipboard preferences live with sound/mouse preferences and may be
edited while connected. Keep the tray running for these features; closing its
configuration window preserves them. Quitting the tray leaves input sharing
running, but stops desktop clipboard/edge integration. Only the active peer
requests a paste, and only the other peer serves it. Destination clipboard is
replaced intentionally; source clipboard remains unchanged. Text and image clipboard data stay in bounded memory and the OS clipboard. A file save stages only in the user-selected destination directory. X11 ownership is held by a persistent arboard instance.

Clipboard exchange uses the ordinary interactive desktop's clipboard. The paste
chord travels through the existing service-backed source/destination input path,
not a user-level UI injector. Only an idle current route can accept it. This
preserves the Windows helper's privileged input path; real elevated-target and
cross-machine clipboard acceptance remain separate tests. Clipboard exchange on
lock/UAC desktops is not claimed.

The second QUIC bidirectional stream is optional and capability-advertised.
Peers without it retain existing keyboard switching/input. Clipboard chunks
have offsets and bounded sizes; local polling acknowledges each incoming item
and deduplicates submitted commands. New connections invalidate old feature
queues. An incomplete, stale or invalid transfer must never trigger Ctrl+V.

Windows reserves F12 in RegisterHotKey. The clipboard shortcut therefore uses
an independent, dedicated low-level-hook message thread that only consumes
YALIS-marked destination events matching the configured chord. It performs no
IPC, logging, allocation, graphics or clipboard work in the hook callback.
Original physical events remain with the existing input owner. See Microsoft's
[RegisterHotKey documentation](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-registerhotkey).
