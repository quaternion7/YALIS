#!/usr/bin/env bash
set -euo pipefail
root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
sdk=${YALIS_ANDROID_SDK:-"$HOME/Android/Sdk"}
ndk=${YALIS_ANDROID_NDK:-"$sdk/ndk/28.2.13676358"}
java=${YALIS_ANDROID_JAVA:-/usr/lib/jvm/java-17-openjdk}
clang="$ndk/toolchains/llvm/prebuilt/linux-x86_64/bin"
test -x "$clang/aarch64-linux-android30-clang" || { echo 'Set YALIS_ANDROID_NDK to an installed NDK.' >&2; exit 1; }
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$clang/aarch64-linux-android30-clang"
export CC_aarch64_linux_android="$clang/aarch64-linux-android30-clang"
export CXX_aarch64_linux_android="$clang/aarch64-linux-android30-clang++"
export AR_aarch64_linux_android="$clang/llvm-ar"
export ANDROID_NDK_HOME="$ndk" ANDROID_PLATFORM=android-30 ANDROID_STL=c++_static
export CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-2}
cd "$root"
# JNI .so is page-aligned for Android devices with 16 KiB pages.
RUSTFLAGS="${RUSTFLAGS:-} -C link-arg=-Wl,-z,max-page-size=16384" cargo build --locked --release --target aarch64-linux-android -p yalis-android
mkdir -p android/app/build/rust-jni/arm64-v8a
cp target/aarch64-linux-android/release/libyalis_android.so android/app/build/rust-jni/arm64-v8a/
# App-owned media process: shared QUIC/Opus engine, no CPAL/Oboe or input backend.
RUSTFLAGS="${RUSTFLAGS:-} -C link-arg=-Wl,-z,max-page-size=16384" cargo build --locked --release --target aarch64-linux-android -p yalis-audio --no-default-features --bin yalis-audio-worker
cp target/aarch64-linux-android/release/yalis-audio-worker android/app/build/rust-jni/arm64-v8a/libyalis_audio_worker.so
ANDROID_HOME="$sdk" ANDROID_SDK_ROOT="$sdk" JAVA_HOME="$java" android/gradlew -p android --no-daemon --console=plain testDebugUnitTest lintDebug assembleDebug
mkdir -p .local/package/android
cp android/app/build/outputs/apk/debug/app-debug.apk .local/package/android/YALIS.apk
python3 - <<'PY'
import hashlib, json, pathlib, subprocess
root = pathlib.Path('.local/package/android')
manifest = {
    'revision': subprocess.check_output(['git', 'rev-parse', 'HEAD'], text=True).strip(),
    'source_dirty': bool(subprocess.check_output(['git', 'status', '--porcelain', '--untracked-files=normal'], text=True).strip()),
    'apk_sha256': hashlib.sha256((root / 'YALIS.apk').read_bytes()).hexdigest(),
    'abi': 'arm64-v8a', 'min_android_api': 30, 'signing': 'local debug key',
}
(root / 'manifest.json').write_text(json.dumps(manifest, indent=2) + '\n', newline='\n')
PY
