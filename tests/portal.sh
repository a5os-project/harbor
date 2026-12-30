#!/usr/bin/env bash
# Act as the broker on an isolated bus and activate the actual backend service.
set -euo pipefail
cd "$(dirname "$0")/.."
binary=$(realpath "${1:-target/debug/harbor}")
root=$(mktemp -d)
trap 'rm -rf -- "$root"' EXIT
mkdir -m700 "$root"/{home,run,config,data,cache,state}
mkdir -p "$root/data/dbus-1/services" "$root/home"/{Documents,Downloads,Music,Pictures,Videos}
service=org.freedesktop.impl.portal.desktop.harbor
grep -Fxq "DBusName=$service" data/harbor.portal
sed "s|/usr/bin/harbor|$binary|" "data/$service.service" >"$root/data/dbus-1/services/$service.service"
if ! env -i HOME="$root/home" PATH=/usr/bin:/bin LANG=C.UTF-8 \
    XDG_RUNTIME_DIR="$root/run" XDG_CONFIG_HOME="$root/config" XDG_DATA_HOME="$root/data" \
    XDG_CACHE_HOME="$root/cache" XDG_STATE_HOME="$root/state" GDK_BACKEND=x11 GSK_RENDERER=cairo \
    GIO_USE_VFS=local GTK_A11Y=none GSETTINGS_BACKEND=memory shots="${HARBOR_SCREENSHOTS:-}" \
    timeout 55s xvfb-run -a dbus-run-session -- bash -eu >"$root/log" 2>&1 <<'TEST'
openbox --sm-disable >/dev/null 2>&1 &
xmessage -title Parent -buttons OK -center Parent >/dev/null 2>&1 &
/usr/bin/python3 -I -u tests/portal.py
TEST
then
    cat "$root/log" >&2
    exit 1
fi
cat "$root/log"
if grep -E 'panicked|CRITICAL|WARNING' "$root/log" |
    grep -vE 'Gdk-WARNING .*gdk_frame_timings_submitted\(\) called on submitted frame\.$'; then exit 1; fi
