#!/usr/bin/env bash
# Open via the real desktop entry on a private display and accessibility bus.
set -euo pipefail
binary=$(realpath "${1:-target/debug/harbor}")
app=io.github.andershfranzen.Harbor
root=$(mktemp -d)
trap 'rm -rf -- "$root"' EXIT
mkdir -m700 "$root"/{home,run,config,data,cache,state,home/Downloads,config/harbor,data/applications}
printf '{"width":1060,"height":700,"preview_pane":false}\n' >"$root/config/harbor/settings.json"
launcher="$root/data/applications/$app.desktop"
sed "s|^Exec=harbor|Exec=$binary|" "$(dirname "$0")/../data/$app.desktop" > "$launcher"
desktop-file-validate "$launcher"
update-desktop-database "$root/data/applications"
printf '[Default Applications]\napplication/zip=%s.desktop;\n' "$app" > "$root/config/mimeapps.list"
env -i HOME="$root/home" USER="$(id -un)" PATH=/usr/bin:/bin LANG=C.UTF-8 \
    XDG_RUNTIME_DIR="$root/run" XDG_CONFIG_HOME="$root/config" XDG_DATA_HOME="$root/data" \
    GIO_USE_VOLUME_MONITOR=unix GIO_USE_VFS=local HARBOR_DISABLE_TAILSCALE=1 \
    XDG_CACHE_HOME="$root/cache" XDG_STATE_HOME="$root/state" GDK_BACKEND=x11 GSK_RENDERER=cairo \
    GTK_A11Y=atspi GSETTINGS_BACKEND=memory binary="$binary" app="$app" shots="${HARBOR_SCREENSHOTS:-}" \
    timeout 45s xvfb-run -a -s '-screen 0 1160x800x24 -nolisten tcp' dbus-run-session -- bash -eu <<'TEST'
export AT_SPI_BUS_ADDRESS="$DBUS_SESSION_BUS_ADDRESS"
/usr/libexec/at-spi2-registryd >"$HOME/atspi.log" 2>&1 &
openbox --sm-disable >"$HOME/wm.log" 2>&1 &
"$binary" --file-manager --no-default-window >"$HOME/app.log" 2>&1 &
pid=$!
trap 'kill "$pid" 2>/dev/null || true; cat "$HOME/app.log"' EXIT
gdbus wait --session org.freedesktop.FileManager1
python3 - <<'PY'
import os, subprocess, time, zipfile
from pathlib import Path
import gi
gi.require_version("Atspi", "2.0")
from gi.repository import Atspi, Gio, GioUnix, GLib
Atspi.init()
base = Path.home() / "Downloads"
app, binary = os.environ["app"], os.environ["binary"]
archive = base / "Horizon Pack.zip"
with zipfile.ZipFile(archive, "w") as bundle:
    for name, size in [("Wallpapers/",0), ("Palette.svg",28672), ("Quick Start.pdf",412876), ("Readme.txt",1600)]:
        bundle.writestr(name, bytes(size))
target = base / "Horizon Pack"
other = base / "Photos.ZIP"
other.write_bytes(archive.read_bytes())
folder = base / "Reports.zip"
folder.mkdir()
alias = base / "Shortcut.zip"
alias.symlink_to(archive)

def run(*args):
    subprocess.run(args, check=True, timeout=5)

def walk(node):
    if node is None:
        return
    yield node
    for i in range(node.get_child_count()):
        yield from walk(node.get_child_at_index(i))

def wait_for(*labels, absent=()):
    seen = {}
    for _ in range(50):
        time.sleep(.1)
        try:
            seen = {n.get_name(): n for n in walk(Atspi.get_desktop(0))}
            if set(labels) <= seen.keys() and set(absent).isdisjoint(seen):
                return seen
        except GLib.Error:
            pass
    raise AssertionError((labels, absent, seen.keys()))

def activate(label):
    time.sleep(.4)
    for node in walk(Atspi.get_desktop(0)):
        if node.get_name() == label and node.get_role() == Atspi.Role.PUSH_BUTTON:
            assert node.do_action(0)
            return
    raise AssertionError(("Missing button", label))

def snap(name):
    if os.environ["shots"]:
        run("xdotool", "mousemove", "10", "10")
        time.sleep(.45)
        path = Path(os.environ["shots"])
        path.mkdir(parents=True, exist_ok=True)
        run("import", "-window", "root", path / (name + ".png"))

def close():
    run("xdotool", "key", "Escape")
    wait_for("Horizon Pack.zip", absent=["Extract Here"])
    assert not target.exists()

desktop = GioUnix.DesktopAppInfo.new(app + ".desktop")
assert set(desktop.get_supported_types()) == {"inode/directory", "application/zip",
    "application/x-7z-compressed", "application/vnd.rar", "application/x-tar",
    "application/x-compressed-tar", "application/x-bzip2-compressed-tar",
    "application/x-xz-compressed-tar", "application/x-zstd-compressed-tar",
    "application/x-lzip-compressed-tar", "application/x-lz4-compressed-tar",
    "application/x-lzma-compressed-tar", "application/x-tarz"}
assert Gio.AppInfo.get_default_for_type("application/zip", False).get_id() == app + ".desktop"
run("gio", "open", archive)
wait_for("Archive contents", "Quick Start.pdf", "Extract Here", "Extract to…")
assert not target.exists()
snap("archive-open")
activate("Browse…")
wait_for("Browse Archive", "Test", "Wallpapers")
snap("archive-browser")
close()
run("gio", "open", archive)
wait_for("Archive contents", "Extract to…")
activate("Extract to…")
run("xdotool", "search", "--sync", "--onlyvisible", "--name", "Extract to Folder")
close()
# External Open is separate from FileManager1 ShowItems and --select.
run(binary, "--select", archive)
run("gdbus", "call", "--session", "--dest", "org.freedesktop.FileManager1",
    "--object-path", "/org/freedesktop/FileManager1", "--method",
    "org.freedesktop.FileManager1.ShowItems", str([archive.as_uri()]), "")
run(binary, alias)
time.sleep(.4)
wait_for("Shortcut.zip", absent=["Extract Here"])
broken = base / "Incomplete.7z"
broken.write_bytes(b"partial download")
run(binary, broken)
wait_for("A preview isn’t available for this archive.", "Extract Here")
close()
assert not (base / "Incomplete").exists()
run(binary, folder)
run("xdotool", "search", "--sync", "--onlyvisible", "--name", "Reports.zip — Files")
wait_for("Reports.zip", absent=["Extract Here"])
run(binary, archive, other)
wait_for("2 archives", "Extract Here")
close()
run("xdotool", "getactivewindow", "windowsize", "570", "510")
run("gdbus", "call", "--session", "--dest", app, "--object-path",
    "/" + app.replace(".", "/"), "--method", "org.freedesktop.Application.Open",
    str([archive.as_uri()]), "{}")
wait_for("Archive contents", "Extract Here")
snap("archive-open-narrow")
close()
run(binary, archive.as_uri())
wait_for("Archive contents", "Extract Here")
activate("Extract Here")
for _ in range(50):
    if (target / "Readme.txt").exists():
        break
    time.sleep(.1)
assert (target / "Readme.txt").read_bytes() == bytes(1600)
assert not (base / "Photos").exists()
wait_for("Horizon Pack", absent=["Extract Here"])
PY
"$binary" --quit
wait "$pid"
! grep -Eq 'panicked|CRITICAL' "$HOME/app.log" || exit 1
echo 'Desktop archive activation, preview, dismissal, reveal and extraction passed'
TEST
