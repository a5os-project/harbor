#!/usr/bin/env bash
# Start a headless compositor, accessibility bus and Harbor with temporary data.
set -euo pipefail
binary=$(realpath "${1:-target/debug/harbor}")
root=$(mktemp -d)
trap 'rm -rf -- "$root"' EXIT
export binary root
export HOME=$root/home XDG_RUNTIME_DIR=$root/run XDG_CONFIG_HOME=$root/config XDG_DATA_HOME=$root/data XDG_CACHE_HOME=$root/cache XDG_STATE_HOME=$root/state
export HARBOR_DISABLE_TAILSCALE=1 GDK_BACKEND=wayland GSK_RENDERER=cairo WAYLAND_DISPLAY=wayland-harbor GTK_A11Y=atspi GSETTINGS_BACKEND=memory XDG_SESSION_TYPE=wayland LIBGL_ALWAYS_SOFTWARE=1
# A5OS greeter overlays expect a login session and cannot run in this
# isolated compositor. Limit GVfs discovery to the local network container.
unset G_RESOURCE_OVERLAYS
export GVFS_MOUNTABLE_DIR="$root/mounts"
mkdir "$GVFS_MOUNTABLE_DIR"
cp /usr/share/gvfs/mounts/network.mount "$GVFS_MOUNTABLE_DIR/"
unset DISPLAY SESSION_MANAGER DBUS_SESSION_BUS_ADDRESS AT_SPI_BUS_ADDRESS XAUTHORITY GNOME_DESKTOP_SESSION_ID
mkdir -p "$HOME"/{Documents,downloads/Charts/Empty} "$root"/{run,config,data,cache,state}
chmod 700 "$root/run"
echo 'Hello' > "$HOME/Documents/Lighthouse.txt"
echo 'North' > "$HOME/downloads/Charts/Route.txt"
mkdir -p "$XDG_DATA_HOME/applications"
cat > "$XDG_DATA_HOME/applications/open-fixture.desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name=HarborFixture
Exec=/usr/bin/cp %f $root/chosen
MimeType=text/plain;
DESKTOP
update-desktop-database "$XDG_DATA_HOME/applications"
timeout 65s dbus-run-session -- bash -eu <<'INNER'
export AT_SPI_BUS_ADDRESS="$DBUS_SESSION_BUS_ADDRESS" DBUS_SYSTEM_BUS_ADDRESS="$DBUS_SESSION_BUS_ADDRESS"
dbus-update-activation-environment AT_SPI_BUS_ADDRESS DBUS_SYSTEM_BUS_ADDRESS
/usr/libexec/at-spi2-registryd > "$root/atspi.log" 2>&1 &
gnome-shell --mode=user --wayland --headless --no-x11 --virtual-monitor 1280x800 --wayland-display="$WAYLAND_DISPLAY" > "$root/shell.log" 2>&1 &
export shell=$!
trap 'kill "$shell" 2>/dev/null || true; wait "$shell" || true; if [[ -f "$root/app.log" ]]; then cat "$root/app.log"; else tail -20 "$root/shell.log"; fi' EXIT
for i in {1..150}; do
    [[ -S "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY" ]] && break
    kill -0 "$shell"
    sleep .1
done
test -S "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY"
gdbus wait --session --timeout 12 org.gnome.Shell
sleep 3
"$binary" "$HOME/Documents" > "$root/app.log" 2>&1 &
pid=$!
/usr/bin/python3 - <<'PY'
import gi
import time
import os
from pathlib import Path
gi.require_version("Atspi", "2.0")
from gi.repository import Atspi, Gio, GLib
Atspi.init()
def names(node, depth=0):
    if node is None or depth>40:
        return
    yield node.get_name()
    for i in range(node.get_child_count()):
        yield from names(node.get_child_at_index(i),depth+1)
def wait_for(*labels, attempts=35):
    visible = set()
    for _ in range(attempts):
        time.sleep(.13)
        root=Atspi.get_desktop(0)
        for i in range(root.get_child_count()):
            app=root.get_child_at_index(i)
            if app and (app.get_name() or '').lower() in ('files', 'harbor'):
                try:
                    visible = set(names(app))
                    if set(labels) <= visible:
                        return app
                except GLib.Error:
                    pass
    print(visible)
    raise SystemExit(f"Harbor did not show {labels}")

wait_for('Documents — Files', 'Lighthouse.txt', attempts=100)
bus = Gio.bus_get_sync(Gio.BusType.SESSION)
service = 'org.gnome.Mutter.RemoteDesktop'
def call(dest, path, interface, name, args=None):
    return bus.call_sync(dest, path, interface, name, args, None, 0, 3000, None).unpack()
# Verify that the input service belongs to this test's private compositor.
dbus = 'org.freedesktop.DBus'
owner, = call(dbus, '/org/freedesktop/DBus', dbus, 'GetConnectionUnixProcessID',
              GLib.Variant('(s)', (service,)))
if owner != int(os.environ['shell']) or os.getenv('WAYLAND_DISPLAY') != 'wayland-harbor':
    raise SystemExit('Refusing to send keys to a different compositor')
session, = call(service, '/org/gnome/Mutter/RemoteDesktop', service, 'CreateSession')
def command(action, args=None):
    call(service, session, service + '.Session', action, args)
def press(*keys):
    for down, order in [(True, keys), (False, reversed(keys))]:
        for sym in order:
            if isinstance(sym,str):
                sym = ord(sym)
            command('NotifyKeyboardKeysym', GLib.Variant('(ub)', (sym,down)))
    time.sleep(.22)
ctrl, alt, enter, esc, f2, f11 = 0xffe3, 0xffe9, 0xff0d, 0xff1b, 0xffbf, 0xffc8
command('Start')
try:
    time.sleep(1)
    # Leave the startup overview and focus the file area on a headless seat.
    press(esc)
    time.sleep(.8)
    for dx, dy in [(1, 1), (2000, -2000), (-620, 410)]:
        command('NotifyPointerMotionRelative', GLib.Variant('(dd)', (dx, dy)))
        time.sleep(.2)
    for down in (True, False):
        command('NotifyPointerButton', GLib.Variant('(ib)', (272, down)))
        time.sleep(.15)
    press(ctrl, 'a')
    press(alt, enter)
    wait_for('Properties', 'Size', 'Location', 'Permissions')
    press(esc)
    press(f2)
    press(ctrl, 'a')
    for char in 'beacon.txt':
        press(char)
    press(enter)
    wait_for('beacon.txt')
    file = Path.home() / 'Documents' / 'beacon.txt'
    assert file.read_text() == 'Hello\n'
    press(ctrl, 'z')
    wait_for('Lighthouse.txt')
    assert not file.exists()
    press(ctrl, 'a')
    press(' ')
    app = wait_for('Open With…', 'Lighthouse.txt')
    def preview_size():
        for i in range(app.get_child_count()):
            child = app.get_child_at_index(i)
            if child.get_name() == 'Lighthouse.txt':
                return child.get_component_iface().get_size().x
        return 0
    normal = preview_size()
    press(f11)
    time.sleep(.45)
    assert preview_size() > normal > 0, (normal, preview_size())
    press(f11)
    def click(node):
        if node is None:
            return False
        if node.get_name() == 'Open With…' and node.get_role() == Atspi.Role.PUSH_BUTTON:
            return node.get_action_iface().do_action(0)
        return any(click(node.get_child_at_index(i)) for i in range(node.get_child_count()))
    assert click(app)
    wait_for('Open With', 'HarborFixture')
    for char in 'harborfixture':
        press(char)
    time.sleep(.4)
    press(enter)
    assert (Path(os.environ['root']) / 'chosen').read_text() == 'Hello\n'
    press(esc)
    for char in 'light':
        press(char)
    wait_for('Lighthouse.txt', '1 result in Documents')
    # Reopen the active query from the location bar without losing results.
    press(ctrl, 'l')
    press(ctrl, 'f')
    wait_for('Lighthouse.txt', '1 result in Documents')
    press(0xff54)
    press(ctrl, 'c')
    press(ctrl, 'l')
    backspace = 0xff08
    for char in '../downloadsx':
        press(char)
    press(backspace)
    press(enter)
    wait_for('downloads — Files')
    press(ctrl, 'v')
    wait_for('Lighthouse.txt')
    assert (Path.home() / 'downloads' / 'Lighthouse.txt').read_text() == 'Hello\n'
    # Search again immediately after opening a folder from the search results.
    for char in 'chart':
        press(char)
    wait_for('Charts', '1 result in downloads')
    press(enter)
    wait_for('Charts — Files', 'Route.txt')
    for char in 'routex':
        press(char)
    wait_for('0 results in Charts')
    press(backspace)
    wait_for('1 result in Charts', 'Route.txt')
    press(ctrl, 'a')
    press(backspace)
    wait_for('In Charts', 'Empty')
    press(esc)
    wait_for('Charts — Files', 'Empty', 'Route.txt')
    press(0xff54)  # Down selects the first item after leaving search.
    press(enter)
    wait_for('Empty — Files')
    press('x')
    wait_for('0 results in Empty')
    press(esc)
    def browse_row(node):
        if not node:
            return None
        if node.get_name() == 'Browse Network' and node.get_role() == Atspi.Role.LABEL:
            return node.get_parent().get_parent()
        for i in range(node.get_child_count()):
            found = browse_row(node.get_child_at_index(i))
            if found:
                return found
        return None
    row = browse_row(wait_for('Browse Network'))
    assert row and row.get_role() == Atspi.Role.LIST_ITEM
    # GtkListBoxRow exposes no AT-SPI activation action. Use the private
    # compositor's pointer on our centered window and virtual monitor.
    box = row.get_extents(Atspi.CoordType.WINDOW)
    frame = row
    while frame.get_role() != Atspi.Role.FRAME:
        frame = frame.get_parent()
    win = frame.get_extents(Atspi.CoordType.WINDOW)
    x = (1280 - win.width) / 2 + box.x + box.width / 2
    y = (800 - win.height) / 2 + 16 + box.y + box.height / 2
    for dx, dy in [(2000, -2000), (x - 1280, y)]:
        command('NotifyPointerMotionRelative', GLib.Variant('(dd)', (dx, dy)))
        time.sleep(.2)
    for _ in range(6):
        for down in (True, False):
            command('NotifyPointerButton', GLib.Variant('(ib)', (272, down)))
            time.sleep(.1)
        wait_for('Network — Files', 'Add Server…')
        press(alt, 0xff50)  # Home
        wait_for('Home — Files')
    print('Repeated network navigation passed')
    print('Wayland accessibility, properties, rename, undo, preview, Open With, folder search, editing and copy passed')
finally:
    command('Stop')
PY
"$binary" --quit
wait "$pid"
! grep -Eq 'panicked|CRITICAL' "$root/app.log" || exit 1
INNER
