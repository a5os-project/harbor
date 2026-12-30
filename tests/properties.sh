#!/usr/bin/env bash
# Run only in this test's X server, HOME and accessibility bus.
set -euo pipefail
unset DISPLAY XAUTHORITY WAYLAND_DISPLAY DBUS_SESSION_BUS_ADDRESS SESSION_MANAGER AT_SPI_BUS_ADDRESS
binary=$(realpath "${1:-target/debug/harbor}")
root=$(mktemp -d)
trap 'rm -rf -- "$root"' EXIT
mkdir -m700 "$root"/{home,run,config,data,cache,state,bin}
mkdir -p "$root/home/Documents/Landscapes/Originals" "$root/home/Documents/Research"
printf 'sample' >"$root/home/Documents/Landscapes/notes.txt"
printf 'sky' >"$root/home/Documents/Landscapes/Originals/sky.txt"
printf 'one' >"$root/home/Documents/Research/check.txt"
env -i HARBOR_DISABLE_TAILSCALE=1 HOME="$root/home" USER="$(id -un)" PATH="$root/bin:/usr/bin:/bin" LANG=C.UTF-8 \
    XDG_RUNTIME_DIR="$root/run" XDG_CONFIG_HOME="$root/config" XDG_DATA_HOME="$root/data" \
    GIO_USE_VOLUME_MONITOR=unix GIO_USE_VFS=local \
    XDG_CACHE_HOME="$root/cache" XDG_STATE_HOME="$root/state" GDK_BACKEND=x11 GSK_RENDERER=cairo \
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
from pathlib import Path
import gi, os, subprocess, time
gi.require_version("Atspi","2.0")
from gi.repository import Atspi, GLib
Atspi.init()
def snap(name):
    if os.environ["shots"]:
        time.sleep(.4)
        path=Path(os.environ["shots"])
        path.mkdir(parents=True,exist_ok=True)
        subprocess.run(["import","-window","root",path / (name+".png")], check=True)

def walk(node,depth=0):
    if node is None or depth>40:
        return
    yield node.get_name()
    for i in range(node.get_child_count()):
        yield from walk(node.get_child_at_index(i),depth+1)

def wait_for(*labels,absent=()):
    seen=set()
    for _ in range(32):
        time.sleep(.13)
        try:
            seen=set(walk(Atspi.get_desktop(0)))
            if set(labels)<=seen and not seen.intersection(absent):
                return
        except GLib.Error:
            pass
    snap("properties-failed")
    raise AssertionError((labels,seen))

def command(*args):
    subprocess.run(["xdotool",*args],check=True)
    time.sleep(.28)

def key(*keys):
    command("key","--clearmodifiers",*keys)

wait_for("Landscapes","Research")
time.sleep(.45)
main = subprocess.check_output(["xdotool", "getactivewindow"])
key("ctrl+2")
key("74")  # Start with previews enabled, then check the default without them.
command("mousemove","418","172","click","3")
time.sleep(.4)
snap("folder-menu")
# Properties is the final action. Resolve it after the menu has been
# positioned so the test works at different window heights.
def menu_items(node):
    if node.get_role_name() == "menu item":
        yield node
    for i in range(node.get_child_count()):
        yield from menu_items(node.get_child_at_index(i))

assert list(menu_items(Atspi.get_desktop(0)))[-1].do_action(0)
wait_for("Properties","Size","Contents","9 bytes","3 items","Permissions")
assert main == subprocess.check_output(["xdotool","getactivewindow"])
snap("folder-properties")
key("Escape")
wait_for("Landscapes",absent=["Permissions"])
# Explicit Properties also works when automatic previews are off.
key("74")
command("mousemove","418","220","click","1")
key("alt+Return")
wait_for("Size","3 bytes","Contents","1 item","Permissions")
snap("folder-properties-manual")
command("mousemove","418","172","click","1")
wait_for("Landscapes",absent=["Permissions"])
key("ctrl+a")
key("alt+Return")
wait_for("Size","12 bytes","2 items")
snap("multiple-properties")
key("Escape")
key("ctrl+1")
key("Home")
key("alt+Return")
wait_for("9 bytes","Permissions")
command("getactivewindow","windowsize","580","625")
time.sleep(.6)
snap("folder-properties-narrow")
key("Escape")
key("ctrl+w")
PY
wait "$pid"
! grep -Eq 'panicked|CRITICAL' "$HOME/app.log" || exit 1
echo 'Right-click Properties, nested sizes, multiple selection, Escape and narrow panel passed'
TEST
