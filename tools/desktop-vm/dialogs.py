"""Drive only the disposable guest's GTK dialogs through accessibility."""
from pathlib import Path
import sys
import time

if ("yalis.features=1" not in Path("/proc/cmdline").read_text().split()
        or Path("/etc/hostname").read_text().strip() != "yalis-guest"):
    sys.exit("Only available in the offline YALIS VM")

import gi
gi.require_version("Atspi", "2.0")
from gi.repository import Atspi, GLib

Atspi.init()
Atspi.set_timeout(500, 1000)


def widgets(item, depth=0):
    yield item
    if depth < 13:
        for i in range(min(60, item.get_child_count())):
            child = item.get_child_at_index(i)
            if child:
                yield from widgets(child, depth + 1)


def find(match, seconds=5):
    until = time.monotonic() + seconds
    seen = set()
    while time.monotonic() < until:
        try:
            for widget in widgets(Atspi.get_desktop(0)):
                role = widget.get_role_name()
                # AT-SPI renamed "push button" to "button" on newer desktops.
                if widget.get_role() == Atspi.Role.PUSH_BUTTON:
                    role = "button"
                name = widget.get_name() or ""
                if role in ("frame", "dialog", "button", "menu item", "alert", "file chooser"):
                    seen.add((role, name))
                if match(role, name, widget):
                    return widget
        except GLib.Error:
            pass
        time.sleep(.12)
    raise RuntimeError(f"Missing GTK widget among {sorted(seen)[:24]}")


def button(text):
    target = find(lambda role, name, item: role == "button"
                  and name.rstrip("…").strip() == text and item.get_state_set().contains(Atspi.StateType.SHOWING))
    if not Atspi.Action.do_action(target, 0):
        raise RuntimeError(f"Could not activate {text}")


if sys.argv[1] == "file":
    find(lambda role, name, _: "Peer clipboard" in name)
    button("Save file")
    find(lambda role, name, _: "Save peer file" in name)
    field = find(lambda role, name, item: role in ("entry", "text")
                 and item.get_state_set().contains(Atspi.StateType.EDITABLE)
                 and Atspi.Text.get_text(item, 0, -1) == "vm-example.dat")
    Atspi.EditableText.set_text_contents(field, str(Path.home() / "vm-saved.dat"))
    time.sleep(.35)
    button("Save")
    print("YALIS_CHECK file_dialog=pass")
elif sys.argv[1] == "tray":
    item = find(lambda role, name, w: role == "menu item" and name == "Open YALIS"
                and w.get_state_set().contains(Atspi.StateType.SHOWING))
    if not Atspi.Action.do_action(item, 0):
        raise RuntimeError("Failed to activate the tray menu")
    print("YALIS_CHECK tray_open=pass")
