#!/usr/bin/env bash
# From harbor/, run WARM_RUNS=5 tests/startup.sh /path/to/release/harbor
# Requires the X11 desktop test tools and Python GTK 3 bindings for the observer.
# "initial" uses a fresh profile. System disk caches are never flushed.
# "reopen" starts the same command after closing the last window with
# FileManager1 active. "select_copy" includes xdotool and the clipboard read.
set -euo pipefail
binary=$(realpath -m "${1:-target/release/harbor}")
if [[ $# -gt 1 || ! -x "$binary" ]]; then
    echo "Usage: $0 [path/to/release/harbor]" >&2
    exit 2
fi
root=$(mktemp -d)
trap 'rm -rf -- "$root"' EXIT
mkdir -m 700 "$root"/{home,run,config,data,cache,state}
mkdir "$root/home"/{Documents,Downloads,Music,Pictures,Projects,Videos}
echo fixture > "$root/home/Notes.txt"
cd "$root"
# Keep portal and GVfs activation out of both runs, including the first one.
cat >bus.conf <<'BUS'
<busconfig>
  <type>session</type><listen>unix:tmpdir=/tmp</listen><auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*"/><allow receive_sender="*"/><allow own="*"/>
  </policy>
</busconfig>
BUS
env -i HOME="$root/home" PATH=/usr/bin:/bin LANG=C.UTF-8 HARBOR_DISABLE_TAILSCALE=1 \
    XDG_RUNTIME_DIR="$root/run" XDG_CONFIG_HOME="$root/config" XDG_DATA_HOME="$root/data" \
    XDG_CACHE_HOME="$root/cache" XDG_STATE_HOME="$root/state" GSETTINGS_BACKEND=memory \
    GIO_USE_VFS=local GIO_USE_VOLUME_MONITOR=unix GTK_A11Y=none NO_AT_BRIDGE=1 \
    GDK_BACKEND=x11 GDK_SCALE=1 GSK_RENDERER=cairo LIBGL_ALWAYS_SOFTWARE=1 GDK_DEBUG=no-portals \
    timeout 300s xvfb-run -a -s '-screen 0 1280x900x24 -nolisten tcp' \
    dbus-run-session --config-file="$root/bus.conf" -- \
    bash -eu -s -- "$binary" "${WARM_RUNS:-5}" <<'SESSION'
export DBUS_SYSTEM_BUS_ADDRESS=$DBUS_SESSION_BUS_ADDRESS
openbox --sm-disable >wm.log 2>&1 &
exec python3 -I - "$@" <<'PY'
from contextlib import contextmanager
import os
from pathlib import Path
from statistics import median
import subprocess as sp
import sys
from time import monotonic, sleep
import gi

for ns in ("Gdk", "Gtk"):
    gi.require_version(ns, "3.0")
from gi.repository import Gdk, Gtk

binary, runs = sys.argv[1], int(sys.argv[2])
if not 1 <= runs <= 99:
    raise SystemExit("WARM_RUNS must be between 1 and 99")
screen = Gdk.Screen.get_default()
clipboard = Gtk.Clipboard.get(Gdk.SELECTION_CLIPBOARD)
expected = {str(f) for f in Path.home().iterdir() if not f.name.startswith(".")}

def wait_for(probe, description):
    deadline = monotonic() + 8
    while monotonic() < deadline:
        if result := probe():
            return result
        sleep(.002)
    raise RuntimeError(f"Timed out waiting for {description}")

def key(*keys):
    sp.run(["xdotool", "key", "--delay", "0", *keys], check=True, timeout=5)

def idle(pid):
    proc = Path("/proc") / str(pid)
    def ticks():
        fields = (proc / "stat").read_text().rsplit(")", 1)[1].split()
        return int(fields[11]) + int(fields[12])
    start = monotonic()
    before = ticks()
    sleep(1)
    cpu = (ticks() - before) * 100 / os.sysconf("SC_CLK_TCK") / (monotonic() - start)
    rollup = (proc / "smaps_rollup").read_text().splitlines()
    pss = next(int(line.split()[1]) for line in rollup if line.startswith("Pss:"))
    return pss / 1024, cpu

def measure(start):
    # Openbox publishes managed windows in _NET_CLIENT_LIST_STACKING.
    window = wait_for(screen.get_window_stack, "mapped window")[-1]
    mapped = monotonic()
    # Find the first frame matching the settled filename column. A mapped
    # window, a header, or a loading placeholder alone is not a usable list.
    previous = None
    painted = None
    while monotonic() - mapped < 8:
        pix = Gdk.pixbuf_get_from_window(window, 282, 100, 100, 325)
        if pix:
            pixels = pix.get_pixels()
            if pixels != previous:
                previous = pixels
                stamp = monotonic()
                painted = stamp if len(set(pixels)) >= 8 else None
            elif painted and monotonic() - painted >= .3:
                break
        sleep(.002)
    else:
        raise RuntimeError("Timed out waiting for settled filenames")
    # Require actual keyboard selection of the entire fixture on private X11.
    clipboard.set_text("", -1)
    key_start = monotonic()
    key("ctrl+a", "ctrl+shift+c")
    wait_for(lambda: set((clipboard.wait_for_text() or "").splitlines()) == expected,
             "all fixture paths on the private clipboard")
    return (mapped - start) * 1000, (painted - start) * 1000, (monotonic() - key_start) * 1000

@contextmanager
def launch():
    with sp.Popen([binary]) as process:
        try:
            yield process
        finally:
            if process.poll() is None:
                process.kill()

def sample():
    start = monotonic()
    with launch() as app:
        mapped, painted, select_copy = measure(start)
        sleep(.3)
        memory, cpu = idle(app.pid)
        sp.run([binary, "--file-manager", "--no-default-window"], check=True, timeout=8)
        key("ctrl+w")
        wait_for(lambda: not screen.get_window_stack(), "first window to close")
        start = monotonic()
        with launch() as client:
            remapped, repainted, _ = measure(start)
            if client.wait(timeout=8):
                raise RuntimeError("Reactivation failed")
        sp.run([binary, "--quit"], check=True, timeout=8)
        if app.wait(timeout=8):
            raise RuntimeError("Files did not exit cleanly")
        return mapped, painted, remapped, repainted, select_copy, memory, cpu

def report(label, values):
    print(label, *(f"{value:.2f}" for value in values), sep=",", flush=True)

wait_for(lambda: screen.get_window_manager_name() == "Openbox", "Openbox")
sp.run(["xdotool", "mousemove", "5", "5"], check=True)
print("run,map_ms,list_ms,reopen_map_ms,reopen_list_ms,select_copy_ms,pss_mib,idle_cpu_pct")
report("initial", sample())
warm = []
for i in range(1, runs + 1):
    warm.append(sample())
    report(i, warm[-1])
report("median", map(median, zip(*warm)))
PY
SESSION
