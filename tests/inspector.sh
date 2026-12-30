#!/usr/bin/env bash
# Run only in this test's X server, HOME and accessibility bus.
set -euo pipefail
unset DISPLAY XAUTHORITY WAYLAND_DISPLAY DBUS_SESSION_BUS_ADDRESS SESSION_MANAGER AT_SPI_BUS_ADDRESS
binary=$(realpath "${1:-target/debug/harbor}")
root=$(mktemp -d)
trap 'rm -rf -- "$root"' EXIT
mkdir -m700 "$root"/{home,run,config,data,cache,state,bin}
folder="$root/home/Pictures"
mkdir "$folder" "$root/config/harbor"
printf '{"width":1240,"height":754,"list":false}\n' >"$root/config/harbor/settings.json"
# Keep the literal XDG home variable for GLib to resolve.
# shellcheck disable=SC2016
printf 'XDG_PICTURES_DIR="$HOME/Pictures"\n' >"$root/config/user-dirs.dirs"
art="$(dirname "$0")/../../packages/a5os-desktop/usr/share/backgrounds/a5os"
if [[ -f $art/horizon-day.jpg ]]; then
    cp "$art/horizon-day.jpg" "$folder/Horizon.jpg"
    cp "$art/horizon-dusk.jpg" "$folder/Nightfall.jpg"
else
    convert -size 3840x2160 gradient:skyblue-steelblue "$folder/Horizon.jpg"
    convert -size 3840x2160 gradient:indigo-purple "$folder/Nightfall.jpg"
fi
convert "$folder/Nightfall.jpg" -gravity center -crop 1080x1920+0+0 +repage "$folder/Portrait.jpg"
# Only a private CLI fixture may supply device names in screenshots.
cat > "$root/bin/tailscale" <<'CLI'
#!/bin/sh
[ "$*" = "status --json" ] || exit 1
echo '{"BackendState":"Running","Peer":{
"a":{"HostName":"Atlas","Online":true,"TailscaleIPs":["100.64.1.2"]},
"b":{"HostName":"Studio","Online":true,"TailscaleIPs":["100.64.1.3"]},
"c":{"HostName":"Mobile","Online":false,"TailscaleIPs":["100.64.1.4"]}}}'
CLI
chmod +x "$root/bin/tailscale"
# Delay only the helper under test. Record its own PID across exec.
for helper in pdfinfo pdftoppm; do
    cat > "$root/bin/$helper" <<'CLI'
#!/bin/sh
name=${0##*/}
if [ -e "$HOME/delay-$name" ]; then
    echo "$$" > "$HOME/$name.pid"
    exec sleep 10
fi
exec "/usr/bin/$name" "$@"
CLI
    chmod +x "$root/bin/$helper"
done
env -i HOME="$root/home" USER="$(id -un)" PATH="$root/bin:/usr/bin:/bin" LANG=C.UTF-8 \
    XDG_RUNTIME_DIR="$root/run" XDG_CONFIG_HOME="$root/config" XDG_DATA_HOME="$root/data" \
    GIO_USE_VOLUME_MONITOR=unix GIO_USE_VFS=local \
    XDG_CACHE_HOME="$root/cache" XDG_STATE_HOME="$root/state" GDK_BACKEND=x11 GSK_RENDERER=cairo \
    GTK_A11Y=atspi GSETTINGS_BACKEND=memory binary="$binary" shots="${HARBOR_SCREENSHOTS:-}" \
    timeout 90s xvfb-run -a -s '-screen 0 1360x860x24 -nolisten tcp' dbus-run-session -- bash -eu <<'TEST'
export AT_SPI_BUS_ADDRESS="$DBUS_SESSION_BUS_ADDRESS"
/usr/libexec/at-spi2-registryd >"$HOME/atspi.log" 2>&1 &
openbox --sm-disable >"$HOME/wm.log" 2>&1 &
python3 - <<'PY'
import cairo, zipfile
from pathlib import Path
base = Path.home()/"Pictures"
(base/"Notes.txt").write_text("The coastline\n\nTwo views of the same horizon, one in morning light and one after sunset.\n\nColor study • A5OS\n")
with zipfile.ZipFile(base/"Project.odt", "w") as z:
    z.writestr("mimetype","application/vnd.oasis.opendocument.text")
    z.writestr("content.xml","<document><p>Color study for Horizon</p></document>")
with zipfile.ZipFile(base/"Originals.zip", "w") as z:
    for name in ["Horizon.jpg","Nightfall.jpg","Notes.txt"]:
        z.write(base/name,name)
with cairo.PDFSurface(str(base/"Portfolio.pdf"),360,430) as doc:
    cr=cairo.Context(doc)
    for page in [1,2]:
        cr.set_source_rgb(.14,.28,.49)
        cr.paint()
        cr.set_source_rgb(1,1,1)
        cr.set_font_size(26)
        cr.move_to(36,78)
        cr.show_text(f"Horizon  /  0{page}")
        cr.show_page()
PY
"$binary" "$HOME/Pictures" >"$HOME/app.log" 2>&1 &
pid=$!
trap 'kill "$pid" 2>/dev/null || true; cat "$HOME/app.log"' EXIT
xdotool search --sync --onlyvisible --name 'Pictures — Files' >/dev/null
python3 - <<'PY'
from pathlib import Path
import gi, json, os, subprocess, time
gi.require_version("Atspi","2.0")
from gi.repository import Atspi, GLib
Atspi.init()
def snap(name):
    if os.environ["shots"]:
        time.sleep(.4)
        path=Path(os.environ["shots"])
        path.mkdir(parents=True,exist_ok=True)
        subprocess.run(["import","-window","root",path / (name+".png")], check=True)

def walk(node,depth=0):
    if node is None or depth>40:
        return
    yield node.get_name()
    for i in range(node.get_child_count()):
        yield from walk(node.get_child_at_index(i),depth+1)

def wait_for(*labels,absent=()):
    seen=set()
    for _ in range(32):
        time.sleep(.13)
        try:
            seen=set(walk(Atspi.get_desktop(0)))
            if set(labels)<=seen and not seen.intersection(absent):
                return
        except GLib.Error:
            pass
    snap("inspector-failed")
    raise AssertionError((labels,seen))

def command(*args):
    subprocess.run(["xdotool",*args],check=True)
    time.sleep(.28)

def key(*keys):
    command("key","--clearmodifiers",*keys)

wait_for("Horizon.jpg","Notes.txt","Atlas","Studio","Offline (1)")
time.sleep(.35)
snap("inspector-before")
command("mousemove","401","155","click","1")
time.sleep(.55)
wait_for("Horizon.jpg", absent=["Dimensions","1 of 7","Folders","Locations","Tailscale"])
snap("inspector-default")
key("74")
wait_for("Dimensions","3840 × 2160 px","1 of 7",absent=["Modified","Location"])
snap("inspector")
import re
def activate(node, pattern):
    if re.fullmatch(pattern, node.get_name() or "") and node.get_n_actions():
        return node.do_action(0)
    return any(activate(node.get_child_at_index(i), pattern) for i in range(node.get_child_count()))

desktop = Atspi.get_desktop(0)
assert not any(re.fullmatch("Copy #[0-9A-F]{6}", s or "") for s in walk(desktop))
assert activate(desktop,"Preview Options")
time.sleep(.35)
snap("inspector-options")
assert activate(desktop,"Copy #[0-9A-F]{6}")
time.sleep(.35)
assert any(re.fullmatch(r"Copied #[0-9A-F]{6}", s or "") for s in walk(desktop))
key("Right")
wait_for("2 of 7","Dimensions")
snap("inspector-next")
key("Right")
wait_for("3 of 7","Notes.txt",absent=["Dimensions","Location","Modified"])
snap("inspector-text")
key("Right")
wait_for("4 of 7","Archive contents")
snap("inspector-archive")
key("Right")
wait_for("5 of 7","Pages","of 2")
snap("inspector-pdf")
key("Right")
wait_for("Dimensions","1080 × 1920 px","6 of 7")
snap("inspector-portrait")
key("Right")
wait_for("7 of 7","Project.odt",absent=["Dimensions"])
time.sleep(.4)
snap("inspector-document")
key("Left","Left")
wait_for("5 of 7","Pages")
# Xvfb keycode 74 is F8. Some xdotool layouts synthesize Alt with its keysym.
key("74")
wait_for("Portfolio.pdf",absent=["Pages"])
config=Path(os.environ["XDG_CONFIG_HOME"])/"harbor/settings.json"
assert not json.loads(config.read_text())["preview_pane"]

def check_cancel(helper, start, stop):
    delay = Path.home() / ("delay-" + helper)
    pidfile = Path.home() / (helper + ".pid")
    delay.touch()
    key(start)
    for _ in range(60):
        if pidfile.exists() and pidfile.stat().st_size:
            break
        time.sleep(.05)
    process = Path("/proc") / str(int(pidfile.read_text()))
    assert process.exists(), helper
    delay.unlink()
    pidfile.unlink()
    key(stop)
    for _ in range(30):
        if not process.exists():
            return
        time.sleep(.05)
    raise AssertionError(f"{helper} still running after {start} then {stop}")

# Switch away during PDF inspection, then close during page rendering.
check_cancel("pdfinfo", "space", "Right")
check_cancel("pdftoppm", "Left", "Escape")
check_cancel("pdfinfo", "alt+Return", "Escape")
check_cancel("pdftoppm", "74", "74")
key("74")
wait_for("5 of 7","Pages")
key("ctrl+2")
key("Home")
wait_for("1 of 7","Dimensions")
snap("inspector-list")
key("ctrl+a")
wait_for("Horizon.jpg",absent=["Dimensions"])
key("ctrl+1")
key("Home")
wait_for("1 of 7","Dimensions")
key("ctrl+t")
wait_for("Horizon.jpg",absent=["Dimensions"])
key("ctrl+w")
wait_for("1 of 7","Dimensions")
command("getactivewindow","windowsize","580","625")
time.sleep(.6)
snap("inspector-small")
key("74")
key("ctrl+w")
PY
wait "$pid"
! grep -Eq 'panicked|CRITICAL' "$HOME/app.log" || exit 1
echo 'Selection preview passed for photos, text, archives, PDFs, switching tabs and layouts'
TEST
