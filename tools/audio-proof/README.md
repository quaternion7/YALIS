# Isolated audio proof

Finite development harness for the shared `yalis-audio` engine. The normal app
uses the separate `yalis-audio-worker` helper; this harness is never deployed
with the app. Input authority stays independent.
No custom driver, codec, reliability protocol or cryptography.

## Build and safe checks

```sh
cargo test --locked -p yalis-audio -p yalis-audio-proof
cargo build --locked -p yalis-audio-proof
python3 tools/audio-proof/linux-virtual-mic.py
```

Tests send generated tones over actual loopback mTLS QUIC into metric-only
sinks. They neither capture nor play audio. They exercise stereo client output,
mono Host microphone format, pin rejection, loss/reorder/duplicate bounds and
receiver scheduler-stall flushing. No production identities are reused.

CPAL 0.18.2 supplies WASAPI adapters. Opus 0.4.0 supplies libopus bindings;
`opusic-sys` builds bundled Opus with CMake (including on Windows). CMake is a
build dependency, not an end-user dependency. Linux CPAL uses ALSA; the intended
Pulse/PipeWire monitor/source proof uses explicit PCM pipes instead.
Rubato 0.16.2 supplies asynchronous sinc resampling without its FFT dependencies.
Only this tool and Rubato are optimized in development builds so the DSP does
not turn a timing proof into an unoptimized-CPU benchmark.

## Explicit connections

Create one **private local** profile on each peer. Exchange only certificate.der;
never transfer private-key.p8, and never use the production YALIS profile.

```sh
yalis-audio-proof identity --profile /private/local/proof-profile
yalis-audio-proof devices
yalis-audio-proof listen --profile /private/host/profile \
  --peer-cert /public/client.der --bind 127.0.0.1:25192 --seconds 15
yalis-audio-proof connect --profile /private/client/profile \
  --peer-cert /public/host.der --peer 127.0.0.1:25192 --seconds 15
```

Default source is a quiet generated tone; default sink reports metrics only.
For LAN use, explicitly bind each local LAN address; the default bind is
loopback. A temporary Windows firewall rule, if required, must be scoped to
the proof port and peer IP and removed afterward. Input port 24192 is untouched.
Each process waits at most 30 seconds for its peer and runs 1–120 seconds.
After format negotiation, devices/codecs open and a second bounded QUIC-stream
barrier confirms both sides are media-ready. No media datagram is sent while a
peer is still initializing. Startup silence/discards have separate counters.
The default audio role is Host for `listen`, client for `connect`. `--role host`
or `--role client` separates audio direction from connection initiation: a
Windows Host can initiate to a Linux listener without opening a Windows inbound
firewall rule. This has no effect on production YALIS roles or connections.

Explicit sources: `tone`, `stdin` (48 kHz s16le PCM, mono Host/stereo client),
`mic:N` (selected CPAL input), `loopback:N` (selected Windows output monitor).
Explicit sinks: `stats`, `stdout` (PCM), `device:N` (selected output).
`default` may replace `N` for the currently selected OS device. Enumeration
reports resolved endpoint identity, default selection and native format without
opening a stream. WASAPI default handles are compared by resolved endpoint ID.
Device indices come from a fresh `devices` query. Hardware adapters require
48 kHz mono/stereo native format; unsupported formats fail without changing OS
settings. Sources/sinks open only after mTLS and format negotiation. JSON
diagnostics go to stderr; PCM alone goes to stdout. No audio files are saved.

**Capture/playback, virtual endpoints and firewall changes need a separate
concrete live-test approval.** Start with generated signals and isolated routes;
do not capture private app output or a live microphone without that approval.

## Linux virtual microphone

`linux-virtual-mic.py --execute` creates an isolated null sink and remapped
source. The source appears as **YALIS Host Microphone** in recording apps. Its
optional command must emit mono 48 kHz s16le on stdout (for example a proof
receiver with `--sink stdout`). It feeds that into the owned null sink. The
wrapper stops at its requested ≤120-second observation deadline, then performs
bounded cleanup of only its children and
unloads only module IDs it created. It never selects a new default device,
or mutes an existing device.

## Transport and limits

- Separate process, UDP endpoint, ALPN `yalis/audio/1`, mTLS leaf pins and
  congestion window. Input IPC, authority and connections are not shared.
- 48 kHz, 10 ms Opus frames. Stereo 96 kbit/s client output; mono 48 kbit/s Host
  mic. Unreliable QUIC datagrams, maximum 512 bytes; never retransmit old audio.
- Session nonce, sequence and fixed channel count; bounded reorder queue,
  30 ms startup cushion, up to three PLC frames then silence. Scheduler stalls
  flush/re-prime instead of replaying an old backlog. Each scheduler wake may
  process up to three due frames so coarse Windows timers do not discard
  ordinary short audio batches. Longer source backlogs are skipped. Callback rings retain
  complete PCM frames so overflow cannot shift stereo channels.
- Capture/playback callbacks use preallocated lock-free SPSC rings; no network,
  file I/O, allocation or logging inside callbacks. Worker queues are bounded.
- Native and stdin capture retain a 30 ms cushion before streaming real samples.
  Rubato bridges capture to sender time, and receiver time to native playback.
  Corrections ramp by at most 10 ppm per media frame and stay within +/-2,000 ppm.
  Native playback independently prefills 30 ms; underrun/stall recovery refills
  that cushion instead of starting on the very next packet. Callback rings are
  capped at 120 ms; capture older than 80 ms is trimmed after a stall, never by
  the gradual drift controller. Resampling and feedback run on workers.
- Playout slowly follows the remote sender's cadence too, with the same bounded
  correction, so peer clock skew cannot continually fill/drain the network queue.
  This is distinct from adapting jitter-buffer depth to changing network delay.
- Logs report RTT, QUIC loss/congestion, sequence gaps/late/duplicate packets,
  source tick skips, device errors, dropped/underrun samples and RMS/peak only.
  They contain no PCM, clipboard data or production secrets.
- Five-second and final reports include source/sink queue depth, applied ppm
  correction, underrun events, reprimes, maximum native callback gap and callback
  stalls. Applied correction is a control value, not a measured hardware-clock
  accuracy. Counter deltas identify whether a glitch occurred during that window.

Deterministic tests exercise two minutes of real capture/playback resampling at
both +/-800 ppm with 15.625 ms worker wakes, independent peer-clock skew at
+/-1,000 ppm, ten minutes of controller convergence and callback-stall recovery.
These run without audio devices. They do not prove physical-device performance.

The Linux stdout adapter still delegates playback timing to its Pulse/PipeWire
pipe consumer. Unlike native CPAL playback, it cannot observe a hardware callback
clock or guarantee a bounded downstream pipe/server backlog. A consumption-aware
Linux adapter and native long-duration measurement remain integration gates;
the simulated drift tests must not be presented as solving that entire path.

## Native desktop proof, separately approved

`linux-live-proof.py` defaults to a plan with no audio operations. With explicit
`--execute`, binary/profile/peer-certificate paths and a local bind address, it
creates an isolated stereo output and **YALIS Host Microphone**. It captures
only the generated output monitor and feeds it to the client sender; received
Host microphone PCM goes to the virtual source and a level-only meter. After
connection, the isolated output plays two seconds of quiet stereo tones for
Host playback. Real desktop audio is not captured by this proof.

The Windows counterpart explicitly chooses its source (`mic:default` or a
freshly enumerated named input) and sink (`device:default` or a named device's
fresh index). Native Host mic capture and audible tone playback require consent
before either process starts.
No PCM is saved. Metrics retain only RMS/peak/counts. The harness checks the
virtual source's actual display description and preserves OS defaults, stops
owned process groups, and removes owned module IDs.
