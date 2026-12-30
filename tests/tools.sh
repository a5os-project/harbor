#!/usr/bin/env bash
# Private desktop, local Git repository and fake provider and A5OS commands.
set -euo pipefail
binary=$(realpath "${1:-target/debug/harbor}")
root=$(mktemp -d)
trap 'rm -rf -- "$root"' EXIT
mkdir -m700 "$root"/{home,run,config,data,cache,state,home/Documents,home/Projects,home/Cloud,bin,data/cloud-providers}
mkdir -p "$root/config/gtk-3.0"
touch "$root/config/gtk-3.0/bookmarks"
cat >"$root/bin/a5os-editor" <<'STUB'
#!/bin/sh
echo "$1" > "$XDG_STATE_HOME/edited"
STUB
cat >"$root/bin/a5os-disks" <<'STUB'
#!/bin/sh
touch "$XDG_STATE_HOME/disks"
STUB
cat >"$root/bin/a5os-settings" <<'STUB'
#!/bin/sh
echo "$1" > "$XDG_STATE_HOME/settings"
STUB
cat >"$root/bin/tailscale" <<'STUB'
#!/bin/sh
case "$1" in
    status) echo '{"BackendState":"Running","Peer":{"a":{"HostName":"Workbench","TailscaleIPs":["100.64.1.3"],"Online":true}}}' ;;
    *) printf '%s\n' "$@" > "$XDG_STATE_HOME/sent" ;;
esac
STUB
chmod +x "$root/bin/"*
cat >"$root/data/cloud-providers/test.ini" <<'PROVIDER'
[Cloud Providers]
BusName=org.example.Sync
ObjectPath=/Sync
PROVIDER
env -i HOME="$root/home" USER="$(id -un)" PATH="$root/bin:/usr/bin:/bin" LANG=C.UTF-8 \
    XDG_RUNTIME_DIR="$root/run" XDG_CONFIG_HOME="$root/config" XDG_DATA_HOME="$root/data" \
    XDG_CACHE_HOME="$root/cache" XDG_STATE_HOME="$root/state" GDK_BACKEND=x11 GSK_RENDERER=cairo \
    GTK_A11Y=atspi GSETTINGS_BACKEND=memory GIO_USE_VFS=local GIO_USE_VOLUME_MONITOR=unix \
    binary="$binary" shots="${HARBOR_SCREENSHOTS:-}" \
    timeout 75s xvfb-run -a -s '-screen 0 1240x840x24 -nolisten tcp' dbus-run-session -- bash -eu <<'TEST'
cd "$HOME/Projects"
git init -b main -q
echo 'Sample project' >README.md
git add README.md
git -c user.email=test@example.com -c user.name=Fixture commit -qm Initial
echo 'Some changes' >> README.md
echo 'Old version' >README.md~
mkdir Assets
echo "two copies" >'Assets/new sample.txt'
cp 'Assets/new sample.txt' 'Assets/second sample.txt'
mkdir Empty
mkdir -p .snapshots/5/snapshot
echo older >.snapshots/5/snapshot/README.md
export AT_SPI_BUS_ADDRESS="$DBUS_SESSION_BUS_ADDRESS"
/usr/libexec/at-spi2-registryd >"$HOME/atspi.log" 2>&1 &
openbox --sm-disable >"$HOME/wm.log" 2>&1 &
python3 - <<'PY' &
import os
from gi.repository import Gio, GLib
bus = Gio.bus_get_sync(Gio.BusType.SESSION)
iface = Gio.DBusNodeInfo.new_for_xml("""<node>
<interface name="org.freedesktop.DBus.ObjectManager"><method name="GetManagedObjects">
<arg direction="out" type="a{oa{sa{sv}}}"/></method></interface></node>""").interfaces[0]
def reply(conn, sender, path, interface, method, params, invocation):
    account = {"Name": GLib.Variant("s", "Demo account"),
               "Icon": GLib.Variant("s", "folder-remote"),
               "Path": GLib.Variant("s", os.path.expanduser("~/Cloud")),
               "Status": GLib.Variant("i", 2), "StatusDetails": GLib.Variant("s", "2 files")}
    data = {"/Sync/test": {"org.freedesktop.CloudProviders.Account": account}}
    invocation.return_value(GLib.Variant("(a{oa{sa{sv}}})", (data,)))
bus.register_object("/Sync", iface, reply)
Gio.bus_own_name_on_connection(bus, "org.example.Sync", Gio.BusNameOwnerFlags.NONE)
GLib.MainLoop().run()
PY
provider=$!
trap 'kill "$provider" 2>/dev/null || true; cat "$HOME/app.log"' EXIT
gdbus wait --session org.example.Sync
python3 - <<'PY'
import os, subprocess, json, time, zipfile
from pathlib import Path
import gi
gi.require_version("Atspi", "2.0")
from gi.repository import Atspi, GLib
Atspi.init()
home = Path.home()
settings = Path(os.environ["XDG_CONFIG_HOME"]) / "harbor/settings.json"
state = Path(os.environ["XDG_STATE_HOME"])
binary = os.environ["binary"]
app = "io.github.andershfranzen.Harbor"
with zipfile.ZipFile(home / "Documents/Notes.zip", "w") as archive:
    archive.writestr("Notes & docs/Changelog.txt", "Example text")
    archive.writestr("notes.bin", bytes(16))

def run(*args):
    return subprocess.check_output(args, timeout=5).decode().strip()

def key(*keys):
    run("xdotool", "key", "--clearmodifiers", *keys)
    time.sleep(.35)

def act(name):
    run("gdbus", "call", "--session", "--dest", app, "--object-path",
        "/" + app.replace(".", "/") + "/window/1", "--method", "org.gtk.Actions.Activate", name, "[]", "{}")
    time.sleep(.45)

def walk(node):
    if node is not None:
        yield node
        for i in range(node.get_child_count()):
            yield from walk(node.get_child_at_index(i))

def find(label, role="label"):
    for _ in range(30):
        time.sleep(.1)
        try:
            seen = set()
            for node in walk(Atspi.get_desktop(0)):
                name = node.get_name()
                if name:
                    seen.add(name)
                if name == label and (not role or node.get_role_name() == role):
                    return node
        except GLib.Error:
            pass
    raise AssertionError((label, seen))

def click(label, role="label"):
    node = find(label, role)
    box = node.get_extents(Atspi.CoordType.WINDOW)
    window = run("xdotool", "getactivewindow")
    run("xdotool", "mousemove", "--window", window, str(box.x+box.width//2+16), str(box.y+box.height//2+16), "click", "1")
    time.sleep(.45)

def snap(label):
    if os.environ["shots"]:
        path = Path(os.environ["shots"])
        path.mkdir(parents=True, exist_ok=True)
        time.sleep(.3)
        run("import", "-window", "root", path / (label + ".png"))

def title(folder):
    assert run("xdotool", "getactivewindow", "getwindowname") == folder+" — Files", folder

def launch(*folders):
    log = (home / "app.log").open("a")
    proc = subprocess.Popen([binary, *folders], stdout=log, stderr=log)
    run("xdotool", "search", "--sync", "--onlyvisible", "--name", folders[-1].name+" — Files")
    time.sleep(.5)
    return proc

def stop(proc):
    run(binary, "--quit")
    assert proc.wait(timeout=5) == 0
    time.sleep(.3)

proc = launch(home / "Documents", home / "Projects")
act("menu")
snap("tools-menu")
key("Escape")
key("ctrl+shift+p")
find("Modified")
find("main")
snap("tools-project")
click("Edit README")
assert (state / "edited").read_text().strip() == str(home / "Projects/README.md")
act("storage")
find("Usage by Type")
snap("tools-storage")
click("Disks", "button")
assert (state / "disks").exists()
click("Find Duplicates", "button")
find("2 copies  ·  11 bytes each")
snap("tools-duplicates")
key("Escape")
act("cloud")
find("Demo account")
snap("tools-cloud")
click("Demo account")
title("Cloud")
key("ctrl+w")
key("ctrl+shift+y")
find("No Transfers")
snap("tools-transfers")
key("alt+F4")
title("Projects")
key("ctrl+f")
run("xdotool", "type", "README")
time.sleep(.6)
act("save-search")
key("Return")
assert settings.stat().st_mode & 0o777 == 0o600
assert json.loads(settings.read_text())["searches"]["README"]["query"] == "README"
key("Escape")
run(binary, "--select", home / "Projects/README.md")
time.sleep(.6)
act("versions")
find("Editor backup")
find("Snapshot 5")
snap("tools-versions")
key("Escape")
act("send-device")
click("Bluetooth Settings")
assert (state / "settings").read_text().strip() == "bluetooth"
act("send-device")
find("100.64.1.3")
snap("tools-send")
# Select the peer inside the dialog, not the matching sidebar label.
click("100.64.1.3")
find("Send to Workbench?")
assert not (state / "sent").exists()
click("Send", "button")
assert (state / "sent").read_text().splitlines() == ["file","cp",str(home / "Projects/README.md"),"100.64.1.3:"]
act("tags")
click("Blue")
key("Escape")
assert json.loads(settings.read_text())["tags"]["Blue"] == [(home / "Projects/README.md").as_uri()]
key("69")
key("ctrl+l")
run("xdotool", "type", "~/Documents")
key("Return")
title("Documents")
key("ctrl+shift+s")
key("ctrl+a")
run("xdotool", "type", "Design")
key("Return")
layout = json.loads(settings.read_text())["workspaces"]["Design"]
assert layout["right_active"] and len(layout["panes"]) == 2, layout
assert [len(tabs) for tabs, _ in layout["panes"]] == [2,1], layout
stop(proc)

proc = launch(home / "Documents")
act("workspaces")
snap("tools-library")
click("Blue")
title("Blue")
find("README.md", None)
snap("tools-tag")
key("ctrl+w")
act("workspaces")
click("README")
title("Projects")
find("Filters", None)
find("README.md", None)
snap("tools-search")
key("ctrl+w")
key("ctrl+a")
act("browse-archive")
snap("tools-archive")
find("Notes & docs")
click("Test", "button")
find("All files read successfully.")
click("Notes & docs")
click("Changelog.txt")
find("Text preview · up to 256 KiB")
snap("tools-preview")
key("Escape")
assert not (home / "Documents/Changelog.txt").exists()
click("Extract this file…", "button")
run("xdotool", "search", "--sync", "--onlyvisible", "--name", "Extract to Folder")
# Select the private home directory with the native folder picker.
key("alt+Home")
snap("tools-chooser")
key("Return")
output = home / "Changelog.txt"
for _ in range(40):
    if output.exists():
        break
    time.sleep(.1)
snap("tools-extract")
assert output.read_text() == "Example text"
assert not (home / "notes.bin").exists()
key("Escape")
assert not any(n.get_name() == "Browse Archive" for n in walk(Atspi.get_desktop(0)))
key("ctrl+z")
for _ in range(40):
    if not output.exists():
        break
    time.sleep(.1)
assert not output.exists()
assert (home / "Documents/Notes.zip").exists()
act("workspaces")
click("Design")
title("Documents")
snap("tools-restored")
key("72")
title("Projects")
key("72")
title("Documents")
stop(proc)
PY
! grep -Eq 'panicked|CRITICAL|Failed to set text' "$HOME/app.log" || exit 1
echo 'Tools, integration, and workspace restoration checks passed'
TEST
