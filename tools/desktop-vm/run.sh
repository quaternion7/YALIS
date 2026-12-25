#!/bin/bash
# One builder at a time. Never mount a host directory or input device.
set -euo pipefail
cd "$(dirname -- "${BASH_SOURCE[0]}")"
image=rust:1.95.0-bookworm@sha256:6258907abe69656e41cd992e0b705cdcfabcbbe3db374f92ed2d47121282d4a1
plasma=${YALIS_PLASMA:-5}
if [[ $plasma == 6 ]]; then
    image=debian:trixie-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979
    [[ -n ${YALIS_FIXTURES:-} ]] || { echo 'Plasma 6 needs Linux fixtures.' >&2; exit 2; }
    if [[ $# == 0 ]]; then set -- plasma-seat plasma-xwayland; fi
    for profile in "$@"; do
        [[ $profile == plasma-seat || $profile == plasma-xwayland || $profile == kde ]] || exit 2
    done
    for pem in /etc/ssl/certs/ca-certificates.crt /etc/pki/tls/certs/ca-bundle.crt; do
        if [[ -r $pem ]]; then break; fi
    done
    [[ -r $pem ]] || { echo 'Missing CA bundle for Debian package downloads.' >&2; exit 2; }
elif [[ $plasma != 5 ]]; then
    echo 'Set YALIS_PLASMA to 5 or 6.' >&2
    exit 2
fi
name=yalis-desktop-vm
[[ -c /dev/kvm ]] || { echo "KVM required" >&2; exit 1; }
if [[ -n ${YALIS_UI:-} ]]; then
    [[ $YALIS_UI == /* && -x $YALIS_UI && -f $YALIS_UI && ! -L $YALIS_UI ]] || exit 2
fi
if [[ -n ${YALIS_FIXTURES:-} ]]; then
    [[ -z ${YALIS_UI:-} && $YALIS_FIXTURES == /* ]] || exit 2
    fixtures=(yalis yalis-service yalis-input-worker yalis-audio-worker desktop-tests host-tests input-tests audio-tests setup yalis.png)
    for f in "${fixtures[@]}"; do
        [[ -f $YALIS_FIXTURES/$f && ! -L $YALIS_FIXTURES/$f ]] || exit 2
        [[ $f == yalis.png || -x $YALIS_FIXTURES/$f ]] || exit 2
    done
    if [[ $# == 0 ]]; then set -- plasma-seat plasma-xwayland x11 weston-native weston kde gnome; fi
elif [[ $# == 0 ]]; then
    set -- x11 weston kde gnome
fi
for profile in "$@"; do
    case "$profile" in
        x11|weston|weston-native|kde|gnome) ;;
        plasma-seat|plasma-xwayland) [[ -n ${YALIS_FIXTURES:-} ]] || exit 2 ;;
        *) echo "Unknown profile $profile" >&2; exit 2 ;;
    esac
done
# Serialise ownership of the temporary image and the single-CPU budget.
exec 9<run.sh
flock -n 9 || { echo "Desktop tests already running" >&2; exit 1; }
cid=
pulled=false
cleanup() {
    if [[ -n $cid ]] && docker inspect "$cid" >/dev/null 2>&1; then docker rm -f "$cid" >/dev/null; fi
    if "$pulled"; then docker image rm "$image" >/dev/null; fi
}
trap cleanup EXIT
trap 'exit 130' INT TERM HUP
if ! docker image inspect "$image" >/dev/null 2>&1; then
    docker pull "$image"
    pulled=true
fi
cid=$(docker run --name "$name" --detach --init --rm --device=/dev/kvm \
    --security-opt no-new-privileges --cpus=1 --memory=1280m --memory-swap=1280m \
    --pids-limit=240 -w /work "$image" sleep 3600)
docker cp image.sh "$cid":/work/
docker cp guest.sh "$cid":/work/
if [[ $plasma == 6 ]]; then
    # Slim has no CA store yet. Use the local public trust bundle only
    # during package preparation, outside the guest filesystem.
    docker cp -L "$pem" "$cid":/work/apt-ca.pem
fi
if [[ -n ${YALIS_UI:-} ]]; then docker cp "$YALIS_UI" "$cid":/work/yalis; fi
if [[ -n ${YALIS_FIXTURES:-} ]]; then
    docker exec "$cid" mkdir /work/features
    for f in "${fixtures[@]}"; do docker cp "$YALIS_FIXTURES/$f" "$cid":/work/features/; done
    for f in receiver.py duplex.py features.sh dialogs.py lifecycle.sh; do docker cp "$f" "$cid":/work/features/; done
fi
docker exec "$cid" bash image.sh prepare
docker network disconnect bridge "$cid"
docker exec "$cid" bash image.sh build
docker exec "$cid" bash image.sh run "$@"
