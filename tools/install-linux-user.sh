#!/usr/bin/env bash
# Per-user lifecycle for the Linux X11 bundle. Run setup from the unpacked archive.
set -Eeuo pipefail
umask 077
die() { printf 'YALIS: %s\n' "$*" >&2; exit 1; }
[[ $EUID != 0 ]] || die 'Run setup as the desktop user.'
action=${1:-install}
[[ $# -le 1 && $action =~ ^(install|rollback|uninstall)$ ]] || die 'Use setup [install|rollback|uninstall].'
source_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
root=$HOME/.local/lib/yalis
config=${XDG_CONFIG_HOME:-$HOME/.config}
data=${XDG_DATA_HOME:-$HOME/.local/share}
state=$config/yalis
units=$config/systemd/user
desktop=$data/applications/yalis.desktop
base_files=(yalis yalis-service yalis-input-worker yalis-audio-worker yalis.png setup BUILD)
files=("${base_files[@]}")
[[ -n ${XDG_RUNTIME_DIR:-} && -O $XDG_RUNTIME_DIR ]] || die 'Open a desktop login session first.'
exec 9>"$XDG_RUNTIME_DIR/yalis-setup.lock"
flock -n 9 || die 'Another setup is running.'
systemctl --user show-environment >/dev/null || die 'User service manager is unavailable.'

verify() {
    local dir=$1 file
    [[ -f $dir/SHA256SUMS && ! -L $dir/SHA256SUMS ]] || die 'Missing bundle checksums.'
    for file in "${files[@]}"; do
        [[ -f $dir/$file && ! -L $dir/$file ]] || die "Invalid package file: $file"
    done
    # Verify only the fixed payload and reject unknown names before following any path.
    if LC_ALL=C grep -qvE '^[0-9a-f]{64}  [A-Za-z0-9.-]+$' "$dir/SHA256SUMS"; then
        die 'Invalid checksum entry.'
    fi
    cmp -s <(printf '%s\n' "${files[@]}" | LC_ALL=C sort) \
        <(sed -nE 's/^[0-9a-f]{64}  ([A-Za-z0-9.-]+)$/\1/p' "$dir/SHA256SUMS" | LC_ALL=C sort) &&
        [[ $(wc -l < "$dir/SHA256SUMS") -eq ${#files[@]} ]] || die 'Invalid checksum inventory.'
    (cd "$dir" && sha256sum --strict --status --check SHA256SUMS) || die 'Bundle verification failed.'
}

# A link can select only one immutable, owned release directly beneath versions.
selected() {
    local link=$1 dest
    if [[ -L $root/$link ]]; then
        dest=$(readlink "$root/$link")
        [[ $dest =~ ^versions/[a-f0-9]{64}$ && -d $root/$dest && ! -L $root/$dest ]] ||
            die "Invalid $link release."
        printf '%s' "$dest"
    elif [[ -e $root/$link ]]; then die "Unrecognized $link entry."; fi
}
select_release() {
    ln -s -- "$2" "$work/link"
    mv -Tf -- "$work/link" "$root/$1"
}
remove_release() {
    local dest=$1
    [[ -n $dest ]] || return 0
    [[ $dest =~ ^versions/[a-f0-9]{64}$ && ! -L $root/$dest ]] || die 'Invalid release path.'
    local f
    if [[ -f $root/$dest/SHA256SUMS ]] && grep -qE '^[0-9a-f]{64}  THIRD-PARTY.txt$' "$root/$dest/SHA256SUMS"; then
        rm -f -- "$root/$dest/THIRD-PARTY.txt"
    fi
    for f in "${base_files[@]}" SHA256SUMS; do rm -f -- "$root/$dest/$f"; done
    rmdir --ignore-fail-on-non-empty -- "$root/$dest"
}

[[ ! -L $root && ! -L $root/versions ]] || die 'Installation directory is a link.'
if [[ -d $root && ! -f $root/.yalis-user-install ]]; then
    [[ -z $(ls -A -- "$root") ]] || die 'Existing unmanaged installation. Leave it intact and migrate it separately.'
fi
if [[ $action == uninstall && ! -d $root ]]; then exit 0; fi
old=$(selected current)
previous=$(selected previous)
if [[ $action == rollback ]]; then
    [[ -n $previous ]] || die 'No previous release.'
    source_dir=$root/$previous
fi
if [[ $action != uninstall ]]; then
    [[ ! -e $source_dir/THIRD-PARTY.txt ]] || files+=(THIRD-PARTY.txt)
    verify "$source_dir"
fi
mkdir -p "$root/versions" "$units" "$data/applications"
work=$(mktemp -d "$root/.setup.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT

# systemd and desktop-entry files use separate escaping rules for Exec arguments.
unit_arg() { local s=$1; s=${s//\\/\\\\}; s=${s//\"/\\\"}; s=${s//%/%%}; s=${s//\$/\$\$}; printf '"%s"' "$s"; }
desktop_arg() { local s=$1; s=${s//\\/\\\\}; s=${s//\"/\\\"}; s=${s//\$/\\\$}; s=${s//\`/\\\`}; s=${s//%/%%}; s=${s//\\/\\\\}; printf '"%s"' "$s"; }
for path in "$root" "$state"; do [[ $path != *$'\n'* && $path != *$'\r'* ]] || die 'Line breaks in installation paths are unsupported.'; done
cat > "$work/yalis.service" <<UNIT
[Unit]
Description=YALIS input service
[Service]
ExecStart=$(unit_arg "$root/current/yalis-service") --state $(unit_arg "$state")
UMask=0077
KillMode=control-group
[Install]
WantedBy=default.target
UNIT
cat > "$work/yalis-tray.service" <<UNIT
[Unit]
Description=YALIS system tray
[Service]
ExecStart=$(unit_arg "$root/current/yalis") --minimized
Restart=on-failure
RestartSec=2
[Install]
WantedBy=default.target
UNIT
cat > "$work/yalis.desktop" <<ENTRY
[Desktop Entry]
Type=Application
Name=YALIS
Exec=$(desktop_arg "$root/current/yalis")
Icon=$root/current/yalis.png
Terminal=false
Categories=Utility;
ENTRY
entries=("$units/yalis.service" "$units/yalis-tray.service" "$desktop")
for entry in "${entries[@]}"; do
    [[ ! -L $entry ]] || die "Registration is a link: $entry"
    if [[ -e $entry ]]; then
        [[ -f $root/.yalis-user-install ]] && cmp -s "$entry" "$work/${entry##*/}" ||
            die "Registration belongs to another install or was edited: $entry"
    fi
done

for unit in yalis.service yalis-tray.service; do
    registered=$(systemctl --user show -p FragmentPath --value "$unit")
    [[ -z $registered || $registered == "$units/$unit" ]] || die "Another unit owns $unit."
done

service=false; tray=false
systemctl --user is-active --quiet yalis.service && service=true
systemctl --user is-active --quiet yalis-tray.service && tray=true
owned_pids() {
    local process image
    [[ -n $old ]] || return 0
    for process in /proc/[0-9]*; do
        image=$(readlink "$process/exe" 2>/dev/null) || continue
        [[ $image == "$root/$old/$1" ]] && printf '%s\n' "${process##*/}"
    done
    return 0
}
stop_owners() {
    local name pid round
    if $tray; then systemctl --user stop yalis-tray.service || return 1; fi
    if $service; then systemctl --user stop yalis.service || return 1; fi
    for name in yalis yalis-audio-worker; do
        while read -r pid; do
            [[ $(readlink "/proc/$pid/exe" 2>/dev/null) == "$root/$old/$name" ]] && kill "$pid"
        done < <(owned_pids "$name")
        for round in {1..40}; do [[ -z $(owned_pids "$name") ]] && break; sleep .1; done
        [[ -z $(owned_pids "$name") ]] || return 1
    done
}
if [[ -n $(owned_pids yalis) ]]; then tray=true; fi
restore_running() {
    if $service; then
        systemctl --user start yalis.service || return 1
        if [[ ${1:-} == verify ]]; then
            local ready=false
            for _ in {1..30}; do
                "$root/current/yalis" --state "$state" --status >/dev/null 2>&1 && { ready=true; break; }
                sleep .1
            done
            "$ready" || return 1
        fi
    fi
    if $tray; then systemctl --user start yalis-tray.service || return 1; fi
}
if [[ $action == uninstall ]]; then
    stop_owners || { restore_running; die "Could not stop the current installation."; }
    systemctl --user disable yalis.service yalis-tray.service
    rm -f -- "${entries[@]}" "$root/current" "$root/previous"
    systemctl --user daemon-reload
    remove_release "$old"; [[ $old == "$previous" ]] || remove_release "$previous"
    rm -f -- "$root/.yalis-user-install"
    rm -rf -- "$work"; trap - EXIT
    rmdir --ignore-fail-on-non-empty -- "$root/versions" "$root"
    printf 'YALIS removed. Settings and trust preserved in %s\n' "$state"
    exit 0
fi

if [[ ! -e $state/settings.toml ]]; then
    [[ ! -e $state/certificate.der && ! -e $state/private-key.der ]] || die 'Incomplete existing identity; leaving it intact.'
    mkdir -p "$config" "$state"
    temp_state=$(mktemp -d "$state/.initialize.XXXXXXXX")
    if "$source_dir/yalis-service" --initialize "$temp_state/new"; then
        mv -- "$temp_state/new/"{certificate.der,private-key.der,settings.toml} "$state/"
    else rm -rf -- "$temp_state"; die 'Could not initialize identity.'; fi
    rm -rf -- "$temp_state"
fi
[[ -s $state/settings.toml && -s $state/private-key.der && -s $state/certificate.der ]] || die 'Incomplete configuration.'
digest=$(sha256sum < "$source_dir/SHA256SUMS"); dest=versions/${digest%% *}
[[ ! -L $root/$dest ]] || die 'Release directory is a link.'
if [[ ! -d $root/$dest ]]; then
    mkdir "$work/payload"
    for f in "${files[@]}" SHA256SUMS; do cp -p -- "$source_dir/$f" "$work/payload/$f"; done
    verify "$work/payload"
    mv -T -- "$work/payload" "$root/$dest"
else verify "$root/$dest"; fi

fresh=false; [[ -n $old ]] || fresh=true
undo() {
    local result=$?
    trap - ERR; set +e
    systemctl --user stop yalis-tray.service yalis.service 2>/dev/null
    if $fresh; then
        rm -f "$root/current" "$root/.yalis-user-install" "${entries[@]}"
    else select_release current "$old"; fi
    systemctl --user daemon-reload
    if ! $fresh; then restore_running; fi
    if [[ $dest != "$old" && $dest != "$previous" ]]; then remove_release "$dest"; fi
    exit "$result"
}
if [[ $old != "$dest" ]]; then
    if ! $fresh && $service; then
        rm -f -- "$state/update-intent.json"
        touch "$state/update-request"
        trap 'rm -f -- "$state/update-request" "$state/update-intent.json"; rm -rf -- "$work"' EXIT
    fi
    stop_owners || { restore_running; die "Could not stop the current installation."; }
    trap undo ERR
    select_release current "$dest"
fi
touch "$root/.yalis-user-install"
for entry in "${entries[@]}"; do install -m644 "$work/${entry##*/}" "$entry"; done
systemctl --user daemon-reload
for var in DISPLAY XAUTHORITY; do
    if [[ -n ${!var:-} ]]; then systemctl --user import-environment "$var"; fi
done
if $fresh; then service=true; fi
if [[ $old != "$dest" ]]; then
    restore_running verify
    if [[ -n $old ]]; then select_release previous "$old"; fi
    trap - ERR
    if [[ -n $previous && $previous != "$dest" && $previous != "$old" ]]; then remove_release "$previous"; fi
fi
printf 'YALIS installed. Open YALIS from the application menu.\n'
if [[ ! -r /dev/uinput || ! -w /dev/uinput ]]; then
    printf 'Receiving input requires read and write access to /dev/uinput. See the Linux permissions section of the installation guide.\n'
fi
