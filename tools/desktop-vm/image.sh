#!/bin/bash
# Private builder entry point. Never install desktop packages on the host.
set -euo pipefail
[[ -e /.dockerenv && -c /dev/kvm && -d /work && -f /work/guest.sh ]] || exit 2
cd /work
case "$1" in
prepare)
    export DEBIAN_FRONTEND=noninteractive
    sed -i 's|http://deb.debian.org|https://deb.debian.org|g' /etc/apt/sources.list.d/debian.sources
    desktop=(xvfb openbox trayer weston qtwayland5 gnome-shell gnome-session-bin
        xdg-desktop-portal-gnome libgtk-3-0 libasound2)
    if [[ -f apt-ca.pem ]]; then
        desktop=(qt6-wayland libgtk-3-0t64 libasound2t64 ca-certificates procps python3 kded6)
        echo 'Acquire::https::CAInfo "/work/apt-ca.pem";' >/etc/apt/apt.conf.d/90lab-ca
    fi
    apt-get -o Acquire::Retries=2 -o APT::Update::Error-Mode=any update
    apt-get -y --no-install-recommends install \
        linux-image-amd64 initramfs-tools busybox-static udev systemd-sysv libpam-systemd \
        dbus-user-session dbus-x11 rsync e2fsprogs zstd qemu-system-x86 \
        xauth x11-utils xdotool xwayland wayland-utils kwin-wayland plasma-workspace \
        plasma-desktop-data xdg-desktop-portal-kde libpulse0 libxkbcommon-x11-0 \
        libgl1-mesa-dri libegl1 fonts-dejavu-core "${desktop[@]}"
    if [[ -d features ]]; then
        apt-get -y --no-install-recommends install pulseaudio-utils pipewire-pulse wireplumber \
            python3-gi gir1.2-gtk-3.0 kmod polkitd at-spi2-core gir1.2-atspi-2.0 \
            libglib2.0-bin libcanberra-pulse
    fi
    if [[ -f apt-ca.pem ]]; then rm /etc/apt/apt.conf.d/90lab-ca apt-ca.pem; fi
    ;;
build)
    [[ ! -e guest.ext4 && ! -e root ]]
    useradd -u 1000 -m -s /bin/bash -G audio,video,input qa
    mkdir -p root/{dev,proc,sys,run,tmp,root,opt/yalis,var/{tmp,log,lib/dbus,cache},mnt,media}
    chmod 1777 root/{tmp,var/tmp}
    rsync -a --link-dest=/ --exclude=/usr/local --exclude=/usr/include --exclude=/usr/src \
        --exclude=/usr/share/doc --exclude=/usr/share/man --exclude=/usr/share/locale \
        --exclude=/usr/lib/x86_64-linux-gnu/wine --exclude=/usr/lib/gcc --exclude=/usr/lib/gcc-cross \
        --exclude=/usr/x86_64-w64-mingw32 --exclude=/usr/share/mingw-w64 \
        --exclude=/etc/resolv.conf --exclude=/etc/hostname --exclude=/etc/hosts \
        /etc /bin /lib /lib64 /sbin /usr root/
    install -d -o qa -g qa -m700 root/home/qa
    cp -a /var/lib/dpkg root/var/lib/
    echo yalis-guest >root/etc/hostname
    echo '127.0.0.1 localhost yalis-guest' >root/etc/hosts
    install -m644 guest.sh root/opt/guest.sh
    if [[ -f yalis ]]; then install -m755 yalis root/opt/yalis/; fi
    cat >root/etc/systemd/system/yalis-check.service <<'UNIT'
[Unit]
Description=Isolated YALIS desktop smoke test
Requires=systemd-logind.service dbus.service user@1000.service
After=systemd-logind.service dbus.service user@1000.service systemd-user-sessions.service
Wants=systemd-user-sessions.service
SuccessAction=poweroff
FailureAction=poweroff
[Service]
Type=oneshot
User=qa
PAMName=login
Environment=XDG_RUNTIME_DIR=/run/user/1000
Environment=DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus
Environment=XDG_SESSION_CLASS=user
Environment=XDG_SESSION_TYPE=wayland
ExecStart=/bin/bash /opt/guest.sh
StandardOutput=tty
StandardError=tty
TTYPath=/dev/ttyS0
TimeoutStartSec=100
UNIT
    if [[ -d features ]]; then
        install -m755 features/{yalis,yalis-service,yalis-audio-worker,yalis-input-worker,desktop-tests,host-tests,input-tests,audio-tests} root/opt/yalis/
        install -m755 features/setup root/opt/yalis/
        install -m644 features/{receiver.py,duplex.py,features.sh,dialogs.py,lifecycle.sh,yalis.png} root/opt/yalis/
        # Only the VM gets a login seat and disposable virtual devices.
        sed -i '/^StandardOutput=/,$d' root/etc/systemd/system/yalis-check.service
        cat >>root/etc/systemd/system/yalis-check.service <<'UNIT'
ExecStartPre=+/bin/sh -ec 'modprobe uinput; udevadm settle; chgrp input /dev/uinput; chmod 0660 /dev/uinput'
TTYPath=/dev/tty1
StandardInput=tty-force
StandardOutput=file:/dev/ttyS0
StandardError=inherit
TimeoutStartSec=130
UNIT
    fi
    mkfs.ext4 -q -F -d root guest.ext4 5G
    ;;
run)
    shift
    export TMPDIR=/work
    rc=0
    extra=
    if [[ -d features ]]; then extra="yalis.features=1"; fi
    for profile in "$@"; do
        case "$profile" in
            x11|weston|weston-native) ram=704 ;;
            kde|gnome|plasma-seat|plasma-xwayland) ram=960 ;;
            *) exit 2 ;;
        esac
        echo "Booting $profile with $ram MiB"
        timeout -k 5 150 qemu-system-x86_64 -accel kvm -cpu host -smp 1 -m "${ram}M" \
            -nic none -nodefaults -no-reboot -display none -device virtio-vga -serial stdio \
            -device virtio-keyboard-pci -device virtio-mouse-pci \
            -drive file=guest.ext4,if=virtio,format=raw,snapshot=on \
            -kernel /boot/vmlinuz-* -initrd /boot/initrd.img-* \
            -append "root=/dev/vda rw console=ttyS0 quiet loglevel=3 systemd.show_status=false systemd.unit=yalis-check.service yalis.profile=$profile $extra" \
            | tee "$profile.log" || rc=1
        grep -q "^YALIS_VM_OK $profile" "$profile.log" || rc=1
    done
    exit "$rc"
    ;;
*) exit 2 ;;
esac
