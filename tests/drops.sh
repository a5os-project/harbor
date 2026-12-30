#!/usr/bin/env bash
# Real GTK drops against the integrated app using a private home, bus and X server.
# Run tests/drops.sh [path-to-harbor] after building. Needs Xvfb, xdotool,
# Openbox, dbus-run-session and Debian’s python3-gi with the GTK 4 typelib.
set -euo pipefail
binary=$(realpath "${1:-target/debug/harbor}")
test -x "$binary"
root=$(mktemp -d)
trap 'rm -rf -- "$root"' EXIT
export binary root
export HOME=$root/home XDG_RUNTIME_DIR=$root/run XDG_CONFIG_HOME=$root/config XDG_DATA_HOME=$root/data XDG_CACHE_HOME=$root/cache XDG_STATE_HOME=$root/state
export HARBOR_DISABLE_TAILSCALE=1 GDK_BACKEND=x11 GSK_RENDERER=cairo GTK_A11Y=none GSETTINGS_BACKEND=memory LC_ALL=C.UTF-8 GDK_SCALE=1 GDK_DPI_SCALE=1
unset DISPLAY WAYLAND_DISPLAY SESSION_MANAGER DBUS_SESSION_BUS_ADDRESS AT_SPI_BUS_ADDRESS XAUTHORITY GNOME_DESKTOP_SESSION_ID
mkdir -p "$HOME/Drops/Target" "$root"/{run,config/harbor,data,cache,state}
chmod 700 "$root/run"
printf '%s\n' '{"hover":false,"list":true,"tree":false,"zoom":80,"width":1100,"height":720}' > "$XDG_CONFIG_HOME/harbor/settings.json"
for item in Copy Link Move Shift; do
    printf 'Harbor fixture %s\n' "$item" > "$HOME/Drops/$item.txt"
done
printf 'External GTK file\n' > "$HOME/External file.txt"

timeout 55s xvfb-run -a -s '-screen 0 1520x840x24 -nolisten tcp' dbus-run-session -- bash -euo pipefail <<'INNER'
openbox --sm-disable >"$root/wm.log" 2>&1 &
wm=$!
"$binary" "$HOME/Drops" >"$root/app.log" 2>&1 &
app=$!
cleanup() {
    if [[ -n ${source_pid:-} ]]; then kill "$source_pid" 2>/dev/null || true; fi
    kill "$app" "$wm" 2>/dev/null || true
    cat "$root/app.log"
    if [[ -f $root/peer.log ]]; then cat "$root/peer.log"; fi
}
trap cleanup EXIT
window=$(xdotool search --sync --onlyvisible --name 'Drops — Files' | head -1)
xdotool windowactivate --sync "$window"
xdotool windowmove "$window" 12 30
sleep .65
cd "$HOME/Drops" || exit

# Window-relative coordinates at the configured zoom. Folders sort first.
# Enter modifiers after crossing the drag threshold to avoid binding them to
# the initial selection or to a window manager gesture.
drag() {
    local y=$1 mode=$2
    xdotool mousemove --window "$window" 330 "$y" sleep .11 mousedown 1 sleep .12 \
        mousemove --window "$window" 390 "$y" sleep .12
    case "$mode" in
        copy) xdotool keydown Control_L ;;
        link) xdotool keydown Control_L keydown Shift_L ;;
        shift) xdotool keydown Shift_L ;;
        ask) xdotool keydown Alt_L ;;
    esac
    xdotool mousemove --window "$window" 355 108 sleep .12 \
        mousemove --window "$window" 322 113 sleep .16
    if [[ $mode == cancel ]]; then xdotool key Escape sleep .18; fi
    xdotool mouseup 1 sleep .15
    case "$mode" in
        copy) xdotool keyup Control_L ;;
        link) xdotool keyup Shift_L keyup Control_L ;;
        shift) xdotool keyup Shift_L ;;
        ask) xdotool keyup Alt_L ;;
    esac
}
await_file() {
    for _ in {1..60}; do
        if [[ -f $1 ]]; then sleep .4; return; fi
        sleep .1
    done
    echo "Missing expected file $1" >&2
    find "$HOME/Drops" -maxdepth 2 -ls >&2
    return 1
}
echo 'Escape during a drag'
drag 161 cancel
sleep .5
if [[ ! -f Copy.txt || -e Target/Copy.txt ]]; then
    echo "Escape should have cancelled this drag" >&2
    find . -maxdepth 2 -ls >&2
    exit 1
fi

echo 'Ctrl copies'
drag 161 copy
await_file Target/Copy.txt
cmp Copy.txt Target/Copy.txt
test ! -L Target/Copy.txt

echo 'Ctrl+Shift links'
drag 210 link
await_file 'Target/Link to Link.txt'
test -L 'Target/Link to Link.txt'
test 'Target/Link to Link.txt' -ef Link.txt

echo 'Shift moves'
drag 308 shift
await_file Target/Shift.txt
test ! -e Shift.txt
grep -qx 'Harbor fixture Shift' Target/Shift.txt

echo 'Unmodified same-filesystem drag moves'
drag 259 move
await_file Target/Move.txt
test ! -e Move.txt
grep -qx 'Harbor fixture Move' Target/Move.txt

echo 'Alt asks and cancel leaves the source alone'
drag 210 ask
for _ in {1..30}; do
    [[ $(xdotool getactivewindow) != "$window" ]] && break
    sleep .1
done
test "$(xdotool getactivewindow)" != "$window"
xdotool key Escape
sleep .45
test -f Link.txt
test ! -e Target/Link.txt
test "$(xdotool getactivewindow)" = "$window"

# A second GTK process exercises cross-application text/uri-list negotiation.
# A COPY-only source must never have the original removed, even on this volume.
echo 'Receiving a file from another GTK application'
/usr/bin/python3 - >"$root/peer.log" 2>&1 <<'PEER' &
from pathlib import Path
import gi

gi.require_version("Gtk", "4.0")
gi.require_version("Gdk", "4.0")
from gi.repository import Gdk, Gio, GLib, Gtk

Gtk.init()
window = Gtk.Window(title="Harbor drag peer")
window.set_default_size(250, 200)
box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, homogeneous=True)
window.set_child(box)
send = Gtk.Label(label="Drag a file from here")
receive = Gtk.Label(label="Drop a file here")
box.append(send)
box.append(receive)
file = Gio.File.new_for_path(str(Path.home() / "External file.txt"))
drag = Gtk.DragSource(actions=Gdk.DragAction.COPY)
drag.set_content(Gdk.ContentProvider.new_for_value(Gdk.FileList.new_from_array([file])))
send.add_controller(drag)

def accept(target, files, x, y):
    items = files.get_files()
    if len(items) != 1 or items[0].get_basename() != "Copy.txt":
        return False
    dest = Gio.File.new_for_path(str(Path.home() / "Received.txt"))
    return items[0].copy(dest, Gio.FileCopyFlags.NONE, None, None, None)

drop = Gtk.DropTarget.new(Gdk.FileList, Gdk.DragAction.COPY)
drop.connect("drop", accept)
receive.add_controller(drop)
window.present()
GLib.MainLoop().run()
PEER
source_pid=$!
peer=$(xdotool search --sync --onlyvisible --name '^Harbor drag peer$' | head -1)
xdotool windowmove "$peer" 1180 350
sleep .45
xdotool mousemove --window "$peer" 110 55 mousedown 1 sleep .12 \
    mousemove --window "$peer" 72 55 sleep .15 \
    mousemove --window "$window" 550 190 sleep .15 \
    mousemove --window "$window" 350 112 sleep .18 \
    mousemove --window "$window" 326 112 sleep .15 mouseup 1
await_file 'Target/External file.txt'
cmp "$HOME/External file.txt" 'Target/External file.txt'
test ! -L 'Target/External file.txt'

echo 'Sending a file to another GTK application'
xdotool windowactivate --sync "$window"
sleep .35
xdotool mousemove --window "$window" 330 161 sleep .1 click 1 sleep .65 mousedown 1 sleep .22 \
    mousemove --window "$window" 380 161 sleep .2 mousemove --window "$window" 835 260 sleep .15 \
    mousemove --window "$peer" 50 145 sleep .15 \
    mousemove --window "$peer" 110 151 sleep .16 mouseup 1
await_file "$HOME/Received.txt"
cmp Copy.txt "$HOME/Received.txt"
"$binary" --quit
wait "$app"
! grep -Eq 'panicked|CRITICAL|Traceback' "$root/app.log" "$root/peer.log" || exit 1
echo 'Drag and drop checks passed'
INNER
