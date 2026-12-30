#!/usr/bin/env bash
# Verify xdg-foreign parenting on a private compositor, including the actual
# set_parent_of request from the chooser's Wayland connection.
set -euo pipefail
binary=$(realpath "${1:-target/debug/harbor}")
root=$(mktemp -d)
trap 'rm -rf -- "$root"' EXIT
mkdir -m700 "$root"/{home,run,config,data,cache,state}
env -i HOME="$root/home" PATH=/usr/bin:/bin LANG=C.UTF-8 binary="$binary" \
    XDG_RUNTIME_DIR="$root/run" XDG_CONFIG_HOME="$root/config" XDG_DATA_HOME="$root/data" \
    XDG_CACHE_HOME="$root/cache" XDG_STATE_HOME="$root/state" GDK_BACKEND=wayland \
    WAYLAND_DISPLAY=wayland-harbor XDG_SESSION_TYPE=wayland GSK_RENDERER=cairo \
    LIBGL_ALWAYS_SOFTWARE=1 GTK_A11Y=none GSETTINGS_BACKEND=memory GIO_USE_VFS=local \
    timeout 40s dbus-run-session -- /usr/bin/python3 -I - <<'PY'
import os
from pathlib import Path
import re
import subprocess
import time
import gi
from gi.repository import Gio, GLib

os.environ["DBUS_SYSTEM_BUS_ADDRESS"] = os.environ["DBUS_SESSION_BUS_ADDRESS"]
bus = Gio.bus_get_sync(Gio.BusType.SESSION)
dbus = "org.freedesktop.DBus"
assert bus.call_sync(dbus, "/org/freedesktop/DBus", dbus, "RequestName",
                     GLib.Variant("(su)", ("org.freedesktop.portal.Desktop", 4)),
                     None, 0, 3000).unpack() == (1,)
log = Path.home() / "client.log"
with (Path.home() / "shell.log").open("w") as shell_log, log.open("w") as trace:
    shell = subprocess.Popen(["gnome-shell", "--mode=user", "--wayland", "--headless", "--no-x11",
                              "--virtual-monitor", "1280x800", "--wayland-display=wayland-harbor"],
                             stdout=shell_log, stderr=shell_log)
    try:
        subprocess.run(["gdbus", "wait", "--session", "--timeout", "15", "org.gnome.Shell"], check=True)
        gi.require_version("Gtk", "4.0")
        gi.require_version("GdkWayland", "4.0")
        from gi.repository import Gtk, GdkWayland
        window = Gtk.Window(title="Parent")
        window.present()
        handles = []
        surface = window.get_surface()
        assert surface.export_handle(lambda _, handle, *args: handles.append(handle))
        context = GLib.MainContext.default()
        while not handles:
            context.iteration(True)
        backend = subprocess.Popen([os.environ["binary"], "--portal"], stderr=trace,
                                   env=dict(os.environ, WAYLAND_DEBUG="client"))
        try:
            name = "org.freedesktop.impl.portal.desktop.harbor"
            subprocess.run(["gdbus", "wait", "--session", "--timeout", "5", name], check=True)
            path = "/org/freedesktop/portal/desktop"
            request = path + "/request/1_1/wayland"
            # A compositor may reject a buffer after parent import. Wait for
            # the chooser's first rendered frame before cancelling, then reuse
            # the same backend and request path without restarting the service.
            for attempt in range(5):
                offset = log.stat().st_size
                results = []
                bus.call(name, path, "org.freedesktop.impl.portal.FileChooser", "OpenFile",
                         GLib.Variant("(osssa{sv})", (request, "", "wayland:" + handles[0], "Open", {})),
                         None, 0, 10000, None, lambda _, reply: results.append(reply))
                for _ in range(80):
                    while context.pending():
                        context.iteration(False)
                    assert backend.poll() is None, log.read_text()[-2000:]
                    with log.open() as stream:
                        stream.seek(offset)
                        output = stream.read()
                    parented = re.search(r"\.set_parent_of\((wl_surface[#@]\d+)\)", output)
                    if parented and parented[1] + ".attach(wl_buffer" in output:
                        break
                    time.sleep(.08)
                else:
                    raise AssertionError((attempt, output[-2000:]))
                bus.call_sync(name, request, "org.freedesktop.impl.portal.Request", "Close", None, None, 0, 3000)
                while not results:
                    context.iteration(True)
                assert bus.call_finish(results[0]).unpack() == (1, {})
            print("Five Wayland chooser opens, parent imports, frames and cancellations passed")
        finally:
            backend.terminate()
            backend.wait(timeout=5)
        surface.drop_exported_handle(handles[0])
        window.destroy()
    finally:
        shell.terminate()
        shell.wait(timeout=5)
PY
