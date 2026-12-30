#!/usr/bin/env bash
# Verify layout selection through the accessibility tree of a private X server.
set -euo pipefail
unset DISPLAY WAYLAND_DISPLAY XAUTHORITY SESSION_MANAGER DBUS_SESSION_BUS_ADDRESS AT_SPI_BUS_ADDRESS
binary=$(realpath "${1:-target/debug/harbor}")
root=$(mktemp -d)
trap 'rm -rf -- "$root"' EXIT
mkdir -m700 "$root"/{home,run,config,data,cache,state}
mkdir -p "$root/home/Documents/Maps"
echo north > "$root/home/Documents/Maps/Route north.txt"
echo south > "$root/home/Documents/Maps/Route south.txt"
echo fixture > "$root/home/Documents/Beacon.txt"
echo wave > "$root/home/Documents/Waves.txt"
env -i HARBOR_DISABLE_TAILSCALE=1 HOME="$root/home" USER="$(id -un)" PATH=/usr/bin:/bin LANG=C.UTF-8 \
    XDG_RUNTIME_DIR="$root/run" XDG_CONFIG_HOME="$root/config" XDG_DATA_HOME="$root/data" \
    XDG_CACHE_HOME="$root/cache" XDG_STATE_HOME="$root/state" GDK_BACKEND=x11 GSK_RENDERER=cairo \
    GIO_USE_VFS=local GIO_USE_VOLUME_MONITOR=unix \
    GTK_A11Y=atspi GSETTINGS_BACKEND=memory binary="$binary" shots="${HARBOR_SCREENSHOTS:-}" \
    timeout 60s xvfb-run -a -s '-screen 0 1240x840x24 -nolisten tcp' dbus-run-session -- bash -eu <<'TEST'
export AT_SPI_BUS_ADDRESS="$DBUS_SESSION_BUS_ADDRESS"
/usr/libexec/at-spi2-registryd >"$HOME/atspi.log" 2>&1 &
openbox --sm-disable >"$HOME/wm.log" 2>&1 &
"$binary" "$HOME/Documents" >"$HOME/app.log" 2>&1 &
pid=$!
trap 'kill "$pid" 2>/dev/null || true; cat "$HOME/app.log"' EXIT
xdotool search --sync --onlyvisible --name 'Documents — Files' >/dev/null
python3 - <<'PY'
import json
import os
from pathlib import Path
import subprocess
import time
import gi
gi.require_version("Atspi", "2.0")
from gi.repository import Atspi, GLib

Atspi.init()
def snap(name):
    if os.environ["shots"]:
        path = Path(os.environ["shots"])
        path.mkdir(parents=True, exist_ok=True)
        subprocess.run(["import", "-window", "root", path / (name + ".png")], check=True)

def walk(node, depth=0):
    if node is None or depth > 40:
        return
    yield node
    for i in range(node.get_child_count()):
        yield from walk(node.get_child_at_index(i), depth + 1)

def find(role, name):
    for _ in range(25):
        time.sleep(.1)
        try:
            for node in walk(Atspi.get_desktop(0)):
                if node.get_role_name() == role and node.get_name() == name:
                    return node
        except GLib.Error:
            continue
    snap("layout-failure")
    raise AssertionError((role, name))

def verify(layout):
    time.sleep(.4)
    first, second = [find("table cell", f).get_extents(Atspi.CoordType.WINDOW)
                     for f in ("Beacon.txt", "Waves.txt")]
    if layout == "List":
        assert first.x == second.x and first.y < second.y
    else:
        assert first.y == second.y and first.x < second.x

def toggle(name):
    return find("toggle button", name)

def click(node):
    assert node.do_action(0)
    time.sleep(.4)

def switch(current, target):
    click(toggle("View Options (Layout, Sort and Zoom)"))
    assert toggle(current).get_state_set().contains(Atspi.StateType.PRESSED)
    assert not toggle(target).get_state_set().contains(Atspi.StateType.PRESSED)
    snap("layout-menu-" + current.lower())
    click(toggle(target))
    verify(target)
    settings = Path(os.environ["XDG_CONFIG_HOME"]) / "harbor" / "settings.json"
    assert json.loads(settings.read_text())["list"] == (target == "List")

def key(*keys):
    subprocess.run(["xdotool", "key", "--clearmodifiers", *keys], check=True)

def type_query(text):
    subprocess.run(["xdotool", "type", "--delay", "10", text], check=True)

def check_entry(expected):
    entry = find("entry", "")
    assert entry.get_state_set().contains(Atspi.StateType.FOCUSED)
    actual = Atspi.Text.get_text(entry, 0, -1)
    assert actual == expected, (actual, expected)

def search_subfolder(layout):
    # Opening the folder removes the focused row before its contents load.
    cell = find("table cell", "Maps").get_extents(Atspi.CoordType.WINDOW)
    window = subprocess.check_output(["xdotool", "getactivewindow"], text=True).strip()
    subprocess.run(["xdotool", "mousemove", "--window", window,
                    str(cell.x + 42), str(cell.y + cell.height // 2 + 16),
                    "click", "--repeat", "2", "--delay", "100", "1"], check=True)
    find("frame", "Maps — Files")
    find("table cell", "Route north.txt")
    type_query("northx")
    find("label", "0 results in Maps")
    key("BackSpace")
    check_entry("north")
    find("label", "1 result in Maps")
    find("label", "Route north.txt")
    snap("search-subfolder-" + layout.lower())
    key("Down", "BackSpace")
    check_entry("nort")
    key("Left", "BackSpace")
    check_entry("not")
    key("ctrl+a", "BackSpace")
    check_entry("")
    key("BackSpace")
    find("frame", "Maps — Files")
    key("Escape")
    find("table cell", "Route south.txt")
    key("Down")
    row = find("table cell", "Route north.txt")
    if layout == "List":
        row = row.get_parent()
    assert row.get_state_set().contains(Atspi.StateType.SELECTED)
    key("BackSpace")
    find("frame", "Documents — Files")
    verify(layout)

verify("List")
snap("layout-list")
assert not any(n.get_name() == "Search (Ctrl+F)" for n in walk(Atspi.get_desktop(0)))
type_query("Bx")
key("BackSpace")
check_entry("B")
find("label", "1 result in Documents")
find("label", "Beacon.txt")
key("Escape")
verify("List")
search_subfolder("List")
click(toggle("Main Menu (F10)"))
# GTK exposes these menu items without accessible names. Search This Folder follows Reopen Closed Tab.
key("Down", "Down", "Down", "Return")
find("label", "In Documents")
key("Escape")
verify("List")
switch("List", "Grid")
snap("layout-grid")
# The view menu can leave focus in the header.
type_query("route north")
find("label", "1 result in Documents")
find("label", "Route north.txt")
key("Escape")
verify("Grid")
search_subfolder("Grid")
switch("Grid", "List")
key("ctrl+1")
verify("Grid")
key("ctrl+2")
verify("List")

def columns():
    return {node.get_name() for node in walk(Atspi.get_desktop(0))} & {"Size", "Type"}

assert columns() == {"Size", "Type"}

# Down during debounce must focus a fresh result without launching a file.
key("74")  # Opt into preview for the result navigation checks.
type_query("route")
key("Down")
find("label", "2 results in Documents")
find("label", "1 of 2")
time.sleep(.45)
snap("layout-results")
assert columns() == {"Size"}
key("Down")
find("label", "2 of 2")
# Typing on a selected result replaces the previous query.
type_query("beacon")
find("label", "1 result in Documents")
find("label", "Beacon.txt")
key("Down")
find("label", "1 of 1")
key("ctrl+f")
type_query("north")
find("label", "Route north.txt")
key("Down")
find("label", "1 of 1")
click(find("button", "Show in Folder"))
find("frame", "Maps — Files")
find("label", "1 of 2")

# The compact header keeps both parent navigation and path editing.
key("74")  # F8
subprocess.run(["xdotool", "getactivewindow", "windowsize", "540", "485"], check=True)
time.sleep(.6)
snap("layout-compact")
click(find("button", "Parent Folder (Alt+Up)"))
find("frame", "Documents — Files")
key("ctrl+f")
type_query("south")
find("label", "1 result in Documents")
key("Down")
key("ctrl+shift+r")
find("frame", "Maps — Files")
row = find("table cell", "Route south.txt").get_parent()
assert row.get_state_set().contains(Atspi.StateType.SELECTED)
key("ctrl+a")
find("label", "2 of 2 selected   ·   12 bytes")
key("Home")
time.sleep(.35)
assert not any(" of 2 selected" in (n.get_name() or "") for n in walk(Atspi.get_desktop(0)))
subprocess.run(["xdotool", "getactivewindow", "windowsize", "1100", "720"], check=True)
time.sleep(.6)
assert columns() == {"Size", "Type"}
key("ctrl+w")
PY
wait "$pid"
! grep -Eq 'panicked|CRITICAL' "$HOME/app.log" || exit 1
echo 'List, grid, compact navigation, type-to-search and result selection passed'
TEST
