#!/bin/bash
# Use a dedicated Linux build machine. Stage only executables for the VM.
set -euo pipefail
[[ $# == 1 && $1 == /* && ! -e $1 ]] || { echo "Supply a new absolute directory" >&2; exit 2; }
out=$1
cd "$(dirname -- "${BASH_SOURCE[0]}")/../.."
mkdir -m700 "$out"
export CARGO_BUILD_JOBS=1 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
cargo test --locked --no-run --message-format=json -p yalis-linux-input -p yalis-desktop -p yalis-audio \
    --features yalis-desktop/wayland-ui | python3 -c '
import json, os, shutil, sys
tests = {"yalis": "desktop-tests", "multi_host": "host-tests", "yalis_linux_input": "input-tests", "yalis_audio": "audio-tests"}
for line in sys.stdin:
    msg = json.loads(line)
    if msg["reason"] == "compiler-message":
        print(msg["message"]["rendered"], file=sys.stderr)
    if msg["reason"] != "compiler-artifact" or not msg.get("executable"):
        continue
    name = msg["target"]["name"]
    target = tests.get(name) if msg["profile"]["test"] else None
    if target:
        shutil.copy(msg["executable"], os.path.join(sys.argv[1], target))
' "$out"
# Cargo only builds standalone binaries required by integration tests during test.
cargo build --locked --bins -p yalis-linux-input -p yalis-desktop -p yalis-audio \
    --features yalis-desktop/wayland-ui
target=$(cargo metadata --no-deps --format-version 1 | python3 -c 'import json,sys;print(json.load(sys.stdin)["target_directory"])')
for f in yalis yalis-service yalis-input-worker yalis-audio-worker; do install -m755 "$target/debug/$f" "$out/"; done
for f in desktop-tests host-tests input-tests audio-tests; do test -x "$out/$f"; done
install -m755 tools/install-linux-user.sh "$out/setup"
install -m644 assets/branding/dark/yalis-48.png "$out/yalis.png"
