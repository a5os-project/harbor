"""Private FileChooser backend contract. See tests/portal.sh for isolation."""
import os
from pathlib import Path
import subprocess
import time

from gi.repository import Gio, GLib

service = "org.freedesktop.impl.portal.desktop.harbor"
interface = "org.freedesktop.impl.portal.FileChooser"
path = "/org/freedesktop/portal/desktop"
handle = path + "/request/1_1/harbor"
bus = Gio.bus_get_sync(Gio.BusType.SESSION)
dbus = "org.freedesktop.DBus"
V = GLib.Variant
assert bus.call_sync(dbus, "/org/freedesktop/DBus", dbus, "RequestName",
                     V("(su)", ("org.freedesktop.portal.Desktop", 4)),
                     None, 0, 3000).unpack() == (1,)


def run(*args):
    return subprocess.check_output(args, timeout=6, text=True).strip()


def window(title):
    # The previous dialog can disappear between XQueryTree and XGetWindowProperty.
    # Retry only that race, keeping a single deadline for the new window.
    end = time.monotonic() + 6
    while True:
        found = subprocess.run(["xdotool", "search", "--sync", "--onlyvisible",
                                "--name", f"^{title}$"], capture_output=True, text=True,
                               timeout=max(0, end - time.monotonic()))
        if found.returncode == 0:
            return found.stdout.splitlines()[0]
        if "BadWindow" not in found.stderr or time.monotonic() >= end:
            raise AssertionError((title, found.stderr))


def key(*keys):
    run("xdotool", "key", "--clearmodifiers", *keys)


def capture(name):
    if os.environ["shots"]:
        directory = Path(os.environ["shots"])
        directory.mkdir(exist_ok=True, parents=True)
        run("import", "-window", win, directory / f"{name}.png")


def choose(method, title, opts, parent="", request=handle):
    global win
    result = []
    print(title)
    bus.call(service, path, interface, method,
             V("(osssa{sv})", (request, "org.a5os.Test", parent, title, opts)),
             None, 0, 12000, None, lambda conn, reply: result.append(reply))
    bus.flush_sync()
    win = window(title)
    run("xdotool", "windowactivate", "--sync", win)
    time.sleep(.28)
    return result


def response(result, code=0):
    while not result:
        GLib.MainContext.default().iteration(True)
    status, data = bus.call_finish(result[0]).unpack()
    assert status == code, (status, data)
    if code != 0:
        assert data == {}
    return data


def location(file):
    key("ctrl+l")
    run("xdotool", "type", "--delay", "1", str(file))
    key("Return")


folder = Path.home() / "Documents"
for filename in ["Ferry times.txt", "Packing list.txt", "Route map.pdf", "Tickets.pdf"]:
    (folder / filename).write_text("fixture")

filters = [("PDF documents", [(1, "application/pdf")]), ("Text files", [(0, "*.txt")])]
current = {"current_folder": V("ay", os.fsencode(folder) + b"\0")}
parent = f"{int(window('Parent')):x}"
result = choose("OpenFile", "Attach Files", {
    **current, "multiple": V("b", True), "accept_label": V("s", "_Attach"),
    "filters": V("a(sa(us))", filters), "current_filter": V("(sa(us))", filters[1]),
    "choices": V("a(ssa(ss)s)", [("preview", "Preview", [], "true"),
                                ("size", "Size", [("s", "Small"), ("l", "Large")], "l")]),
}, "x11:" + parent)
assert "0x" + parent in run("xprop", "-id", win, "WM_TRANSIENT_FOR")
key("ctrl+a")
time.sleep(.2)
capture("attach")
key("ctrl+Return")
data = response(result)
assert data["uris"] == [p.as_uri() for p in sorted(folder.glob("*.txt"))], data
assert data["current_filter"] == filters[1]
assert data["choices"] == [("preview", "true"), ("size", "l")]
assert not data.get("writable")

result = choose("OpenFile", "Open PDF", {**current, "filters": V("a(sa(us))", filters)})
key("Home", "Return")
assert response(result)["uris"] == [(folder / "Route map.pdf").as_uri()]

result = choose("SaveFile", "Save As", {**current, "current_name": V("s", "Itinerary.md")})
capture("save")
run("xdotool", "windowsize", win, "480", "420")
time.sleep(.35)
capture("save-narrow")
key("Return")
assert response(result)["uris"] == [(folder / "Itinerary.md").as_uri()]
assert not (folder / "Itinerary.md").exists()

result = choose("OpenFile", "Select Folder", {**current, "directory": V("b", True)})
key("ctrl+Return")
assert response(result)["uris"] == [folder.as_uri()]

result = choose("OpenFile", "Navigate Folders", {**current, "directory": V("b", True)})
key("alt+Up", "alt+Left", "alt+Right", "ctrl+Return")
assert response(result)["uris"] == [folder.parent.as_uri()]

result = choose("SaveFiles", "Save Attachments", {
    **current, "files": V("aay", [b"Tickets.pdf\0", b"Travel.txt\0"])})
key("ctrl+Return")
data = response(result)
assert [Gio.File.new_for_uri(uri).get_path() for uri in data["uris"]] == [
    str(folder / name) for name in ("Tickets (1).pdf", "Travel.txt")], data

result = choose("OpenFile", "Select Folders", {
    "directory": V("b", True), "multiple": V("b", True)})
key("ctrl+a", "ctrl+Return")
assert set(response(result)["uris"]) == {p.as_uri() for p in Path.home().iterdir()
                                       if p.is_dir() and not p.name.startswith(".")}

result = choose("OpenFile", "Open File", {})
location(folder / "missing.pdf")
time.sleep(.25)
assert window("Open File")
location(folder / "Tickets.pdf")
assert response(result)["uris"] == [(folder / "Tickets.pdf").as_uri()]
result = choose("SaveFile", "Save File", {})
location(folder / "New File.txt")
assert response(result)["uris"] == [(folder / "New File.txt").as_uri()]

result = choose("SaveFile", "Replace File", {
    "current_file": V("ay", os.fsencode(folder / "Tickets.pdf") + b"\0")})
key("Return")
time.sleep(.4)
capture("overwrite")
key("Escape")
time.sleep(.4)
assert window("Replace File")
key("Escape")
response(result, 1)
assert (folder / "Tickets.pdf").read_text() == "fixture"

first = choose("OpenFile", "First", {})
other = choose("OpenFile", "Second", {"modal": V("b", False)}, request=handle + "2")
# Another client on this private bus cannot cancel a live broker request.
wrong = subprocess.run(["gdbus", "call", "--session", "--dest", service,
                        "--object-path", handle, "--method", "org.freedesktop.impl.portal.Request.Close"],
                       capture_output=True, timeout=3)
assert wrong.returncode and b"AccessDenied" in wrong.stderr, wrong
bus.call_sync(service, handle, "org.freedesktop.impl.portal.Request", "Close", None, None, 0, 2000)
response(first, 1)
key("alt+F4")
response(other, 1)
# A malformed SaveFiles basename must not escape the chosen directory.
bad = V("(osssa{sv})", (handle, "", "", "Invalid", {"files": V("aay", [b"../outside\0"])}))
assert bus.call_sync(service, path, interface, "SaveFiles", bad, None, 0, 2000).unpack() == (2, {})

result = choose("OpenFile", "Broker Shutdown", {})
bus.call_sync(dbus, "/org/freedesktop/DBus", dbus, "ReleaseName",
              V("(s)", ("org.freedesktop.portal.Desktop",)), None, 0, 2000)
response(result, 1)
print("FileChooser backend checks passed")
