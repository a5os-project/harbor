#!/usr/bin/env bash
# The GTK test edits the shared bookmark file. Always give it a private home.
set -euo pipefail
binary=$(cargo test --locked -j 3 --bin harbor "$@" --no-run --message-format=json | python3 -c '
import json,sys
for line in sys.stdin:
    obj = json.loads(line)
    if obj.get("executable") and obj["target"]["name"] == "harbor":
        print(obj["executable"])
')
root=$(mktemp -d)
trap 'rm -rf -- "$root"' EXIT
mkdir -m 700 "$root"/{home,run,config,data,cache,state} "$root/home/Documents" "$root/config/gtk-3.0"
env -i HOME="$root/home" USER=fixture PATH=/usr/bin:/bin LANG=C.UTF-8 \
    XDG_RUNTIME_DIR="$root/run" XDG_CONFIG_HOME="$root/config" XDG_DATA_HOME="$root/data" \
    XDG_CACHE_HOME="$root/cache" XDG_STATE_HOME="$root/state" GDK_BACKEND=x11 GSK_RENDERER=cairo \
    GIO_USE_VFS=local GIO_USE_VOLUME_MONITOR=unix GTK_A11Y=none GSETTINGS_BACKEND=memory \
    DBUS_SYSTEM_BUS_ADDRESS=unix:path="$root/no-system-bus" HARBOR_DISABLE_TAILSCALE=1 HARBOR_PLACES_FIXTURE=1 \
    timeout 15s xvfb-run -a dbus-run-session -- "$binary" --ignored --exact places::tests::sidebar_startup_and_refresh
