#!/usr/bin/env bash
# Run with a private home, session bus and X server, including all GVfs processes.
set -euo pipefail
binary=$(realpath "${1:-target/debug/harbor}")
shots=${HARBOR_SCREENSHOTS:-}
root=$(mktemp -d)
trap 'rm -rf -- "$root"' EXIT
export HOME=$root/home XDG_RUNTIME_DIR=$root/run XDG_CONFIG_HOME=$root/config XDG_DATA_HOME=$root/data XDG_CACHE_HOME=$root/cache
export HARBOR_DISABLE_TAILSCALE=1 GDK_BACKEND=x11 GSK_RENDERER=cairo GTK_A11Y=none GSETTINGS_BACKEND=memory
unset DISPLAY WAYLAND_DISPLAY XAUTHORITY SESSION_MANAGER DBUS_SESSION_BUS_ADDRESS AT_SPI_BUS_ADDRESS
mkdir -p "$HOME"/{Desktop,Documents,Downloads,Music,Pictures,Videos,Projects} "$root"/{run,config,data,cache}
chmod 700 "$root/run"
for d in Desktop Documents Downloads Music Pictures Videos; do
    echo "XDG_${d^^}_DIR=\"\$HOME/$d\""
done > "$XDG_CONFIG_HOME/user-dirs.dirs"
echo 'lighthouse' > "$HOME/Documents/sample.txt"
echo 'test' > "$HOME/.invisible"
touch "$HOME/Notes.txt"
export binary shots root
export scenario=${2:-basic}
export fixture
fixture="$(realpath "$(dirname "$0")/dav_fixture.py")"
timeout 65s xvfb-run -a -s '-screen 0 1240x840x24 -nolisten tcp' dbus-run-session -- bash -eu <<'INNER'
openbox --sm-disable >"$root/wm.log" 2>&1 &
"$binary" "$HOME" >"$root/app.log" 2>&1 &
pid=$!
trap 'kill "$pid" 2>/dev/null || true; cat "$root/app.log"' EXIT
xdotool search --sync --onlyvisible --name 'Home — Files' >/dev/null
sleep .5
key(){ xdotool key --clearmodifiers "$@"; sleep .3; }
type(){ xdotool type --delay 10 "$1"; sleep .2; }
go(){ key ctrl+l; type "$1"; key Return; sleep .4; }
snap(){
    sleep .35
    if [[ -n "$shots" ]];then
        mkdir -p "$shots"
        import -window root "$shots/$1.png"
    fi
}
case "$scenario" in
archive)
/usr/bin/python3 - <<'PY'
import zipfile
from pathlib import Path
with zipfile.ZipFile(Path.home() / "Projects" / "bundle.zip", "w") as archive:
    archive.writestr("folder/hello.txt", "Harbor archive")
PY
go '~/Projects'
key ctrl+a; key Return; sleep 1; snap extracted
grep -q 'Harbor archive' "$HOME/Projects/bundle/folder/hello.txt"
key ctrl+z; sleep .6; snap archive-undo
test ! -e "$HOME/Projects/bundle"
test -f "$HOME/Projects/bundle.zip"
key ctrl+shift+z; sleep .7; snap archive-redo
grep -q 'Harbor archive' "$HOME/Projects/bundle/folder/hello.txt"
;;
folder-view)
key ctrl+1
go '~/Documents'
xdotool mousemove 1000 88 click 1; sleep .5; snap layout-menu
xdotool mousemove 956 625 click 1; sleep .3
key ctrl+2; key ctrl+plus; snap custom-layout
go '~/Projects'; snap shared-layout
go '~/Documents'; snap restored-layout
/usr/bin/python3 - <<'PY'
from pathlib import Path
import os, json
config = json.loads((Path(os.environ["XDG_CONFIG_HOME"]) / "harbor/settings.json").read_text())
assert not config["list"] and config["zoom"] == 80, config
view = config["folder_views"][(Path.home() / "Documents").as_uri()]
assert view["list"] and view["zoom"] == 96
PY
;;
filters)
go '~/Documents'
key ctrl+shift+f; sleep .3
xdotool getactivewindow getwindowname | grep -q 'Home'
snap filters
xdotool mousemove 374 127 click 1
snap popover
xdotool mousemove 435 210 click 1; sleep .3
type text/plain; sleep .4; snap types; key Down; key Return; sleep .4; snap picked
xdotool mousemove 435 348 click 1; sleep .3; snap when
key End; key Return; sleep .4; snap calendar
key Escape; sleep .3; snap filtered
xdotool mousemove 392 245 click 1
key space; sleep .3; snap filtered-preview
xdotool getactivewindow getwindowname | grep -q 'sample.txt'
key space; key Escape; key ctrl+w
;;
content)
/usr/bin/python3 - <<'PY'
from pathlib import Path
import cairo, zipfile
base = Path.home() / "Projects"
with zipfile.ZipFile(base / "manifest.odt", "w") as archive:
    archive.writestr("mimetype", "application/vnd.oasis.opendocument.text")
    archive.writestr("content.xml", "<document><p>Lighthouse &amp; Sea</p></document>")
with cairo.PDFSurface(str(base / "chart.pdf"), 240, 150) as surface:
    context = cairo.Context(surface)
    context.move_to(20, 75)
    context.show_text("Lighthouse")
    context.show_page()
PY
key ctrl+f; type lighthouse
xdotool mousemove 434 127 click 1; sleep 2
snap contents
xdotool mousemove 401 202 click 1
key ctrl+a; key ctrl+c; go '~/Downloads'; key ctrl+v; sleep 1
for f in chart.pdf manifest.odt; do
    cmp "$HOME/Projects/$f" "$HOME/Downloads/$f"
done
cmp "$HOME/Documents/sample.txt" "$HOME/Downloads/sample.txt"
test "$(find "$HOME/Downloads" -type f | wc -l)" = 3
;;
preview)
echo 'second' > "$HOME/Documents/second.txt"
go '~/Documents'
xdotool mousemove 393 170 click 1
key space
xdotool getactivewindow getwindowname | grep -q sample.txt
key Right; snap preview
xdotool getactivewindow getwindowname | grep -q second.txt
key f; sleep .4
snap fullscreen
xprop -id "$(xdotool getactivewindow)" _NET_WM_STATE | grep -q FULLSCREEN
key f; key space
key alt+Up; key alt+Left
xdotool getactivewindow getwindowname | grep -q Documents
xdotool mousemove 637 85 click 3
snap breadcrumb
key Escape
;;
hover)
key ctrl+1
# Notes.txt starts the second row. Drag it over Documents, then cancel.
xdotool mousemove 362 289 mousedown 1
sleep .2
xdotool mousemove 417 240
sleep .25
xdotool mousemove 482 170
sleep .2
xdotool mousemove 484 174
sleep 1.4
snap hover
xdotool key Escape; sleep .3; xdotool mouseup 1; sleep .4
xdotool getactivewindow getwindowname | grep -q Documents
test -f "$HOME/Notes.txt"
test ! -e "$HOME/Documents/Notes.txt"
;;
remote|remote-auth|remote-archive)
args=()
if [[ "$scenario" == remote-auth ]]; then args+=(--authenticated); fi
if [[ "$scenario" == remote-archive ]]; then args+=(--archives); fi
python3 "$fixture" "$root/dav" "${args[@]}" &
server=$!
trap 'kill "$server" "$pid" 2>/dev/null || true; cat "$root/app.log"' EXIT
for _ in {1..50}; do
    [[ -s "$root/dav" ]] && break
    sleep .1
done
uri=$(cat "$root/dav")
main=$(xdotool getactivewindow)
go "$uri"; sleep 1
if [[ "$scenario" == remote-auth ]]; then
    snap login
    # GTK's password prompt has no window title. Confirm it belongs to Harbor
    # and keep the default "Forget password immediately" option.
    dialog=$(xdotool getactivewindow)
    xprop -id "$dialog" WM_TRANSIENT_FOR | grep -q " $(printf '0x%x' "$main")$"
    type harbor; key Tab; type seashell; key Return; sleep 1
fi
snap remote
if [[ "$scenario" == remote-archive ]]; then
    key ctrl+a
    gdbus call --session --dest io.github.andershfranzen.Harbor \
        --object-path /io/github/andershfranzen/Harbor/window/1 \
        --method org.gtk.Actions.Activate compress '[]' '{}'
    sleep .5
    key ctrl+a; type 'bundle'; key Return
    sleep 1; snap remote-zip
    gio cat "${uri}bundle.zip" > "$root/bundle.zip"
    python3 -m zipfile -t "$root/bundle.zip"
    key ctrl+s; type '*.zip'; key Return; key Return
    sleep 1; snap remote-extracted
    printf 'Harbor remote test\n' > "$root/expected"
    gio cat "${uri}bundle/remote.txt" | cmp - "$root/expected"
    go '~'
else
key ctrl+a; key ctrl+c; go '~/Downloads'; key ctrl+v; sleep .7; snap copied
printf 'Harbor remote test\n' | cmp - "$HOME/Downloads/remote.txt"
if [[ "$scenario" == remote-auth ]]; then
    go '~/Documents'
    key ctrl+a; key ctrl+c; go "$uri"; key ctrl+v; sleep 1; snap uploaded
    gio cat "${uri}sample.txt" | cmp - "$HOME/Documents/sample.txt"
fi
fi
gio mount -u "$uri"
;;
groups)
echo hello > "$HOME/Documents/other.txt"
go '~/Documents'
key ctrl+d; sleep .4
key ctrl+a; key F2; snap batch
key ctrl+a; type 'Frame ###'; snap edited
key Return; sleep 1
test -f "$HOME/Documents/Frame 001.txt"
key ctrl+z; sleep .6; test -f "$HOME/Documents/sample.txt"
key ctrl+a; key ctrl+g; key ctrl+a; type Group; key Return; sleep .8
test -e "$HOME/Documents/Group/sample.txt"
key ctrl+2; key ctrl+comma; snap prefs2
xdotool mousemove 848 443 click 1
key Escape; snap tree
grep -q '"tree": true' "$XDG_CONFIG_HOME/harbor/settings.json"
xdotool mousemove 312 172 click 1; sleep .6; snap expanded
# Verify that expanding the row exposed the first child.
xdotool mousemove 429 221 click 1
key space
xdotool getactivewindow getwindowname | grep -q 'other.txt'
key space
;;
basic)
# Editing a path must keep Space and Ctrl+A in the entry.
mkdir -p "$HOME/Projects/Weekend trips"
key ctrl+l; type wrong; key ctrl+a; type '~/Projects/Weekend trips'; key Return
xdotool getactivewindow getwindowname | grep -q 'Weekend trips'
key alt+Home
key ctrl+1
snap grid
key ctrl+l; type '~/Docu'; key Tab; key Return
sleep .5
xdotool getactivewindow getwindowname | grep -q 'Documents'
key ctrl+a
key ctrl+l; key Delete; key Escape
test -f "$HOME/Documents/sample.txt"
key ctrl+a; key ctrl+c
go '~/Downloads'
key ctrl+v; sleep .5
cmp "$HOME/Documents/sample.txt" "$HOME/Downloads/sample.txt"
key ctrl+a; key F2; key ctrl+a; type renamed.txt; key Return; sleep .5
test -f "$HOME/Downloads/renamed.txt"
key ctrl+z; sleep .5
test -f "$HOME/Downloads/sample.txt"
key ctrl+shift+n; key ctrl+a; type Created; key Return; sleep .5
test -d "$HOME/Downloads/Created"
key ctrl+t; key alt+Up; key ctrl+2; snap list
key ctrl+f; type sample; sleep .6; snap search
# Returning to a live query from the location bar must preserve its results.
key ctrl+l; key ctrl+f; key Down; key space
xdotool getactivewindow getwindowname | grep -q sample.txt
key space
key Escape; key ctrl+s; type '*.txt'; key Return
snap pattern
key Escape; key ctrl+w
;;
*) exit 2 ;;
esac
key ctrl+w
wait "$pid"
! grep -Eq 'panicked|CRITICAL' "$root/app.log" || exit 1
echo 'Desktop checks passed'
INNER
