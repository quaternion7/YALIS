#!/bin/bash
# Runs only inside a disposable, offline guest under a fresh login.
set -eu
cd "$HOME"
export LIBGL_ALWAYS_SOFTWARE=1 LP_NUM_THREADS=1 GALLIUM_DRIVER=llvmpipe
export NO_AT_BRIDGE=1 XDG_SESSION_TYPE=wayland WAYLAND_DISPLAY=wayland-0
export XDG_CURRENT_DESKTOP
profile=$(sed -n 's/.*yalis.profile=\([a-z0-9-]*\).*/\1/p' /proc/cmdline)
echo "guest=$profile user=$(id -u) kernel=$(uname -r)"
systemctl --user show-environment >/dev/null
if command -v kded6 >/dev/null; then
    dpkg-query -W -f='${Package} ${Version}\n' kwin-wayland plasma-workspace xdg-desktop-portal
else
    dpkg-query -W -f='${Package} ${Version}\n' weston kwin-wayland gnome-shell xdg-desktop-portal
fi
wait_for() {
    for _ in {1..80}; do
        if "$@" >/dev/null 2>&1; then return 0; fi
        sleep .25
    done
    echo "Timeout waiting for $*"
    tail -12 desktop.log
    exit 1
}
case "$profile" in
    x11)
        unset WAYLAND_DISPLAY
        export DISPLAY=:77 XDG_SESSION_TYPE=x11 XDG_CURRENT_DESKTOP=Openbox
        Xvfb :77 -screen 0 1280x800x24 -nolisten tcp >desktop.log 2>&1 &
        wait_for xdpyinfo
        openbox >>desktop.log 2>&1 &
        trayer --edge top --widthtype request >>desktop.log 2>&1 &
        ;;
    weston|weston-native)
        XDG_CURRENT_DESKTOP=Weston
        backend=(--backend=headless-backend.so)
        if [[ $profile == weston ]]; then
            # Weston 10's X11 clipboard bridge needs an input seat.
            backend+=(--xwayland)
            if [[ -f /opt/yalis/features.sh ]]; then backend=(--backend=drm-backend.so --xwayland); fi
        fi
        weston --no-config "${backend[@]}" --use-pixman --socket=wayland-0 --idle-time=0 >desktop.log 2>&1 &
        ;;
    kde|plasma-seat|plasma-xwayland)
        XDG_CURRENT_DESKTOP=KDE
        KDE_SESSION_VERSION=5
        if command -v kded6 >/dev/null; then KDE_SESSION_VERSION=6; fi
        export KDE_SESSION_VERSION
        backend=(--virtual --width 1280 --height 800)
        if [[ $profile != kde ]]; then
            backend=(--drm)
            export KWIN_FORCE_SW_CURSOR=1
        fi
        kwin_wayland "${backend[@]}" --no-lockscreen --xwayland --socket wayland-0 >desktop.log 2>&1 &
        wait_for wayland-info
        dbus-update-activation-environment --systemd WAYLAND_DISPLAY XDG_CURRENT_DESKTOP XDG_SESSION_TYPE KDE_SESSION_VERSION
        /usr/lib/x86_64-linux-gnu/libexec/kactivitymanagerd >>desktop.log 2>&1 &
        wait_for busctl --user status org.kde.ActivityManager
        if [[ -f /opt/yalis/features.sh ]]; then
            daemon="kded$KDE_SESSION_VERSION"
            "$daemon" >>desktop.log 2>&1 &
            wait_for busctl --user status "org.kde.$daemon"
            busctl --user call "org.kde.$daemon" /kded "org.kde.$daemon" loadModule s statusnotifierwatcher >>desktop.log 2>&1 || true
        fi
        plasmashell >>desktop.log 2>&1 &
        wait_for busctl --user status org.kde.plasmashell
        ;;
    gnome)
        XDG_CURRENT_DESKTOP=GNOME
        gnome-shell --wayland --headless --virtual-monitor 1280x800 >desktop.log 2>&1 &
        wait_for busctl --user status org.gnome.Shell
        ;;
    *) exit 2 ;;
esac
if [[ $profile != x11 ]]; then
    wait_for wayland-info
    wayland-info >interfaces
    grep -q xdg_wm_base interfaces
    echo "native Wayland ready"
    unset DISPLAY
    if [[ -x /opt/yalis/yalis && ! -f /opt/yalis/features.sh ]]; then
        code=0
        GDK_BACKEND=wayland timeout 4 /opt/yalis/yalis >native.log 2>&1 || code=$?
        echo "native YALIS exit=$code (124 means still running)"
        head -c 360 native.log
        echo
    fi
    # Mutter starts XWayland on demand using a session-specific cookie.
    for cookie in "$XDG_RUNTIME_DIR"/.mutter-Xwaylandauth.*; do
        if [[ -f $cookie && -O $cookie ]]; then export XAUTHORITY=$cookie; break; fi
    done
    for socket in /tmp/.X11-unix/X*; do
        if [[ -S $socket ]]; then export DISPLAY=:${socket##*X}; break; fi
    done
    if [[ $XDG_CURRENT_DESKTOP == KDE && -n ${DISPLAY:-} && -f /opt/yalis/features.sh ]]; then
        xembedsniproxy >>desktop.log 2>&1 &
    fi
fi
if [[ -f /opt/yalis/features.sh ]]; then
    bash /opt/yalis/features.sh "$profile"
    echo "YALIS_VM_OK $profile"
    exit 0
fi
if [[ -n ${DISPLAY:-} ]] && timeout 6 xdpyinfo >/dev/null 2>&1; then
    echo "X display ready $DISPLAY"
    if [[ -x /opt/yalis/yalis ]]; then
        GDK_BACKEND=x11 /opt/yalis/yalis >ui.log 2>&1 &
        app=$!
        wait_for xdotool search --onlyvisible --name '^YALIS$'
        echo "YALIS window mapped on $DISPLAY"
        kill "$app"
    fi
elif [[ $profile == x11 ]]; then
    exit 1
else
    echo "No usable XWayland display in this session"
fi
echo "YALIS_VM_OK $profile"
