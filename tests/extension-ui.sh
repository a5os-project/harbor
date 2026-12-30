#!/usr/bin/env bash
# Drive a private X server. No interaction is sent before xvfb-run succeeds.
set -euo pipefail
unset DISPLAY WAYLAND_DISPLAY XAUTHORITY SESSION_MANAGER DBUS_SESSION_BUS_ADDRESS AT_SPI_BUS_ADDRESS
binary=$(realpath "${1:-target/debug/harbor}")
root=$(mktemp -d)
trap 'rm -rf -- "$root"' EXIT
mkdir -m700 "$root"/{home,run,config,data,cache,state}
mkdir "$root/home/Documents"
echo fixture > "$root/home/Documents/Beacon.txt"
"$(dirname "$0")/extensions.sh" --build-fixture "$root/data/harbor/extensions-4/fixture.so"
env -i HARBOR_DISABLE_TAILSCALE=1 HOME="$root/home" USER="$(id -un)" PATH=/usr/bin:/bin LANG=C.UTF-8 \
    XDG_RUNTIME_DIR="$root/run" XDG_CONFIG_HOME="$root/config" XDG_DATA_HOME="$root/data" \
    XDG_CACHE_HOME="$root/cache" XDG_STATE_HOME="$root/state" GDK_BACKEND=x11 GSK_RENDERER=cairo \
    GTK_A11Y=atspi GSETTINGS_BACKEND=memory binary="$binary" shots="${HARBOR_SCREENSHOTS:-}" \
    timeout 40s xvfb-run -a -s '-screen 0 1240x840x24 -nolisten tcp' dbus-run-session -- bash -eu <<'TEST'
export AT_SPI_BUS_ADDRESS="$DBUS_SESSION_BUS_ADDRESS"
/usr/libexec/at-spi2-registryd >"$HOME/atspi.log" 2>&1 &
openbox --sm-disable >"$HOME/wm.log" 2>&1 &
"$binary" "$HOME/Documents" >"$HOME/app.log" 2>&1 &
pid=$!
trap 'kill "$pid" 2>/dev/null || true; cat "$HOME/app.log"' EXIT
xdotool search --sync --onlyvisible --name 'Documents — Files' >/dev/null
python3 - <<'PY'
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
        subprocess.run(["import","-window","root",path / (name+".png")], check=True)

def walk(node, depth=0):
    if node is None or depth>40:
        return
    yield node
    for i in range(node.get_child_count()):
        yield from walk(node.get_child_at_index(i),depth+1)

def wait_for(*labels):
    nodes = {}
    for _ in range(24):
        time.sleep(.15)
        try:
            nodes = {a.get_name():a for a in walk(Atspi.get_desktop(0))}
            if set(labels) <= nodes.keys():
                return nodes[labels[-1]]
        except GLib.Error:
            pass
    snap("failure")
    raise AssertionError((labels,list(nodes)))

def key(*keys):
    subprocess.run(["xdotool","key","--clearmodifiers",*keys],check=True)
    time.sleep(.35)

wait_for("Beacon.txt")
key("ctrl+2")
wait_for("Fixture Status","File ready")
snap("extension-column")
key("ctrl+a")
key("alt+Return")
wait_for("Properties","Harbor Fixture","Selected")
snap("extension-properties")
key("Escape")
key("ctrl+a")
key("shift+F10")
time.sleep(.6)
snap("extension-menu")
key("Up","Right")
snap("extension-submenu")
key("Down","Right")
time.sleep(.3)
snap("extension-action")
key("Down","Return")
marker=Path(os.environ["XDG_STATE_HOME"])/"harbor-fixture-activated"
for _ in range(30):
    if marker.is_file():
        break
    time.sleep(.1)
if not marker.exists():
    snap("failure")
assert marker.read_text()==(Path.home()/"Documents/Beacon.txt").as_uri()
key("ctrl+w")
PY
wait "$pid"
! grep -Eq 'panicked|CRITICAL' "$HOME/app.log" || exit 1
echo 'Extension list column, properties and nested action passed'
TEST
