#!/usr/bin/env bash
# Exercise real GTK drags in both directions on a private headless GNOME desktop.
set -euo pipefail
binary=$(realpath "${1:-target/debug/harbor}")
test -x "$binary"
peer=$(realpath "$(dirname "$0")/wayland-drop.py")
root=$(mktemp -d)
trap 'rm -rf -- "$root"' EXIT
mkdir -p "$root"/{home/Drops,run,config/harbor,data,cache,state}
chmod 700 "$root/run"
echo 'Wayland file transfer' > "$root/home/External file.txt"
echo '{"width":900,"height":550,"list":false}' > "$root/config/harbor/settings.json"
timeout 40s env -i HARBOR_DISABLE_TAILSCALE=1 HOME="$root/home" USER="$(id -un)" PATH=/usr/bin:/bin LANG=C.UTF-8 \
    XDG_RUNTIME_DIR="$root/run" XDG_CONFIG_HOME="$root/config" XDG_DATA_HOME="$root/data" \
    XDG_CACHE_HOME="$root/cache" XDG_STATE_HOME="$root/state" XDG_SESSION_TYPE=wayland \
    XDG_CURRENT_DESKTOP=GNOME GDK_BACKEND=wayland WAYLAND_DISPLAY=wayland-harbor-drop \
    GSK_RENDERER=cairo GTK_A11Y=none GSETTINGS_BACKEND=keyfile LIBGL_ALWAYS_SOFTWARE=1 \
    dbus-run-session -- bash -eu -s -- "$binary" "$peer" <<'INNER'
export DBUS_SYSTEM_BUS_ADDRESS="$DBUS_SESSION_BUS_ADDRESS"
dbus-update-activation-environment DBUS_SYSTEM_BUS_ADDRESS
gsettings set org.gnome.desktop.interface enable-hot-corners false
gnome-shell --wayland --headless --no-x11 --virtual-monitor 1280x800 \
    --wayland-display="$WAYLAND_DISPLAY" > "$HOME/shell.log" 2>&1 &
export shell=$!
cleanup() {
    if [[ $? != 0 ]]; then tail -30 "$HOME/shell.log"; fi
    if [[ -f $HOME/app.log ]]; then cat "$HOME/app.log"; fi
    if [[ -n ${app:-} ]]; then kill "$app" 2>/dev/null || true; fi
    kill "$shell" 2>/dev/null || true
    wait "$shell" || true
}
trap cleanup EXIT
gdbus wait --session --timeout 12 org.gnome.Shell
sleep 2
"$1" "$HOME/Drops" > "$HOME/app.log" 2>&1 &
app=$!
sleep 1.5
python3 "$2"
cmp "$HOME/External file.txt" "$HOME/Drops/External file.txt"
test ! -L "$HOME/Drops/External file.txt"
"$1" --quit
wait "$app"
unset app
! grep -Eq 'panicked|CRITICAL' "$HOME/app.log" || exit 1
echo 'Wayland cross-application drag passed'
INNER
