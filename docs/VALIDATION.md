# Validation and network fault plan

Use these cases to evaluate a build. A listed case is an acceptance criterion.

## 1. Evidence layers

| Layer | Proves | Does not prove |
| --- | --- | --- |
| Deterministic protocol model | Reconciliation invariants and exact traces under controlled ordering/time | Real transport timing, native repeat, driver behavior |
| Real Quinn integration | Both channels, retransmission, queues, scheduling, encryption, and recovery | OS input fidelity or installer correctness |
| Real OS input | Native repeat, physical mapping, system keys, mouse behavior, actual cleanup | A different OS/backend combination not exercised |
| Installed-package test | Installation, permissions, services, startup, upgrade, and uninstall | A clean build or fake service alone is insufficient |

Keep generated evidence outside tracked source by default, under `artifacts/`.
Reports and test data are English. Production diagnostics do not record typed
characters or raw input streams by default. Detailed traces use synthetic input.

## 2. Platform matrix

Windows, Linux X11 and KDE Plasma with XWayland target both roles. Android
remains experimental. The 2026-12-25 LAN checks paired a Windows PC with
one disposable Linux guest at a time. Earlier [offline VM checks](../tools/desktop-vm/README.md)
cover additional desktop features.

| Host | Client | Input evidence |
| --- | --- | --- |
| Windows | Linux X11 | Prior physical daily use. LAN check with a synthetic Windows source, F12 return and Linux virtual input observed through evdev. |
| Windows | Plasma Wayland | Same LAN check with Ctrl + corner return on a Plasma 5 seat. A separate VM test covered delivery to a Wayland app. |
| Linux X11 | Windows | Xvfb with XTest for Ctrl + corner. Linux service switched a synthetic keyboard and mouse to the Windows translation backend and back. |
| Plasma Wayland | Windows | Same reverse path, with Ctrl + corner through KWin using the guest's evdev seat. |
| Windows | Windows | Experimental receiver. Test input, recovery and desktop transitions separately. |

The test relayed authenticated QUIC datagrams over a single scoped UDP port.
Both Linux Hosts verified the inactive local route stayed silent during remote
input and the exclusive grab was released on exit. Windows used generated
Host events and a Client observer in place of final OS injection. Recheck
physical capture, application delivery, Windows corners, elevated applications
and device removal on the packaged builds.

Audio workers exchanged generated tones over the LAN. With Windows as Host,
Linux output and the Linux virtual microphone worked simultaneously. With
Windows as Client, an independent recording app read the Host tone from
VB-CABLE. Windows WASAPI loopback reached both Linux playback channels in
a separate run to avoid feeding the cable back to itself. VoiceMeeter pair
discovery passed. Mixer routing is unverified. No driver ships with YALIS.

The longer X11 repeat had no playout gaps. During the Plasma repeat, the
Windows receiver saw a 610 ms gap between microphone packets. In the reverse
stream, Windows skipped 24 source frames and the guest counted 28 playout
gaps. QUIC reported no packet loss. These counters cannot isolate the PC,
relay or guest as the cause. Check sustained duplex audio with a physical
headset and the normal desktop controls separately.

Test Windows 10 22H2 and Windows 11 separately where support is claimed. Linux
desktop proof includes the actual i3/Polybar X11 tray, not only a generic desktop
environment with StatusNotifier support. A successful Plasma run does not
establish support for other Wayland compositors.

## 3. Measurements and acceptance targets

Measure physical capture, record creation, application send/receive, backend
acceptance, and OS-observed input separately. A successful API call or QUIC ACK
is not proof that an application received the intended input.

Use receiver-local clocks for injection and cleanup measurements. For a one-way
cross-machine latency claim, report clock-offset uncertainty or an independently
calibrated measurement method. Do not subtract unrelated monotonic clocks.
Report p50, p95, p99, maximum, sample count, explicit faults, lost/duplicate
discrete transitions, queue bounds, CPU, and memory. Count faulted sessions in
availability results; do not discard them to improve percentiles.

Initial engineering targets, subject to real measurements:

| Condition | Acceptance target |
| --- | --- |
| Healthy wired LAN, per-direction delay <= 2 ms, no injected loss | Capture-to-OS-observed transition p99 <= 10 ms, with measurement uncertainty stated |
| Valid fresh release snapshot already received | Matching injected lifetime released p99 <= 5 ms |
| Stream application delivery gated; datagrams healthy at <= 5 ms one-way | Source release-to-OS release p99 <= 20 ms |
| No new valid capture-backed freshness replies | Owned state released by the 250 ms lease deadline plus 20 ms cleanup budget, within the supported scheduling model |
| 10,000 comfortably short taps and mixed input in a healthy session | Zero missing or duplicate discrete transitions; zero spurious repeats for taps whose timing stays safely below the configured repeat threshold |
| Service/backend failure | Host becomes usable and remote owned state is cleared within the independently verified cleanup bound |

These are gates to measure, not claims already achieved. A permanently stalled
OS or driver cannot be given a userspace hard real-time guarantee.

Windows scheduling regressions must distinguish normal service latency from
post-expiry release timing. Cover a 27 ms native/model delay, a reply received
before its 40 ms deadline but consumed afterward, a truly late reply, the 60 ms
caller/batch boundary, and a backend return after capture expiry. Confirm
process death while pumping sent messages before parent rescue. None of those
checks alone proves frozen native-key release within the cleanup target.

On 2026-12-25 a Windows model Guardian on private pipes delayed an empty
reply by 594 ms. With no owned input, the poll completed in 595 ms and the
next poll in 0.25 ms. An 805 ms delay retired the model after 752 ms.
Separate regression tests kept the 500 ms deadline on motion, held keys,
held buttons and releases. These checks simulate scheduling delay without
injecting input or saturating the CPU.

Service recovery must be checked in the normal application: terminate only the
owned guardian, require fresh matching-helper cleanup evidence, and verify a
new helper/Host attachment with the same service/UI and no manual Connect.
This no-hold case does not certify native held-key cleanup under a frozen OS.
Saturate a destination reader queue: it must wait without losing/reordering
history or blocking the independent control reader. Closed queues must name
their lane. An integrated XI2 observer must survive device recreation and compare
actual source motion count/fingerprint; late controller evidence is not a pass.

Use 200 ms initial delay / 35 repeats per second as one regression fixture,
alongside other OS settings and destination-local overrides on both OSes. Once
repeat is active, an interval is about 29 ms in this fixture: a sub-200 ms recovery
target alone is insufficient.
Do not demand zero extra characters for arbitrary release timing/jitter; verify
the release bound and record the resulting destination-local repeats instead.
Already emitted repeats must never be "corrected" by sending Backspace or other text.

## 4. Fault injection methodology

Use two distinct fault mechanisms and label their evidence:

1. A deterministic message/time simulator for protocol tests. A supposedly
   reliable path may be delayed/duplicated but eventually delivers within a
   case's stated budget; permanent missing history is an explicit fault case.
2. A real QUIC test link with packet impairment below the QUIC layer, using a
   dedicated test namespace/link/proxy or equivalent isolated Windows setup.
   Apply delay, jitter, loss, duplication, and reordering in each direction.

The control stream, input stream, and DATAGRAM frames share an encrypted QUIC
connection. Ordinary port-based packet filters cannot identify a particular
application message type. For a stream-only stall, gate the application stream
reader while continuing datagram/probe processing. Label that case as an
application delivery fault; do not describe it as selective on-wire stream loss.
Run packet-loss tests separately to exercise real QUIC recovery and congestion.

Do not impair the operator's actual LAN, keyboard, services, or desktop merely
to execute a test plan. Real-device fault tests need a contained setup and a
local recovery path that is proven before exclusive input capture is exercised.

### Network profiles

| Profile | Impairment | Required observation |
| --- | --- | --- |
| N-001 | Healthy wired reference | Meets healthy latency and transition targets |
| N-002 | Bounded impairment: <= 5 ms one-way delay; drop up to two consecutive 10 ms state intervals; duplicate and reorder packets within 20 ms | No silent loss/duplicates; report any historical-context fault even if freshness/gap budgets remain satisfied |
| N-003 | Independent random loss of 1%, 5%, and 10%, jitter, and duplication; fixed reported seeds | Report latency, recovery, and explicit fault rates; no invented guarantee based only on average loss |
| N-004 | Blackouts of 20, 40, 80, 150, and 500 ms, swept across probe and repeat phases | Recover if all actual budgets remain satisfied; otherwise expire and fault predictably |
| N-005 | Host-to-client loss only, then client-to-host loss only | Probe/lease logic detects asymmetric loss; incoming input bytes alone do not prove freshness |
| N-006 | Input stream reader gated for 200 ms with datagrams healthy | RecentRecords repairs ordered history; snapshots accelerate release without waiting for stream recovery |
| N-007 | State datagrams lost with stream still delivering; then the reverse | Stream is not implicitly trusted as fresh state; unrepaired history or freshness expiry produces a visible fault |
| N-008 | Congestion/pacing or deliberate send-queue pressure | Current state is preferred over unsent obsolete snapshots; queues stay bounded; shared congestion is observable |
| N-009 | Severe reordering, duplicated stale states, old epochs, and a delayed train of heartbeat replies | No rollback, resurrection, or renewed lease from an expired probe |
| N-010 | Payload limit reduction, snapshot fragmentation, missing parts, and truncated messages | No IP-fragmentation assumption, partial-state release, oversized allocation, or silent key omission |

An envelope is defined by the actual maximum gaps and age observed, not the
label "LAN". Severe profiles may correctly produce an explicit fault rather
than complete input delivery. That failure must be reported, never relabeled
as successful loss-free recovery.

## 5. Required test cases

| ID | Case | Pass condition |
| --- | --- | --- |
| T-001 | One key and a configurable chord, held and rapidly repeated | Exactly one switch per activation; trigger is not typed at the new destination |
| T-002 | All four OS role combinations | Same application performs each role; observed input matches the supported contract |
| T-003 | Start automatically / connect automatically combinations | Options remain independent; every initial connection starts Local |
| T-004 | Manual disconnect, service stop, UI exit, crash restart | Explicit disconnect/stop is respected; UI exit does not kill the service; restart is Local |
| T-005 | Physical layout, left/right modifiers, dead keys, AltGr, extended and international keys | Destination OS layout/composition handles the original physical identities without character correction |
| T-006 | Destination-local repeat with different OS settings and custom delay/rate | Source repeats are absent from records; one repeat producer follows selected destination timing; no duplicate delay restart or missed-tick burst; release/fault cancels repeat before another tick |
| T-007 | Missing/delayed up, corrected by a fresh snapshot | One matching early release; delayed up is a bookkeeping operation only |
| T-008 | A complete short tap between snapshots | Exactly one tap survives even when both snapshots show empty state |
| T-009 | Identical records arriving through both channels | No additional OS down/up, mouse movement, wheel action, or repeat restart |
| T-010 | Press, release, and repress the same key before snapshot delivery | Old lifetime closes; new lifetime follows ordered history; an old up never releases the new lifetime |
| T-011 | Old snapshots and timestamps, wall-clock jumps, skewed clocks | Event order follows sequences; stale state cannot roll back or extend a lease |
| T-012 | Fresh probe echo versus a delayed heartbeat train | Only an unexpired receiver-issued probe grants validity; old replies never extend the deadline |
| T-013 | Unseen completed down with a missing up during catch-up | Fixed barrier waits for complete contiguous history; then one ordered batch or an explicit fault; no stale long hold |
| T-014 | Missing modifier record or an accelerated modifier/button release crossing unseen actions | Preserve ordered context; if it cannot be preserved after early release, fault rather than inject a differently modified character or gesture |
| T-015 | RouteOpen/commit/close overtakes input; keys/buttons held at switch | No dual delivery; old state clears; existing holds are suppressed until released; final history is drained or faulted explicitly |
| T-016 | Role change, reconnect, delayed packets, reused counters | New session is Local; old session/epoch traffic never injects input |
| T-017 | All N-001 through N-010 profiles | Correct transitions or explicit bounded failure; measurements and profile seeds are retained |
| T-018 | Service kill, source capture stall, client injection stall, input helper/desktop loss | Independent cleanup works; stale cached capture state cannot be certified by a healthy network thread |
| T-019 | SYN_DROPPED/capture overflow, conflicting records, queue and journal limits | Explicit fault; no fabricated recovery of unobservable short taps, unbounded allocation, or silent loss |
| T-020 | Mouse movement, drag, buttons, horizontal/vertical high-resolution wheel | Relative displacement and wheel sums are preserved; coalescing never crosses a discrete-input barrier |
| T-021 | Win/Super, Alt+Tab, Ctrl+Shift+Esc, Win+L, Ctrl+Alt+Del; keyboard/mouse inside elevated apps and login/lock/UAC desktops | Correct destination behavior and host suppression across privilege/desktop transitions; opening Task Manager alone does not prove privileged control; verify native support and existing policy independently |
| T-022 | Actual X11 tray, configuration window, and session restart | Functional tray/menu on i3/Polybar XEmbed; service remains independent of UI and X11 session lifecycle |
| T-023 | Clean install, upgrade, reboot, and uninstall on each advertised target | Package provisions dependencies/services/session helpers, preserves requested settings, and removes owned components cleanly |
| T-024 | Untrusted peer, version mismatch, 0-RTT replay, unauthorized local IPC | No remote capture/injection or privileged reconfiguration is allowed |
| T-025 | Backend/device capture loop and unrelated local input on the client | YALIS does not capture its own injected devices or release another physical device's held state |
| T-026 | Suspend/resume, device unplug/replug, and input path disappearance | Epoch is invalidated and returns Local; no automatic remote resume or reused held-state authority |
| T-027 | Fragmented full snapshot with several held keys/special usages | Only a complete, bounded snapshot is authoritative; no key is omitted due to compression or size |
| T-028 | Healthy sustained synthetic typing and high-rate mouse traffic | No missing/duplicate discrete events; latency and resource usage remain bounded and reported |

### Model invariants

Model tests must assert at least these properties after every step:

1. Each injected down belongs to a committed live epoch and an ordered record.
2. A duplicate record never changes OS state or counters twice.
3. A snapshot never advances history_seq or deletes pending unapplied records.
4. An injected lifetime absent from a newer valid snapshot is released once.
5. A closed_early lifetime remains closed until its historical up is resolved.
6. An up for one press_id never releases another press_id of the same key.
7. An unseen complete tap is not discarded as obsolete snapshot history.
8. Catch-up barriers are fixed; new snapshots cannot create infinite starvation.
9. Expired probes and partial snapshots never renew a lease.
10. A terminal epoch rejects all later input and never resumes itself.
11. Journal, pending map, transition queue, and snapshot assemblies remain bounded.
12. Failure reports distinguish preserved transitions from potentially incomplete input.
13. An action whose historical held context was invalidated by early release
    is never injected under a guessed context or repaired by reopening that press.

Use deterministic trace tests, generated interleavings, and malformed-input
tests. Include rapid same-key re-presses, modifiers around taps, multiple captured
devices, and old reliable records arriving after fast-path correction.

## 6. Requirement coverage

| Requirement | Mandatory cases |
| --- | --- |
| REQ-001 | T-002, T-016 |
| REQ-002 | T-001, T-015 |
| REQ-003 | T-004, T-018, T-023 |
| REQ-004 | T-003, T-004, T-023 |
| REQ-005 | T-003, T-016, T-026 |
| REQ-006 | T-017, T-028 |
| REQ-007 | T-005, T-021 |
| REQ-008 | T-006, T-007, T-013 |
| REQ-009 | T-007, T-010, T-015, T-018, T-025 |
| REQ-010 | T-014, T-020, T-028 |
| REQ-011 | T-021, T-023 |
| REQ-012 | T-022 |
| REQ-013 | T-023 |
| REQ-014 | T-009, T-017, T-024 |
| REQ-015 | T-007, T-008, T-009, T-010, T-013, T-014 |
| REQ-016 | T-011, T-012, T-018 |
| REQ-017 | T-013, T-019, T-027, T-028 |
| REQ-018 | T-002, T-017, T-018, T-021, T-023 |
| REQ-019 | Repository review, scope review, LF/English checks |
| REQ-020 | T-024 |

## 7. Stop/go gates

### Before accepting a platform backend

Pass destination-local repeat, physical identity, exclusive routing, independent
crash/stall cleanup, secure system-key behavior and installation tests. Windows
app-generated repeat is permitted under REQ-008; it does not relax any other gate.

### Before calling the protocol complete

Pass model invariants, codec vectors, randomized interleavings, real QUIC
impairment tests, and bounded-resource checks. Reconciliation cannot be approved
solely from a demonstration where the network never loses or reorders traffic.

### Before calling YALIS usable

Pass the actual Windows-to-Linux X11 workflow and the other claimed pairings,
including the actual tray and installed-package lifecycle. List unpassed cases
as unverified; a simulator, successful build, or upstream library feature does
not substitute for real-device evidence.
