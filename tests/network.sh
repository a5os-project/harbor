#!/usr/bin/env bash
# Private user, X server, bus and mount registry. Local discovery cannot launch
# SMB, DNS-SD or WS-Discovery, and the sole WebDAV server is on loopback.
set -euo pipefail
binary=$(realpath "${1:-target/debug/harbor}")
fixture=$(realpath "$(dirname "$0")/dav_fixture.py")
root=$(mktemp -d)
trap 'rm -rf -- "$root"' EXIT
mkdir -m700 "$root"/{home,run,config,data,cache,state,mounts,bin}
cp /usr/share/gvfs/mounts/{network,dav}.mount "$root/mounts/"
cat > "$root/bin/tailscale" <<'MOCK'
#!/bin/sh
echo '{"BackendState":"Running","Peer":{"a":{"HostName":"Workbench","TailscaleIPs":["100.64.1.3"],"Online":true}}}'
MOCK
cat > "$root/bin/a5os-settings" <<'MOCK'
#!/bin/sh
echo "$1" > "$XDG_STATE_HOME/section"
MOCK
chmod +x "$root/bin/"*
env -i HOME="$root/home" USER="$(id -un)" PATH="$root/bin:/usr/bin:/bin" LANG=C.UTF-8 \
    XDG_RUNTIME_DIR="$root/run" XDG_CONFIG_HOME="$root/config" XDG_DATA_HOME="$root/data" \
    XDG_CACHE_HOME="$root/cache" XDG_STATE_HOME="$root/state" GDK_BACKEND=x11 GSK_RENDERER=cairo \
    GTK_A11Y=atspi GSETTINGS_BACKEND=memory GVFS_MOUNTABLE_DIR="$root/mounts" GVFS_DISABLE_FUSE=1 \
    binary="$binary" fixture="$fixture" shots="${HARBOR_SCREENSHOTS:-}" \
    timeout 90s xvfb-run -a -s '-screen 0 1240x840x24 -nolisten tcp' dbus-run-session -- bash -eu <<'TEST'
cd "$XDG_STATE_HOME"
/usr/libexec/at-spi2-registryd >atspi.log 2>&1 &
sleep .25
openbox --sm-disable >wm.log 2>&1 &
python3 "$fixture" "$XDG_STATE_HOME/dav" --archives >fixture.log 2>&1 &
server=$!
RUST_BACKTRACE=1 "$binary" "$HOME" >app.log 2>&1 &
pid=$!
trap 'kill -CONT "$server" 2>/dev/null || true; kill "$server" "$pid" 2>/dev/null || true; cat app.log' EXIT
xdotool search --sync --onlyvisible --name 'Home — Files' >/dev/null
sleep .5
main=$(xdotool getactivewindow)
key() { xdotool key --clearmodifiers "$@"; sleep .3; }
snap() {
    sleep .35
    if [[ -n "$shots" ]]; then
        mkdir -p "$shots"
        import -window root "$shots/$1.png"
    fi
}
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
    xdotool mousemove --window "$main" "$x" "$y" click 1
    sleep .35
}
click 'Browse Network'
snap network
click 'Network Settings'
test "$(cat section)" = network
click 'Add Server…'
snap add
xdotool type 'Workshop'
key Tab
xdotool type --delay 15 "$(cat dav)"
key Tab Tab space
snap server-profile
key shift+Tab shift+Tab Return
snap saved-servers
config="$XDG_CONFIG_HOME/harbor/servers.json"
test -f "$config"
grep -q '"remember":true' "$config"
# A delayed mount must never take over the other pane or a new location.
key 69
key alt+Home
key 72
kill -STOP "$server"
click Workshop
position Cancel >/dev/null
key 72
kill -CONT "$server"
sleep .7
xdotool getactivewindow getwindowname | grep -q 'Home'
key ctrl+w
xdotool getactivewindow getwindowname | grep -q 'Network'

kill -STOP "$server"
click Workshop
position Cancel >/dev/null
key alt+Home
kill -CONT "$server"
sleep .7
xdotool getactivewindow getwindowname | grep -q 'Home'
click 'Browse Network'
click Workshop
for _ in {1..80}; do
    grep -q remote.txt "$config" && break
    sleep .1
done
grep -q remote.txt "$config"
position remote.txt >/dev/null
snap mounted-server
# Save this location, then test refresh in the non-active DAV pane. No
# monitor or manual reload should be needed to see the uploaded file.
key ctrl+shift+s
key ctrl+a
xdotool type 'Workshop Layout'
key Return
mkdir "$HOME/Upload"
printf 'sample' > "$HOME/Upload/Uploaded.txt"
key 69
key ctrl+l
xdotool type '~/Upload'
key Return
key ctrl+a
gdbus call --session --dest io.github.andershfranzen.Harbor \
    --object-path /io/github/andershfranzen/Harbor/window/1 \
    --method org.gtk.Actions.Activate copy-across '[]' '{}'
for _ in {1..70}; do
    grep -q Uploaded.txt "$config" && break
    sleep .1
done
grep -q Uploaded.txt "$config"
key ctrl+w
position Uploaded.txt >/dev/null
snap uploaded
key alt+Left
position Connected >/dev/null
snap connected-server
click 'View Offline Listing'
position remote.txt >/dev/null
snap offline-listing
key Escape
# A disconnected workspace must remount in the newly opened window.
gio mount -u "$(cat dav)"
sleep .45
key ctrl+alt+w
click 'Workshop Layout'
for _ in {1..20}; do
    if position Uploaded.txt >/dev/null 2>&1; then break; fi
    sleep .15
done
position Uploaded.txt >/dev/null
snap restored-remote
# Move both test files out of the share. The inactive source must be
# refreshed even when the backend cannot supply an Undo identity.
mkdir "$HOME/Received"
key 69
key ctrl+l
xdotool type '~/Received'
key Return
key 72
key ctrl+a
key ctrl+x
key 72
key ctrl+v
for _ in {1..80}; do
    if [[ -s "$HOME/Received/remote.txt" && -s "$HOME/Received/Uploaded.txt" ]] &&
            ! grep -q Uploaded.txt "$config"; then break; fi
    sleep .1
done
cmp "$HOME/Upload/Uploaded.txt" "$HOME/Received/Uploaded.txt"
grep -q 'Harbor remote test' "$HOME/Received/remote.txt"
grep -Fq '"rows":[]' "$config"
snap moved-remote
key ctrl+w
key ctrl+w
# Navigation in a new window must work while the mounted share is silent.
kill -STOP "$server"
timeout 5s "$binary" --new-window "$(cat dav)"
# Inspect the active window only. Searching the full X tree races the
# destruction of the workspace window just closed above.
wait_title() {
    for _ in {1..45}; do
        if xdotool getactivewindow getwindowname 2>/dev/null | grep -q "^$1"; then return 0; fi
        sleep .1
    done
    echo "Expected active window starting with $1" >&2
    return 1
}
wait_title 'dav://'
key alt+Home
wait_title 'Home'
kill -CONT "$server"
key ctrl+w
click 'Edit Server'
click Forget
grep -Fxq '[]' "$config"
key ctrl+w
wait "$pid"
! grep -Eq 'panicked|CRITICAL' app.log || exit 1
echo 'Server checks passed'
TEST
