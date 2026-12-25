#!/usr/bin/env bash
# Update the existing user installation, preserving identity and startup choices.
set -euo pipefail
check_only=false
if [[ "${1:-}" == "--check" && $# -eq 1 ]]; then
    check_only=true
elif [[ $# -ne 0 ]]; then
    echo "Use update-linux-user.sh [--check]" >&2
    exit 2
fi
package_dir="$(cd -- "$(dirname -- "$0")" && pwd)"
install_root="$HOME/.local/lib/yalis"
export YALIS_UPDATE_CHECK="$check_only"
export YALIS_UPDATE_PACKAGE="$package_dir" YALIS_UPDATE_ROOT="$install_root"
python3 - <<'PY'
import hashlib, json, os, shutil
from pathlib import Path
package = Path(os.environ['YALIS_UPDATE_PACKAGE'])
root = Path(os.environ['YALIS_UPDATE_ROOT'])
names = {'yalis', 'yalis-service', 'yalis-input-worker', 'yalis-audio-worker', 'update-linux-user.sh'}
manifest = json.loads((package/'manifest.json').read_text())
if (manifest.get('schema'), manifest.get('project'), manifest.get('platform')) != (1, 'YALIS', 'linux'):
    raise SystemExit('Unrecognized YALIS Linux package')
if set(manifest['files']) != names:
    raise SystemExit('Unexpected package contents')
if not (root/'yalis-service').is_file() or root.is_symlink() or root.stat().st_uid != os.getuid():
    raise SystemExit('Expected the existing user-owned YALIS runtime')
for name, digest in manifest['files'].items():
    source = package/name
    if source.is_symlink() or hashlib.sha256(source.read_bytes()).hexdigest() != digest:
        raise SystemExit(f'Package hash mismatch: {name}')
if os.environ['YALIS_UPDATE_CHECK'] == 'true':
    print('YALIS Linux package and existing runtime validated; no changes made.')
    raise SystemExit(0)
stage = root/'.staged'
stage.mkdir(exist_ok=True)
for name in names - {'update-linux-user.sh'}:
    shutil.copy2(package/name, stage/name)
    (stage/name).chmod(0o755)
shutil.copy2(package/'manifest.json', stage/'manifest.json')
PY
$check_only && exit 0
unit="$(systemctl --user show yalis.service -p ExecStart --value)"
if [[ "$unit" != *"$install_root/yalis-service"* ]]; then
    echo 'Registered service uses another runtime; update refused.' >&2
    exit 1
fi
was_running=false
was_tray=false
was_ui=false
stopped=false
replaced=false
systemctl --user is-active --quiet yalis.service && was_running=true
systemctl --user is-active --quiet yalis-tray.service && was_tray=true
ui_pids=()
for process in /proc/[0-9]*; do
    if [[ "$(readlink "$process/exe" 2>/dev/null || true)" == "$install_root/yalis" ]]; then
        ui_pids+=("${process##*/}")
        was_ui=true
    fi
done
restore_ui() {
    if $was_tray; then
        systemctl --user start yalis-tray.service
    elif $was_ui; then
        for pid in "${ui_pids[@]}"; do kill -0 "$pid" 2>/dev/null && return 0; done
        # Keep the tray outside a remote updater's process group. Starting the
        # existing unit does not enable login startup or change preferences.
        systemctl --user start yalis-tray.service
    fi
}
mkdir -p "$install_root/.rollback"
# Finish all backup copies before stopping a working service or replacing files.
for name in yalis yalis-service yalis-input-worker yalis-audio-worker; do
    if [[ -f "$install_root/$name" ]]; then
        cp -p "$install_root/$name" "$install_root/.rollback/$name"
    else
        rm -f "$install_root/.rollback/$name"
    fi
done
had_manifest=false
if [[ -f "$install_root/manifest.json" ]]; then
    had_manifest=true
    cp -p "$install_root/manifest.json" "$install_root/.rollback/manifest.json"
else
    rm -f "$install_root/.rollback/manifest.json"
fi
recover() {
    code=$?
    trap - ERR
    set +e
    if $replaced; then
        systemctl --user stop yalis.service
        for name in yalis yalis-service yalis-input-worker yalis-audio-worker; do
            if [[ -f "$install_root/.rollback/$name" ]]; then
                cp -p "$install_root/.rollback/$name" "$install_root/.staged/$name" &&
                    mv -f "$install_root/.staged/$name" "$install_root/$name"
            else
                rm -f "$install_root/$name"
            fi
        done
        if $had_manifest; then
            cp -p "$install_root/.rollback/manifest.json" "$install_root/manifest.json"
        else
            rm -f "$install_root/manifest.json"
        fi
    fi
    if $stopped; then
        if $was_running; then systemctl --user start yalis.service; fi
        restore_ui
    fi
    echo 'Update failed; previous runtime retained/restored. Inspect service status.' >&2
    exit "$code"
}
trap recover ERR
systemctl --user stop yalis.service yalis-tray.service
stopped=true
for pid in "${ui_pids[@]}"; do kill "$pid" 2>/dev/null || true; done
for _ in {1..40}; do
    alive=false
    for pid in "${ui_pids[@]}"; do kill -0 "$pid" 2>/dev/null && alive=true; done
    $alive || break
    sleep .1
done
if $alive; then
    echo 'Owned UI exit unconfirmed; binaries were not changed.' >&2
    false
fi
# The user-session controller normally closes its audio child's lifetime pipe.
# Finish only an orphan from this exact installation before replacing helpers.
audio_pids=()
for process in /proc/[0-9]*; do
    if [[ "$(readlink "$process/exe" 2>/dev/null || true)" == "$install_root/yalis-audio-worker" ]]; then
        audio_pids+=("${process##*/}")
    fi
done
for pid in "${audio_pids[@]}"; do kill "$pid" 2>/dev/null || true; done
for _ in {1..40}; do
    audio_alive=false
    for pid in "${audio_pids[@]}"; do kill -0 "$pid" 2>/dev/null && audio_alive=true; done
    $audio_alive || break
    sleep .1
done
if $audio_alive; then
    echo 'Owned audio helper exit unconfirmed; binaries were not changed.' >&2
    false
fi
# A tray killed by systemd cannot run Rust destructors. Clean only marked audio
# modules so a first-version rollback cannot leave a ghost microphone behind.
python3 - <<'PY'
import subprocess
try:
    modules = subprocess.check_output(
        ['pactl', 'list', 'short', 'modules'], timeout=5, text=True)
    for line in reversed(modules.splitlines()):
        fields = line.split('\t', 3)
        if len(fields) < 3 or not fields[0].isdigit():
            continue
        module_id, name, args = fields[:3]
        expected = ((name == 'module-null-sink' and 'sink_name=yalis_audio_mic_sink ' in args) or
                    (name == 'module-remap-source' and 'source_name=yalis_host_microphone ' in args))
        if expected and 'yalis.audio.owner=yalis' in args:
            subprocess.run(['pactl', 'unload-module', module_id],
                           timeout=5, check=True)
except (OSError, ValueError, subprocess.SubprocessError):
    print('Audio module cleanup deferred; input update remains independent.')
PY
replaced=true
for name in yalis yalis-service yalis-input-worker yalis-audio-worker; do
    mv -f "$install_root/.staged/$name" "$install_root/$name"
done
mv -f "$install_root/.staged/manifest.json" "$install_root/manifest.json"
if $was_running; then systemctl --user start yalis.service; fi
trap - ERR
restore_ui
printf '%s\n' 'YALIS updated in place. One rollback retained; settings and identities preserved.'
