#!/usr/bin/env bash
# The GTK test changes the clipboard and must run on its own display.
set -euo pipefail
test_name=view::cut::tests::clipboard_move_updates_live_and_rebound_cells
binary=$(cargo test --locked --bin harbor "$@" --no-run --message-format=json | python3 -c '
import json,sys
for line in sys.stdin:
    obj = json.loads(line)
    if obj.get("executable") and obj["target"]["name"] == "harbor":
        print(obj["executable"])
')
root=$(mktemp -d)
trap 'rm -rf -- "$root"' EXIT
export HOME=$root XDG_RUNTIME_DIR=$root/run XDG_DATA_HOME=$root/data XDG_CONFIG_HOME=$root/config XDG_CACHE_HOME=$root/cache XDG_STATE_HOME=$root/state
mkdir -m 700 "$XDG_RUNTIME_DIR"
unset DISPLAY WAYLAND_DISPLAY DBUS_SESSION_BUS_ADDRESS SESSION_MANAGER XAUTHORITY
export GDK_BACKEND=x11 GSK_RENDERER=cairo GTK_A11Y=none GSETTINGS_BACKEND=memory HARBOR_CUT_FIXTURE=1
timeout 30s xvfb-run -a dbus-run-session -- "$binary" --ignored --exact "$test_name"
export HARBOR_VIEW_FIXTURE=1 HARBOR_DISABLE_TAILSCALE=1
timeout 30s xvfb-run -a dbus-run-session -- "$binary" --ignored --exact view::motion::navigation_keeps_focus_and_honors_reduced_motion

# Hold the first network mount until the view has navigated away. Only the
# network backend is registered, so it cannot start LAN discovery services.
mkdir "$root/mounts"
cat > "$root/mounts/network.mount" <<EOF
[Mount]
Type=network
Exec=/bin/bash $root/network
AutoMount=true
EOF
cat > "$root/network" <<'BACKEND'
touch "$GVFS_MOUNTABLE_DIR/started"
until [[ -e "$GVFS_MOUNTABLE_DIR/resume" ]]; do
    [[ -d "$GVFS_MOUNTABLE_DIR" ]] || exit 1
    sleep .05
done
exec /usr/libexec/gvfsd-network "$@"
BACKEND
GVFS_MOUNTABLE_DIR="$root/mounts" timeout 15s xvfb-run -a dbus-run-session -- \
    "$binary" --ignored --exact view::motion::network_discovery_does_not_block_navigation

GIO_USE_VFS=local GDK_SCALE=1 timeout 60s xvfb-run -a dbus-run-session -- "$binary" --ignored --exact view::motion::large_collection --nocapture
GIO_USE_VFS=local timeout 30s xvfb-run -a dbus-run-session -- "$binary" --ignored --exact view::thumbnails::many_thumbnails_bound_open_streams
