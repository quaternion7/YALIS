#!/bin/bash
# A real setup script and two locally checksummed payloads in a disposable HOME.
set -euo pipefail
grep -qw 'yalis.features=1' /proc/cmdline
[[ $(hostname) == yalis-guest && $UID == 1000 ]]
root="$HOME/.local/lib/yalis"
state="$XDG_CONFIG_HOME/yalis"
[[ ! -e $root && ! -e $state/settings.toml ]]
mkdir "$HOME/bundle"
cd "$HOME/bundle"
files=(setup yalis yalis.png yalis-service yalis-input-worker yalis-audio-worker)
for f in "${files[@]}"; do cp "/opt/yalis/$f" .; done
version() {
    echo "$1" >BUILD
    sha256sum "${files[@]}" BUILD >SHA256SUMS
}
running() {
    [[ $(cat "$root/current/BUILD") == "$1" ]]
    systemctl --user is-active --quiet yalis.service
    "$root/current/yalis" --state "$state" --status >/dev/null
}
version first
./setup
running first
[[ -f $HOME/.local/share/applications/yalis.desktop ]]
sha256sum "$state"/{private-key.der,certificate.der,settings.toml} >identity
echo "YALIS_CHECK clean_install=pass"
version second
echo broken >BUILD
if ./setup >/dev/null 2>&1; then exit 1; fi
running first
echo "YALIS_CHECK reject_corruption=pass"
version second
./setup
running second
sha256sum --status -c identity
echo "YALIS_CHECK update=pass"
./setup rollback
running first
sha256sum --status -c identity
echo "YALIS_CHECK rollback=pass"
./setup uninstall
sha256sum --status -c identity
[[ ! -e $root/current && ! -e $HOME/.local/share/applications/yalis.desktop ]]
echo "YALIS_CHECK uninstall=pass"
