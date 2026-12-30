#!/usr/bin/env bash
# Resolve the same XDG and D-Bus defaults as an A5OS Debian session.
set -euo pipefail
binary=$(realpath "${1:-target/debug/harbor}")
a5os=$(realpath "$(dirname "$0")/../..")
root=$(mktemp -d)
trap 'rm -rf -- "$root"' EXIT
export HOME=$root/home XDG_RUNTIME_DIR=$root/run XDG_CONFIG_HOME=$root/config XDG_DATA_HOME=$root/data XDG_CACHE_HOME=$root/cache
export HARBOR_DISABLE_TAILSCALE=1 GDK_BACKEND=x11 GSK_RENDERER=cairo GTK_A11Y=none GSETTINGS_BACKEND=memory XDG_CURRENT_DESKTOP=A5OS:GNOME
unset WAYLAND_DISPLAY SESSION_MANAGER DBUS_SESSION_BUS_ADDRESS
mkdir -p "$HOME"/{Documents,Downloads} "$root"/{run,config,data,cache,a5os/applications,a5os/dbus-1/services,share/applications}
chmod 700 "$root/run"
export XDG_DATA_DIRS="$root/a5os:$root/share:/usr/share"
touch "$HOME/Documents/highlight.txt" "$HOME/Downloads/second.txt"
app=io.github.andershfranzen.Harbor
cp "$a5os/packages/a5os-desktop/usr/share/applications/a5os-mimeapps.list" "$root/share/applications/"
sed "s|/usr/bin/harbor|$binary|" "$a5os/packages/a5os-desktop/usr/share/a5os/dbus-1/services/org.freedesktop.FileManager1.service" > "$root/a5os/dbus-1/services/org.freedesktop.FileManager1.service"
sed "s|^Exec=harbor|Exec=$binary|" "$a5os/harbor/data/$app.desktop" > "$root/share/applications/$app.desktop"
update-desktop-database "$root/share/applications"
export binary app
timeout 35s xvfb-run -a -s '-screen 0 1240x840x24 -nolisten tcp' dbus-run-session -- bash -eu <<'INNER'
openbox --sm-disable >/dev/null 2>&1 &
[[ $(xdg-mime query default inode/directory) == "$app.desktop" ]]
fm(){ gdbus call --session --dest org.freedesktop.FileManager1 --object-path /org/freedesktop/FileManager1 --method "$@"; }
fm org.freedesktop.FileManager1.ShowItems "['file://$HOME/Documents/highlight.txt', 'file://$HOME/Downloads/second.txt']" ''
xdotool search --sync --onlyvisible --name 'Downloads — Files' >/dev/null
locations=$(fm org.freedesktop.DBus.Properties.Get org.freedesktop.FileManager1 OpenLocations)
[[ $locations == *Documents* && $locations == *Downloads* ]]
gio open "$HOME/Documents"
xdotool search --sync --onlyvisible --name 'Documents — Files' >/dev/null
[[ $(xdotool search --onlyvisible --name '— Files' | wc -l) == 1 ]]
"$binary" --new-window "$HOME/Documents"
sleep .5
[[ $(xdotool search --onlyvisible --name 'Documents — Files' | wc -l) == 2 ]]
"$binary" --quit
echo 'Default file manager checks passed'
INNER
