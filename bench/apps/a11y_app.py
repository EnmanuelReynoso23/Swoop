"""GTK 3 target app with accessible widgets, for Swoop's accessibility tests and
the `ground` benchmark.

A window with named buttons, a text field, a password field and a check box, all
exposed through AT-SPI like any GTK app. Commands arrive on stdin, one per line;
events are printed on stdout.

Commands:
  where LABEL       print where a widget is on screen
  focus LABEL       give the keyboard focus to a widget
  text? LABEL       print a field's text as JSON (the password field: its length)
  quit

Events (X Y W H = the widget's box in screen coordinates):
  ready
  at LABEL X Y W H
  clicked LABEL
  toggled LABEL on|off
  focused LABEL
  text LABEL JSON
  missing LABEL
"""

import json
import os
import sys

import gi

gi.require_version("Gtk", "3.0")
from gi.repository import GLib, Gtk  # noqa: E402


def emit(line: str) -> None:
    sys.stdout.write(line + "\n")
    sys.stdout.flush()


win = Gtk.Window(title="Swoop a11y target")
win.set_default_size(900, 600)
win.move(200, 150)
grid = Gtk.Grid(column_spacing=24, row_spacing=24, margin=40)
win.add(grid)

widgets: dict[str, Gtk.Widget] = {}


def button(label: str, col: int, row: int, width: int = 1) -> None:
    b = Gtk.Button(label=label)
    b.set_size_request(140, 48)
    b.connect("clicked", lambda _b: emit(f"clicked {label}"))
    grid.attach(b, col, row, width, 1)
    widgets[label] = b


def entry(label: str, row: int, secret: bool = False) -> None:
    lab = Gtk.Label(label=label)
    grid.attach(lab, 0, row, 1, 1)
    e = Gtk.Entry()
    e.set_visibility(not secret)
    e.set_size_request(320, 40)
    # Name the field after its label, as a screen reader would read it.
    e.get_accessible().set_name(label)
    grid.attach(e, 1, row, 2, 1)
    widgets[label] = e


button("Open", 0, 0)
button("Save", 1, 0)
button("Delete", 2, 0)
button("OK", 3, 0)
entry("Name", 1)
entry("Password", 2, secret=True)
check = Gtk.CheckButton(label="Remember me")
check.connect("toggled", lambda c: emit(f"toggled Remember me {'on' if c.get_active() else 'off'}"))
grid.attach(check, 1, 3, 2, 1)
widgets["Remember me"] = check
button("Cancel", 2, 4)
button("Send", 3, 4)


def where(label: str) -> None:
    w = widgets.get(label)
    if w is None:
        emit(f"missing {label}")
        return
    gdk_win = w.get_window()
    ox, oy = gdk_win.get_origin()[1:]
    a = w.get_allocation()
    emit(f"at {label} {ox + a.x} {oy + a.y} {a.width} {a.height}")


def handle(line: str) -> bool:
    cmd, _, arg = line.strip().partition(" ")
    if cmd == "where":
        where(arg)
    elif cmd == "focus":
        w = widgets.get(arg)
        if w is None:
            emit(f"missing {arg}")
        else:
            win.present()
            w.grab_focus()
            emit(f"focused {arg}")
    elif cmd == "text?":
        w = widgets.get(arg)
        if isinstance(w, Gtk.Entry):
            text = w.get_text()
            emit(f"text {arg} {json.dumps(len(text) if not w.get_visibility() else text)}")
        else:
            emit(f"missing {arg}")
    elif cmd == "quit":
        return False
    return True


pending = b""


def on_input(fd, _cond) -> bool:
    global pending
    chunk = os.read(fd, 65536)
    if not chunk:
        Gtk.main_quit()
        return False
    pending += chunk
    *lines, pending = pending.split(b"\n")
    for line in lines:
        if not handle(line.decode()):
            Gtk.main_quit()
            return False
    return True


win.connect("destroy", Gtk.main_quit)
win.show_all()
GLib.io_add_watch(sys.stdin.fileno(), GLib.IO_IN | GLib.IO_HUP, on_input)


def ready() -> bool:
    win.present()
    emit("ready")
    return False


GLib.timeout_add(300, ready)
Gtk.main()
