#!/bin/bash
# Runs as an unprivileged user exclusively in the offline test guest.
set -eu
grep -qw 'yalis.features=1' /proc/cmdline
[[ $(hostname) == yalis-guest && $UID == 1000 ]]
profile=$1
export PATH=/opt/yalis:$PATH XDG_CONFIG_HOME="$HOME/.config" LANG=C.UTF-8
mkdir -p "$XDG_CONFIG_HOME"
failed=0
check() {
    local label=$1
    shift
    if timeout 22 "$@" >"$label.log" 2>&1 && grep -q 'test result: ok. 1 passed' "$label.log"; then
        echo "YALIS_CHECK $label=pass"
    else
        echo "YALIS_CHECK $label=fail"
        tail -15 "$label.log"
        failed=1
    fi
}
check service desktop-tests --ignored native_manual_start_is_idempotent
check uinput input-tests --ignored native_devices_create
if [[ -n ${DISPLAY:-} ]] && timeout 6 xdpyinfo >/dev/null 2>&1; then
    export YALIS_ISOLATED_X11=1 YALIS_POPUP_PROOF=1
    # Check popup focus before creating a managed clipboard window. Closing
    # that window can trigger a delayed focus restore by the compositor.
    for test in native_popup_maps native_isolated_edge native_isolated_clipboard; do
        check "x_$test" env -u WAYLAND_DISPLAY XDG_SESSION_TYPE=x11 GDK_BACKEND=x11 desktop-tests --ignored "$test"
    done
else
    echo "YALIS_CHECK x_display=unavailable"
fi
if [[ $profile == plasma-seat || $profile == x11 ]]; then
    systemctl --user start pipewire.service wireplumber.service pipewire-pulse.service
    sleep 2
    check linux_host host-tests --ignored guest_native_host --nocapture
    grep '^YALIS_CHECK native_host_' linux_host.log || true
    check event_sound desktop-tests --ignored native_switch_tone
    check target_loss audio-tests --ignored native_pulse_target_removal
    if timeout 20 python3 /opt/yalis/duplex.py >audio.log 2>&1; then
        echo "YALIS_CHECK duplex=pass"
    else
        echo "YALIS_CHECK duplex=fail"
        failed=1
    fi
    tail -15 audio.log
fi
if [[ $profile == plasma-seat ]]; then
    export YALIS_PLASMA_EXTRAS=1
    unset NO_AT_BRIDGE
    busctl --user set-property org.a11y.Bus /org/a11y/bus org.a11y.Status IsEnabled b true
    gsettings set org.gnome.desktop.interface toolkit-accessibility true
fi
if [[ $profile == plasma-* ]]; then
    timeout 70 host-tests --ignored guest_native_client --nocapture >host.log 2>&1 &
    host=$!
    for _ in {1..120}; do
        if [[ -e paired ]] || ! kill -0 "$host" 2>/dev/null; then break; fi
        sleep .1
    done
    if [[ ! -e paired ]]; then tail -18 host.log; exit 1; fi
fi
if [[ $profile == x11 ]]; then
    GDK_BACKEND=x11 YALIS_OFFER_PATH=/example.txt YALIS_OFFER_SIZE=12 YALIS_CAN_SAVE=1 \
        YALIS_CHOICE_RESULT="$PWD/choice.json" timeout 10 yalis --clipboard-file-choice >choice.log 2>&1 &
    dialog=$!
    if timeout 6 xdotool search --sync --onlyvisible --name 'Peer clipboard' windowactivate --sync \
        && sleep .3 && xdotool key Escape \
        && wait "$dialog" && grep -qx '"cancel"' choice.json; then
        echo "YALIS_CHECK file_prompt_cancel=pass"
    else
        echo "YALIS_CHECK file_prompt_cancel=fail"
        tail -8 choice.log
        xdotool getactivewindow getwindowname || true
        failed=1
    fi
    GDK_BACKEND=x11 yalis >ui.log 2>&1 &
    ui=$!
    timeout 10 xdotool search --sync --onlyvisible --name '^YALIS$' >/dev/null
    echo "YALIS_CHECK x_window=pass"
else
    # Require an actual client surface and buffer on the compositor.
    : >ui.log
    WAYLAND_DEBUG=client GDK_BACKEND=wayland yalis >ui.log 2>&1 &
    ui=$!
    for _ in {1..100}; do
        if grep -qE 'wl_surface.*attach\(wl_buffer' ui.log || ! kill -0 "$ui" 2>/dev/null; then break; fi
        sleep .1
    done
    if grep -qE 'wl_surface.*attach\(wl_buffer' ui.log && grep -q 'set_title("YALIS")' ui.log && kill -0 "$ui"; then
        echo "YALIS_CHECK native_window=pass"
    else
        echo "YALIS_CHECK native_window=fail"
        grep -E 'attach\(|title\(|error|Error|panic' ui.log | tail -8
        failed=1
    fi
fi
if [[ $profile == plasma-* ]]; then
    sleep 2
    backend=wayland
    display=GdkWaylandDisplay
    if [[ $profile == plasma-xwayland ]]; then
        backend=x11
        display=X11Display
    fi
    timeout 64 env GDK_BACKEND="$backend" python3 /opt/yalis/receiver.py >receiver.log 2>&1 &
    receiver=$!
    for _ in {1..50}; do
        [[ ! -e receiver.ready ]] || break
        sleep .1
    done
    sleep .7
    if grep -q 'YALIS Virtual Mouse' /proc/bus/input/devices; then
        echo "YALIS_CHECK virtual_mouse=present"
        check mouse_profile desktop-tests --ignored native_device_accepts_flat_profile
    else
        echo "YALIS_CHECK virtual_mouse=absent"
        failed=1
    fi
    if [[ $profile == plasma-seat ]]; then
        for _ in {1..200}; do
            if [[ -f offer-file ]] || ! kill -0 "$host" 2>/dev/null; then break; fi
            sleep .1
        done
        if [[ -f offer-file ]]; then
            timeout 13 python3 /opt/yalis/dialogs.py file || failed=1
        fi
    fi
    if ! wait "$host"; then failed=1; fi
    touch done
    if ! wait "$receiver"; then failed=1; fi
    tail -20 host.log
    tail -20 receiver.log
    grep -Ei 'KWin seat|panic|kwin.*error' ui.log | tail -3 | cut -c1-200
    grep -Ei 'yalis|script.*error|js:|ReferenceError|TypeError' desktop.log | tail -6 | cut -c1-200
    grep -q 'test result: ok. 1 passed' host.log || failed=1
    grep -q "receiver=$display" receiver.log || failed=1
    if [[ $profile == plasma-seat ]]; then
        grep -q 'selector_enter=true' host.log || failed=1
        grep -q 'clipboard_png=true' host.log || failed=1
        grep -q 'corner_enabled_false_returned=false' host.log || failed=1
        grep -q 'corner_enabled_true_returned=true' host.log || failed=1
        grep -q 'recovered_input=pass' host.log || failed=1
        grep -q 'saved_file=true' host.log || failed=1
        grep -q 'receiver_wrong_window_paste=false' receiver.log || failed=1
        grep -q 'clipboard_cancelled' "$HOME"/.local/state/yalis/logs/desktop* || failed=1
    fi
    grep -hE 'clipboard_|edge_|preferences_load|features_restarting|pointer_' "$HOME"/.local/state/yalis/logs/desktop* | tail -8 | cut -c1-180
    for result in letters down up scroll motion paste edge; do
        grep -q "receiver_$result=true" receiver.log || failed=1
    done
    for result in switch_leaked shortcut_leaked; do
        grep -q "receiver_$result=false" receiver.log || failed=1
    done
    for result in clipboard_request ctrl_right_edge held_f12_f2 f12_roundtrip; do
        grep -q "$result=true" host.log || failed=1
    done
    # Reopen the same pairing and check that UI Start preserves it and the PID.
    mkdir -p "$XDG_RUNTIME_DIR/systemd/user"
    printf '[Service]\nExecStart=/opt/yalis/yalis-service --state %%h/.config/yalis\n' >"$XDG_RUNTIME_DIR/systemd/user/yalis.service"
    systemctl --user daemon-reload
    systemctl --user start yalis.service
    sleep 1
    check service_reuse desktop-tests --ignored native_ui_start_request
    systemctl --user stop yalis.service
    sleep .6
    if [[ $(busctl --user call org.kde.KWin /Scripting org.kde.kwin.Scripting isScriptLoaded s org.yalis.seat) == 'b false' ]]; then
        echo "YALIS_CHECK observer_removed=pass"
    else
        echo "YALIS_CHECK observer_removed=fail"
        failed=1
    fi
fi
if [[ -n ${DISPLAY:-} ]] && kill -0 "$ui" 2>/dev/null; then
    sleep 1
    icon=
    for id in $(xdotool search --onlyvisible --class '^Yalis$' 2>/dev/null); do
        if xprop -id "$id" _XEMBED_INFO | grep -q ' = '; then icon=$id; break; fi
    done
    if [[ -n $icon ]]; then
        echo "YALIS_CHECK tray=visible"
        if [[ $XDG_CURRENT_DESKTOP == KDE ]]; then
            if items=$(busctl --user get-property org.kde.StatusNotifierWatcher /StatusNotifierWatcher \
                    org.kde.StatusNotifierWatcher RegisteredStatusNotifierItems); then
                echo "YALIS_CHECK tray_items=${items:0:240}"
                if [[ $profile == plasma-seat && $items =~ \"(:[0-9.]+)/StatusNotifierItem\" ]]; then
                    busctl --user call "${BASH_REMATCH[1]}" /StatusNotifierItem org.kde.StatusNotifierItem ContextMenu ii 30 30 || failed=1
                    timeout 8 python3 /opt/yalis/dialogs.py tray || failed=1
                elif [[ $profile == plasma-seat ]]; then
                    failed=1
                fi
            else
                echo "YALIS_CHECK tray_watcher=unavailable"
                failed=1
            fi
        fi
    else
        echo "YALIS_CHECK tray=unavailable"
        if [[ $profile == x11 || $profile == plasma-seat ]]; then failed=1; fi
    fi
fi
kill "$ui" || failed=1
wait "$ui" || true
if [[ $profile == x11 || $profile == kde ]]; then
    if ! timeout 42 bash /opt/yalis/lifecycle.sh >setup.log 2>&1; then
        echo "YALIS_CHECK lifecycle=fail"
        failed=1
    fi
    tail -14 setup.log
fi
if (( failed )); then tail -8 desktop.log | cut -c1-170; fi
exit "$failed"
