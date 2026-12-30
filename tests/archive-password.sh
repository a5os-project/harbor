#!/usr/bin/env bash
# Create and reopen a password-protected 7z in a disposable desktop session.
set -euo pipefail
binary=$(realpath "${1:-target/debug/harbor}")
shots=${HARBOR_SCREENSHOTS:-}
root=$(mktemp -d)
trap 'rm -rf -- "$root"' EXIT
export HOME=$root/home XDG_RUNTIME_DIR=$root/run XDG_CONFIG_HOME=$root/config XDG_DATA_HOME=$root/data XDG_CACHE_HOME=$root/cache
export HARBOR_DISABLE_TAILSCALE=1 GDK_BACKEND=x11 GSK_RENDERER=cairo GTK_A11Y=none GSETTINGS_BACKEND=memory
unset DISPLAY WAYLAND_DISPLAY XAUTHORITY SESSION_MANAGER DBUS_SESSION_BUS_ADDRESS AT_SPI_BUS_ADDRESS
mkdir -p "$HOME/Documents" "$root"/{run,config,data,cache}
chmod 700 "$root/run"
printf 'XDG_DOCUMENTS_DIR="%s/Documents"\n' "$HOME" > "$XDG_CONFIG_HOME/user-dirs.dirs"
echo 'Harbor archive fixture' > "$HOME/Documents/sample.txt"
export binary shots root
timeout 65s xvfb-run -a -s '-screen 0 1240x840x24 -nolisten tcp' dbus-run-session -- bash -euo pipefail <<'INNER'
openbox --sm-disable >"$root/wm.log" 2>&1 &
wm=$!
"$binary" "$HOME/Documents" >"$root/app.log" 2>&1 &
pid=$!
trap 'kill "$pid" "$wm" 2>/dev/null || true' EXIT
xdotool search --sync --onlyvisible --name 'Documents — Files' >/dev/null
sleep .5

key() { xdotool key --clearmodifiers "$@"; sleep .3; }
# Send a disposable test value over stdin, never through the system clipboard.
enter_fixture() { printf '%s' 'fixture-only' | xdotool type --file /dev/stdin; }
snapshot() {
    if [[ -n "$shots" ]]; then
        mkdir -p "$shots"
        import -window root "$shots/archive-$1.png"
    fi
}
wait_for_file() {
    for _ in {1..80}; do
        if [[ -s "$1" ]]; then return 0; fi
        sleep .1
    done
    cat "$root/app.log" >&2
    echo "Expected file did not appear: $1" >&2
    return 1
}

key ctrl+a
gdbus call --session --dest io.github.andershfranzen.Harbor \
    --object-path /io/github/andershfranzen/Harbor/window/1 \
    --method org.gtk.Actions.Activate compress '[]' '{}'
sleep .5
xdotool type --delay 10 locked
key Tab; key space; key End; key Return
snapshot choose-7z
key Tab; enter_fixture
key Tab; enter_fixture
key Return
wait_for_file "$HOME/Documents/locked.7z"
sleep .7
# "locked.7z" sorts ahead of "sample.txt".
key Home; key Return
sleep .8
snapshot password
enter_fixture
key Return
wait_for_file "$HOME/Documents/locked/sample.txt"
cmp "$HOME/Documents/sample.txt" "$HOME/Documents/locked/sample.txt"
sleep .4
snapshot unlocked
INNER
