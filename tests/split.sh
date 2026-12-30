#!/usr/bin/env bash
# Private bus, session and test files for dual-pane transfers.
set -euo pipefail
binary=$(realpath "${1:-target/debug/harbor}")
root=$(mktemp -d)
trap 'rm -rf -- "$root"' EXIT
mkdir -m 700 "$root"/{home,run,config,data,cache,state} "$root/home"/{Documents,Downloads}
printf 'logs' > "$root/home/Documents/Report.txt"
printf 'sample' > "$root/home/Downloads/Photo.jpg"
env -i HOME="$root/home" USER="$(id -un)" PATH=/usr/bin:/bin LANG=C.UTF-8 \
    XDG_RUNTIME_DIR="$root/run" XDG_CONFIG_HOME="$root/config" XDG_DATA_HOME="$root/data" \
    XDG_CACHE_HOME="$root/cache" XDG_STATE_HOME="$root/state" GDK_BACKEND=x11 GSK_RENDERER=cairo \
    GIO_USE_VFS=local GIO_USE_VOLUME_MONITOR=unix GTK_A11Y=none GSETTINGS_BACKEND=memory \
    HARBOR_DISABLE_TAILSCALE=1 binary="$binary" shots="${HARBOR_SCREENSHOTS:-}" \
    timeout 45s xvfb-run -a -s '-screen 0 1240x840x24 -nolisten tcp' dbus-run-session -- bash -eu <<'TEST'
cd "$XDG_STATE_HOME"
openbox --sm-disable >wm.log 2>&1 &
"$binary" "$HOME/Documents" >app.log 2>&1 &
pid=$!
trap 'kill "$pid" 2>/dev/null || true; cat app.log' EXIT
xdotool search --sync --onlyvisible --name 'Documents — Files' >/dev/null
sleep .5
key() { xdotool key --clearmodifiers "$@"; sleep .3; }
snap() {
    if [[ -n "$shots" ]]; then mkdir -p "$shots"; import -window root "$shots/$1.png"; fi
}
title() { xdotool getactivewindow getwindowname | grep -Fx "$1 — Files"; }
action() {
    gdbus call --session --dest io.github.andershfranzen.Harbor \
        --object-path /io/github/andershfranzen/Harbor/window/1 \
        --method org.gtk.Actions.Activate "$1" '[]' '{}'
    sleep .5
}
# XKB also maps the named function keys with Alt. Use F3 and F6 by keycode.
key 69
snap start
key ctrl+l
xdotool type '~/Downloads'
key Return
snap split
title Downloads
key 72
snap switched
title Documents
key ctrl+a
action copy-across
cmp "$HOME/Documents/Report.txt" "$HOME/Downloads/Report.txt"
mkdir "$HOME"/{Documents,Downloads}/Shared
printf scan > "$HOME/Documents/Shared/Nested.txt"
printf old > "$HOME/Downloads/Unchanged.txt"
printf new > "$HOME/Documents/Unchanged.txt"
touch -r "$HOME/Documents/Unchanged.txt" "$HOME/Downloads/Unchanged.txt"
key ctrl+shift+69
sleep .45
snap compare
xdotool getactivewindow getwindowname | grep -Fx "Compare Folders"
# Same-length different data is detected even with an identical timestamp.
xdotool mousemove 328 295 click 1
sleep .5
snap verified
xdotool mousemove 872 184 click 1
for _ in {1..100}; do
    [[ -e "$HOME/Downloads/Shared/Nested.txt" ]] && break
    sleep .05
done
cmp "$HOME"/{Documents,Downloads}/Shared/Nested.txt
test "$(cat "$HOME/Downloads/Unchanged.txt")" = old
test "$(cat "$HOME/Downloads/Photo.jpg")" = sample
title Documents
key 72
title Downloads
key ctrl+t
key alt+Up
title Home
key ctrl+w
title Downloads
key ctrl+w
title Documents
key 69
key ctrl+l
xdotool type '~/Downloads'
key Return
key 69
snap merged
title Downloads
key ctrl+w
title Documents
# Detaching the last tab on one side keeps the source window open.
key 69
key ctrl+l
xdotool type '~/Downloads'
key Return
action detach
snap detached
title Downloads
xdotool search --onlyvisible --name 'Documents — Files' >/dev/null
key ctrl+w
title Documents
mkdir "$HOME/Other"
printf move > "$HOME/Other/ToMove"
key 69
key ctrl+l
xdotool type '~/Other'
key Return
key ctrl+a
action move-across
cmp <(printf move) "$HOME/Documents/ToMove"
test ! -e "$HOME/Other/ToMove"
# Refreshing a destination with a prior selection must not transfer focus.
title Other
# All tabs survive merging panes, with the original active tab selected.
key 72
title Documents
key ctrl+t
key alt+Up
title Home
key 72
title Other
key 69
snap mergedmulti
title Other
key ctrl+w
title Documents
key ctrl+w
title Home
# A single folder selection would open that folder on the other side.
key ctrl+a
key 69
title Home
key 69
title Home
key ctrl+w
wait "$pid"
! grep -Eq 'panicked|CRITICAL' app.log || exit 1
echo 'Split view checks passed'
TEST
