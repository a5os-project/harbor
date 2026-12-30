#!/usr/bin/env bash
# End a private session bus while FileManager1 is still held. Keep X alive
# until Harbor exits so a display disconnect cannot mask a D-Bus panic.
set -euo pipefail
binary=$(realpath "${1:-target/debug/harbor}")
root=$(mktemp -d)
trap 'rm -rf -- "$root"' EXIT
mkdir -m 700 "$root"/{home,run,config,data,cache,state}
cat > "$root/bus.conf" <<'BUS'
<busconfig>
  <type>session</type><listen>unix:tmpdir=/tmp</listen><auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*"/><allow receive_sender="*"/><allow own="*"/>
  </policy>
</busconfig>
BUS
env -i HOME="$root/home" XDG_RUNTIME_DIR="$root/run" XDG_CONFIG_HOME="$root/config" \
    XDG_CACHE_HOME="$root/cache" XDG_STATE_HOME="$root/state" XDG_DATA_HOME="$root/data" \
    LANG=C.UTF-8 PATH=/usr/bin:/bin GIO_USE_VOLUME_MONITOR=unix GIO_USE_VFS=local \
    GTK_A11Y=none HARBOR_DISABLE_TAILSCALE=1 GSK_RENDERER=cairo GDK_BACKEND=x11 \
    GSETTINGS_BACKEND=memory timeout 20s xvfb-run -a bash -eu -s -- "$root" "$binary" <<'SESSION'
dbus-daemon --config-file="$1/bus.conf" --nofork --print-address=1 >"$1/address" &
bus=$!
trap 'kill "$bus" 2>/dev/null || true' EXIT
until test -s "$1/address"; do kill -0 "$bus"; sleep .01; done
DBUS_SESSION_BUS_ADDRESS=$(cat "$1/address")
export DBUS_SESSION_BUS_ADDRESS DBUS_SYSTEM_BUS_ADDRESS="$DBUS_SESSION_BUS_ADDRESS"
"$2" --file-manager --no-default-window &
client=$!
gdbus wait --session -t 10 org.freedesktop.FileManager1
kill "$bus"
wait "$bus" || true
trap - EXIT
# GDBus may terminate the application with SIGTERM on disconnect.
status=0
wait "$client" || status=$?
if [[ $status != 0 && $status != 143 ]]; then
    echo "Harbor exited with status $status on session bus loss" >&2
    exit 1
fi
echo 'FileManager1 bus loss passed'
SESSION
