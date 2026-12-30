#!/usr/bin/env bash
# Real concurrent transfers on a private display and disposable GVfs mount.
set -euo pipefail
binary=$(cargo test --locked --no-run --message-format=json-render-diagnostics | python3 -c '
import json,sys
for line in sys.stdin:
    obj = json.loads(line)
    if obj.get("executable") and obj["target"]["name"] == "harbor":
        print(obj["executable"])
')
root=$(mktemp -d)
cleanup() {
    if [[ -n ${server:-} ]]; then
        kill "$server" 2>/dev/null || true
        wait "$server" 2>/dev/null || true
    fi
    if [[ -s "$root/dav.log" && ${show_log:-yes} == yes ]]; then cat "$root/dav.log"; fi
    rm -rf -- "$root"
}
trap cleanup EXIT
export HOME=$root XDG_RUNTIME_DIR=$root/run XDG_DATA_HOME=$root/data XDG_CONFIG_HOME=$root/config XDG_CACHE_HOME=$root/cache XDG_STATE_HOME=$root/state
mkdir -m 700 "$XDG_RUNTIME_DIR"
unset DISPLAY WAYLAND_DISPLAY DBUS_SESSION_BUS_ADDRESS SESSION_MANAGER XAUTHORITY
export GDK_BACKEND=x11 GSK_RENDERER=cairo GTK_A11Y=none GSETTINGS_BACKEND=memory
python3 "$(dirname "$0")/dav_fixture.py" --slow --archives "$root/address" > "$root/dav.log" 2>&1 &
server=$!
for _ in {1..100}; do [[ -s "$root/address" ]] && break; sleep .05; done
HARBOR_JOBS_DAV=$(cat "$root/address")
export HARBOR_JOBS_DAV binary
timeout 35s xvfb-run -a -s '-screen 0 960x750x24 -nolisten tcp' dbus-run-session -- bash -eu <<'INNER'
gio mount "$HARBOR_JOBS_DAV"
trap 'gio mount -u "$HARBOR_JOBS_DAV"' EXIT
"$binary" --ignored --exact ops::progress::tests::parallel_jobs_and_shared_history --nocapture
G_DEBUG=fatal-criticals "$binary" --ignored --exact ops::transfers::tests::transfers_window_queue_pause_and_cancel --nocapture
G_DEBUG=fatal-criticals "$binary" --ignored --exact ops::archive::publish::tests::webdav_archive_output --nocapture
INNER
show_log=no
