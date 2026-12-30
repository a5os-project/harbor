"""Disposable GTK peer and private Mutter pointer driver for wayland-drop.sh."""
import os
from pathlib import Path

import gi

gi.require_version("Gtk", "4.0")
gi.require_version("Gdk", "4.0")
from gi.repository import Gdk, Gio, GLib, Gtk

if os.getenv("WAYLAND_DISPLAY") != "wayland-harbor-drop" or os.getenv("DISPLAY"):
    raise SystemExit("Run under tests/wayland-drop.sh")

Gtk.init()
window = Gtk.Window(title="Harbor drag peer")
label = Gtk.Label(label="External file.txt")
window.set_child(label)
source = Gio.File.new_for_path(str(Path.home() / "External file.txt"))
drag = Gtk.DragSource(actions=Gdk.DragAction.COPY)
drag.set_content(Gdk.ContentProvider.new_for_value(Gdk.FileList.new_from_array([source])))
completed = []
received = []


def on_end(_, operation, delete):
    completed.append((operation.get_selected_action(), delete))


drag.connect("drag-end", on_end)
label.add_controller(drag)


def on_drop(_, value, _x, _y):
    received.extend(item.get_path() for item in value.get_files())
    return True


drop = Gtk.DropTarget.new(Gdk.FileList, Gdk.DragAction.COPY)
drop.connect("drop", on_drop)
label.add_controller(drop)
window.maximize()
window.present()

name = "org.gnome.Mutter.RemoteDesktop"
bus = Gio.bus_get_sync(Gio.BusType.SESSION)
dbus = "org.freedesktop.DBus"
owner, = bus.call_sync(dbus, "/org/freedesktop/DBus", dbus, "GetConnectionUnixProcessID",
                       GLib.Variant("(s)", (name,)), None, 0, 3000, None).unpack()
if owner != int(os.environ["shell"]):
    raise SystemExit("The input service must be owned by this test's compositor")
path, = bus.call_sync(name, "/org/gnome/Mutter/RemoteDesktop", name,
                      "CreateSession", None, None, 0, 3000, None).unpack()


def call(method, args=None):
    bus.call_sync(name, path, name + ".Session", method, args, None, 0, 3000, None)


def pump(seconds):
    loop = GLib.MainLoop()
    GLib.timeout_add(int(seconds * 1000), loop.quit)
    loop.run()


def key(sym, pressed):
    call("NotifyKeyboardKeysym", GLib.Variant("(ub)", (sym, pressed)))


def move(dx, dy):
    call("NotifyPointerMotionRelative", GLib.Variant("(dd)", (dx, dy)))
    pump(.12)


def button(pressed):
    call("NotifyPointerButton", GLib.Variant("(ib)", (272, pressed)))
    pump(.15)


call("Start")
try:
    pump(1)
    # Dismiss the startup overview. Initialize the virtual pointer and use
    # the top right corner as the origin on our 1280x800 virtual monitor.
    key(0xff1b, True)
    key(0xff1b, False)
    pump(1)
    move(1, 1)
    pump(.5)
    move(2000, -2000)
    move(-640, 400)
    pointer = window.get_display().get_default_seat().get_pointer()
    if pointer.get_surface_at_position()[0] != window.get_surface():
        raise SystemExit("Pointer did not reach the GTK drag source")
    button(True)
    move(60, 0)
    if not drag.get_drag():
        raise SystemExit("GTK did not initiate a file drag")
    # Reveal Harbor while the pointer is held, then cross its content area.
    window.minimize()
    pump(.55)
    move(250, 0)
    move(70, 0)
    button(False)
    dest = Path.home() / "Drops/External file.txt"
    for _ in range(50):
        if completed and dest.exists():
            break
        pump(.1)
    if completed != [(Gdk.DragAction.COPY, False)] or not dest.exists():
        raise SystemExit(f"Wayland file copy failed: {completed}")

    # Keep the maximized peer behind Harbor so its edge is a drop target.
    # Alt+Tab gives the smaller browser focus before starting the drag.
    pump(.7)
    window.set_visible(False)
    window.unminimize()
    pump(.2)
    window.present()
    pump(.8)
    if window.is_active():
        key(0xffe9, True)
        key(0xff09, True)
        key(0xff09, False)
        pump(.25)
        key(0xffe9, False)
        pump(.7)
    if window.is_active():
        raise SystemExit("Failed to bring Harbor to the front")
    move(2000, -2000)
    move(-810, 250)
    button(True)
    move(60, 0)
    move(40, 0)
    move(645, 130)
    move(30, 15)
    pump(.4)
    button(False)
    pump(.5)
    if received != [str(dest)]:
        raise SystemExit(f"Harbor did not export the expected Wayland file list: {received}")
finally:
    call("Stop")
    window.destroy()
