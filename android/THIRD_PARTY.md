# Android dependency provenance

YALIS is [MIT licensed](../LICENSE). The components below retain their own licenses.

- UHID CREATE2/INPUT2 packet construction in `UhidDevice.java` is adapted from
  Genymobile scrcpy **v5.0.1**, `server/src/main/java/com/genymobile/scrcpy/control/UhidManager.java`.
  Upstream: <https://github.com/Genymobile/scrcpy/tree/v5.0.1>.
  Copyright (C) Genymobile. Apache License 2.0; retained in
  `licenses/scrcpy-Apache-2.0.txt`. Changes: one default-display device per
  instance, bounded packet validation, strict partial-write handling; no video,
  audio, hidden Android display APIs, or upstream server/network stack.
- Clipboard-only shell context initialization in `ClipboardAccess.java` adapts
  Genymobile scrcpy **v5.0.1** `FakeContext.java`, `Workarounds.java` and
  `wrappers/ClipboardManager.java`; Copyright (C) Genymobile, Apache-2.0.
  Same retained license above. Changes: plain text only, explicit requests,
  strict UTF-8/256 KiB bounds, no content-provider/listener access, independent
  process/socket/watchdog and focused-window checks. No clipboard contents,
  window names or coordinates are written to diagnostics.
- Gradle wrapper **8.6**: standard Gradle wrapper, Apache-2.0; distribution SHA-256
  is pinned in `gradle/wrapper/gradle-wrapper.properties`.
- `ShellAudioContext.java` and the REMOTE_SUBMIX adapter in `AudioAccess.java`
  adapt scrcpy **v5.0.1** `FakeContext.java`, `Workarounds.java`,
  `audio/AudioDirectCapture.java` and `audio/AudioPlaybackCapture.java`;
  Copyright (C) Genymobile, Apache-2.0, retained license above. Changes: separate
  authenticated capture-only shell process, fixed stereo 48 kHz PCM, app lease
  and progress watchdog, YALIS QUIC/Opus transport rather than scrcpy transport.
  The experimental app-UID injection adapter invokes Android 13 AudioPolicy
  APIs following AOSP VirtualAudioSession's recorder-loopback approach; it does
  not implement an audio HAL or emulate a selectable headset.
  <https://github.com/Genymobile/scrcpy/tree/v5.0.1/server/src/main/java/com/genymobile/scrcpy/audio>.
  <https://github.com/aosp-mirror/platform_frameworks_base/blob/android13-release/core/java/android/companion/virtual/audio/VirtualAudioSession.java>.
- Notification-reply pairing follows Android's public RemoteInput workflow,
  also used by Shizuku's `AdbPairingService`. This reuses the platform workflow
  with LibADB; no Shizuku manager/service dependency is packaged.
  <https://developer.android.com/develop/ui/compose/notifications/create-notification#reply-action>.
- LibADB Android **3.1.1**: upstream ADB, TLS and wireless pairing implementation.
  <https://github.com/MuntashirAkon/libadb-android>. Dual GPL-3.0-or-later OR
  Apache-2.0. Integration uses its Apache-2.0 option; this does not determine
  YALIS's license. Transitive SPAKE2-Java has LGPL-2.1-or-later components:
  retain its license/source/relinking obligations before distribution.
- Conscrypt Android **2.5.3**: TLS provider, Apache-2.0 with upstream notices.
- Bouncy Castle PKIX/provider **1.81**: certificate creation for the local ADB
  identity, upstream Bouncy Castle license.
- Shared Rust transport/runtime dependencies remain recorded by `Cargo.lock`.
  JNI **0.21.1** supplies the Java boundary; no custom ADB, QUIC or crypto protocol.

The debug APK is an internal test candidate. Release distribution requires the
complete resolved dependency notice/source bundle and explicit signing/release
decisions. Debug-signing keys and app-private identities are never committed.
