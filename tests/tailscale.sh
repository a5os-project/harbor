#!/usr/bin/env bash
# Private home, X server, clipboard and bus. Only the fake CLI runs. The local
# VFS backend makes remote opens fail locally without contacting a machine.
set -euo pipefail
binary=$(realpath "${1:-target/debug/harbor}")
root=$(mktemp -d)
trap 'rm -rf -- "$root"' EXIT
mkdir -m700 "$root"/{home,run,config,data,cache,state,bin}
mkdir -m700 "$root/home/Documents"
cat > "$root/bin/tailscale" <<'CLI'
#!/bin/sh
set -eu
[ "$*" = "status --json" ]
echo "$$" >> "$XDG_STATE_HOME/calls"
echo 'fixture diagnostic' >&2
if [ -f "$XDG_STATE_HOME/hang" ]; then exec sleep 45; fi
cat "$XDG_STATE_HOME/status"
CLI
chmod +x "$root/bin/tailscale"
cat > "$root/state/status" <<'JSON'
{
  "BackendState": "Running",
  "Self": {"ID": "mine", "TailscaleIPs": ["100.64.1.1"]},
  "Peer": {
    "a": {"ID":"mine", "HostName":"local", "TailscaleIPs":["100.64.1.1"], "Online":true},
    "b": {"HostName":"workstation", "TailscaleIPs":["100.64.1.2"], "Online":true},
    "c": {"DNSName":"archive.private.test.", "TailscaleIPs":["100.64.1.3"], "Online":true},
    "d": {"HostName":"mobile", "OS":"android", "TailscaleIPs":["100.64.1.4"], "Online":false}
  }
}
JSON
env -i HOME="$root/home" USER="$(id -un)" PATH="$root/bin:/usr/bin:/bin" LANG=C.UTF-8 \
    XDG_RUNTIME_DIR="$root/run" XDG_CONFIG_HOME="$root/config" XDG_DATA_HOME="$root/data" \
    XDG_CACHE_HOME="$root/cache" XDG_STATE_HOME="$root/state" GDK_BACKEND=x11 GSK_RENDERER=cairo \
    GIO_USE_VFS=local GIO_USE_VOLUME_MONITOR=unix GTK_A11Y=atspi GSETTINGS_BACKEND=memory \
    binary="$binary" shots="${HARBOR_SCREENSHOTS:-}" \
    timeout 55s xvfb-run -a -s '-screen 0 1240x840x24 -nolisten tcp' dbus-run-session -- bash -eu <<'TEST'
cd "$XDG_STATE_HOME"
/usr/libexec/at-spi2-registryd >atspi.log 2>&1 &
sleep .25
openbox --sm-disable >wm.log 2>&1 &
start() {
    HARBOR_DISABLE_TAILSCALE="$1" "$binary" "$HOME" >>app.log 2>&1 &
    pid=$!
    xdotool search --sync --onlyvisible --name 'Home — Files' >/dev/null
    sleep .6
}
snap() {
    sleep .35
    if [[ -n "$shots" ]]; then
        mkdir -p "$shots"
        import -window root "$shots/$1.png"
    fi
}
key() { xdotool key --clearmodifiers "$@"; sleep .3; }
# GTK on X11 reports widget positions relative to the window. Resolve each
# control after layout, accounting for the frame around the content.
position() {
    python3 - "$1" <<'PY'
import gi, sys
gi.require_version("Atspi", "2.0")
from gi.repository import Atspi
def walk(node):
    if node.get_name() == sys.argv[1] and node.get_role_name() in ("label", "button"):
        box = node.get_extents(Atspi.CoordType.WINDOW)
        if box.width and box.height:
            print(box.x + box.width // 2 + 16, box.y + box.height // 2 + 16)
            sys.exit(0)
    for i in range(node.get_child_count()):
        walk(node.get_child_at_index(i))
walk(Atspi.get_desktop(0))
sys.exit(f"Missing control: {sys.argv[1]}")
PY
}
click() {
    local x y
    read -r x y < <(position "$1")
    xdotool mousemove --window "$main" "$x" "$y"
    sleep .2
    xdotool click "$2"
}
copy_ip() {
    click "$1" 3
    sleep .35
    key Down Down Down Down Return
    python3 - "$2" <<'PY'
import gi, sys
gi.require_version("Gtk", "4.0")
gi.require_version("Gdk", "4.0")
from gi.repository import Gdk, GLib, Gtk
Gtk.init()
loop = GLib.MainLoop()
result = []
def read(cb, response):
    result.append(cb.read_text_finish(response))
    loop.quit()
Gdk.Display.get_default().get_clipboard().read_text_async(None, read)
GLib.timeout_add_seconds(3, loop.quit)
loop.run()
assert result == [sys.argv[1]], result
PY
}
start 0
trap 'kill "$pid" 2>/dev/null || true; cat app.log' EXIT
snap peers
key ctrl+n
sleep .5
test "$(xdotool search --onlyvisible --name 'Home — Files' | wc -l)" -eq 2
key ctrl+w
test "$(wc -l <calls)" -eq 1
main=$(xdotool getactivewindow)
position Favorites >/dev/null
read -r peer_x peer_y < <(position archive)
copy_ip archive 100.64.1.3
click 'Offline (1)' 1
snap peers-expanded
copy_ip mobile 100.64.1.4
click archive 3
snap peers-menu
key Down Down Down Return
xdotool type --delay 25 "demo user"
snap username
key Return
snap localerror
test "$(xdotool getactivewindow)" != "$main"
key Escape
click archive 1
sleep .5
test "$(xdotool getactivewindow)" != "$main"
key Escape
click archive 3
sleep .3
key Down Return
sleep .3
test "$(xdotool getactivewindow)" != "$main"
key Escape
# Remove every peer on logout without restarting or leaving a stale target.
before=$(wc -l <calls)
echo '{"BackendState":"NeedsLogin"}' >status
for _ in {1..120}; do
    if [[ $(wc -l <calls) -gt "$before" ]]; then break; fi
    sleep .1
done
test "$(wc -l <calls)" -gt "$before"
snap logged-out
xdotool mousemove --window "$main" "$peer_x" "$peer_y" click 1
sleep .35
test "$(xdotool getactivewindow)" = "$main"
click 'Network Options' 1
snap network-options
key Return
xdotool getactivewindow getwindowname | grep -q 'Connect to Server'
key Escape
click 'Browse Network' 3
sleep .35
key Return
xdotool getactivewindow getwindowname | grep -q 'Connect to Server'
key Escape
click 'Browse Network' 3
sleep .35
key Escape
key shift+F10
snap network-keyboard
key Down Return
xdotool getactivewindow getwindowname | grep -q 'Network'
key ctrl+w
xdotool getactivewindow getwindowname | grep -q 'Home'
click 'Browse Network' 1
sleep .4
xdotool getactivewindow getwindowname | grep -q 'Network'
key ctrl+w
wait "$pid"
before=$(wc -l <calls)
start 1
test "$(wc -l <calls)" = "$before"
key ctrl+w
wait "$pid"
# A stuck CLI is killed promptly and never blocks the event loop.
touch hang
start 0
test "$(wc -l <calls)" -gt "$before"
stuck=$(tail -n1 calls)
key ctrl+l
sleep 3.5
test ! -d "/proc/$stuck"
kill -0 "$pid"
if grep -E 'fixture diagnostic|private\.test|100\.64\.1\.' app.log; then exit 1; fi
echo 'Tailscale sidebar checks passed'
TEST
