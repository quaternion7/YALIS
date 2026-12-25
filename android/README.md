# YALIS for Android

Experimental ARM64 client for Android 11 and later. Build and sideload it
manually. Official desktop release builds exclude the APK.

## Build on Linux x86-64

Use the pinned Rust toolchain with the `aarch64-linux-android` target, JDK 17,
Android SDK platform/build tools 34, and NDK 28.2.13676358. From a Git checkout
run `tools/build-android.sh`. Set `YALIS_ANDROID_SDK`, `YALIS_ANDROID_NDK` or
`YALIS_ANDROID_JAVA` to override the local defaults. The pinned Gradle wrapper
downloads dependencies on first use. The script runs unit tests and lint, then
writes a locally debug-signed APK to `.local/package/android/YALIS.apk`.

## Connect a phone

1. Sideload the APK and open YALIS. Enable **Wireless debugging** in Android
   Developer options. In YALIS choose **Pair this phone** and allow notifications.
2. In Wireless debugging, choose **Pair device with pairing code**. Leave the
   dialog open and enter the code through the YALIS notification. This pairs the
   app on the phone, so a paired computer is unnecessary for normal use.
3. Enter the Host address and its public certificate. Copy the phone's public
   certificate into its device entry on the Host. Use multi-device mode for a
   multi-peer Host. Tap **Start**. A connected phone begins in standby.
4. **Stop** releases input and stops the connection. After a reboot, re-enable
   Wireless debugging if needed and start the helper again. Firmware and Wi-Fi
   changes can affect activation and background operation.

**Keep screen awake while connected** also applies in standby. Overlay
permission helps the hold work while other apps are visible. The power button
still locks the phone. Screen-edge switching depends on overlay access and
pointer events available at the chosen edge.

## Audio and compatibility

Phone output and Host microphone return have independent toggles. Enable the
corresponding route on the Host. Sharing phone output redirects eligible local
playback. For microphone return, choose an installed app under **Microphone
app**, wait for the audio route, then start recording in that app. This routes
to the selected app's UID; it does not register a system-wide headset.

Protected media, call audio, pointer behavior at system bars and recovery after
sleep vary by device. Test the workflows you need before relying on them.
See [upstream components and licenses](THIRD_PARTY.md).
