"""Observe only the disposable guest's focused GTK test window."""
from pathlib import Path
import ctypes as ct
import os

assert "yalis.features=1" in Path("/proc/cmdline").read_text().split()
assert Path("/etc/hostname").read_text().strip() == "yalis-guest"
import gi
gi.require_version("Gtk", "3.0")
from gi.repository import Gtk, Gdk, GLib, GdkPixbuf

window = Gtk.Window(title="YALIS input receiver")
window.fullscreen()
window.add_events(Gdk.EventMask.ALL_EVENTS_MASK)
state = dict(letters="", down=False, up=False, scroll=False, edge=False,
             motion=False, paste=False, shortcut_leaked=False, switch_leaked=False)


def key(widget, event):
    name = Gdk.keyval_name(event.keyval)
    ctrl = event.state & Gdk.ModifierType.CONTROL_MASK
    if name in ("a", "b", "c", "D"):
        state["letters"] += name
    if name == "z" and not ctrl:
        Path("recovered-input").touch()
    if name == "F12":
        state["shortcut_leaked" if ctrl else "switch_leaked"] = True
    if name == "v" and ctrl:
        clip = Gtk.Clipboard.get(Gdk.SELECTION_CLIPBOARD)
        if Path("offer-image").exists():
            expected = GdkPixbuf.Pixbuf.new_from_file("/opt/yalis/yalis.png")
            actual = clip.wait_for_image()
            if actual and actual.get_pixels() == expected.get_pixels():
                Path("image-matched").touch()
        else:
            state["paste"] = clip.wait_for_text() == "guest-paste"
    return True


def x11_sample():
    """Read the same root coordinates and modifier mask used by the X11 agent."""
    x = ct.CDLL("libX11.so.6")
    x.XOpenDisplay.restype = ct.c_void_p
    display = ct.c_void_p(x.XOpenDisplay(None))
    if not display:
        return
    try:
        x.XDefaultRootWindow.restype = ct.c_ulong
        root = ct.c_ulong(x.XDefaultRootWindow(display))
        parent, child, mask = ct.c_ulong(), ct.c_ulong(), ct.c_uint()
        coords = [ct.c_int() for _ in range(4)]
        if x.XQueryPointer(display, root, ct.byref(parent), ct.byref(child),
                           *(ct.byref(v) for v in coords), ct.byref(mask)):
            print(f"YALIS_CHECK x_root={coords[0].value} x_ctrl={bool(mask.value & 4)}", flush=True)
    finally:
        x.XCloseDisplay(display)


def motion(widget, event):
    state["motion"] = True
    if (not state["edge"] and event.x >= window.get_size().width - 2
            and event.state & Gdk.ModifierType.CONTROL_MASK):
        state["edge"] = True
        # Compare the compositor's coordinates with the X11 view used by YALIS.
        print(f"YALIS_CHECK edge_x={int(event.x)} width={window.get_size().width}", flush=True)
        x11_sample()


def ready():
    if not window.is_active() or not window.get_window().get_state() & Gdk.WindowState.FULLSCREEN:
        window.present()
        return True
    print("YALIS_CHECK receiver=" + type(window.get_display()).__name__, flush=True)
    Path("receiver.ready").touch()
    return False


def second_window():
    if not Path("request-pending").exists():
        return True
    # Ensure the original receiver has time to see the offer first.
    GLib.timeout_add(300, move_focus)
    return False


def move_focus():
    other.show_all()
    other.present()
    window.hide()
    GLib.timeout_add(100, moved)
    return False


def moved():
    if not other.is_active():
        return True
    Path("focus-moved").touch()
    GLib.timeout_add(1700, restore)
    return False


def restore():
    other.hide()
    window.show_all()
    window.present()
    GLib.timeout_add(400, restored)
    return False


def restored():
    if not window.is_active():
        return True
    Path("focus-restored").touch()
    return False


def unexpected_paste(widget, event):
    if Gdk.keyval_name(event.keyval) == "v" and event.state & Gdk.ModifierType.CONTROL_MASK:
        state["wrong_window_paste"] = True
    return True


def finish():
    if not Path("done").exists():
        return True
    for name, value in state.items():
        if name == "letters":
            value = value == "abbcD"
        print(f"YALIS_CHECK receiver_{name}={str(value).lower()}", flush=True)
    Gtk.main_quit()
    return False


window.connect("key-press-event", key)
if "YALIS_PLASMA_EXTRAS" in os.environ:
    other = Gtk.Window(title="Unrelated destination")
    other.connect("key-press-event", unexpected_paste)
    state["wrong_window_paste"] = False
    GLib.timeout_add(80, second_window)
window.connect("motion-notify-event", motion)
for signal, name in (("button-press", "down"), ("button-release", "up"), ("scroll", "scroll")):
    window.connect(signal + "-event", lambda w, event, n=name: state.update({n: True}))
window.show_all()
window.present()
GLib.timeout_add(750, ready)
GLib.timeout_add(100, finish)
Gtk.main()
