#!/usr/bin/env bash
set -euo pipefail
binary=$(realpath "${1:-target/debug/harbor}")
root=$(mktemp -d)
trap 'rm -rf -- "$root"' EXIT
export HOME=$root/home XDG_RUNTIME_DIR=$root/run XDG_CONFIG_HOME=$root/config XDG_DATA_HOME=$root/data XDG_CACHE_HOME=$root/cache
export HARBOR_DISABLE_TAILSCALE=1 GDK_BACKEND=x11 GSK_RENDERER=cairo GTK_A11Y=none GSETTINGS_BACKEND=memory
unset WAYLAND_DISPLAY SESSION_MANAGER DBUS_SESSION_BUS_ADDRESS
mkdir -p "$HOME"/{Documents,Downloads} "$root"/{run,config,data/dbus-1/services,cache}
chmod 700 "$root/run"
echo example > "$HOME/dashboard.txt"
touch "$HOME/Documents/demo.txt" "$HOME/dashboard.txt" "$HOME/.dashboard-private.txt"
mkdir -p "$HOME/Documents/reports" "$HOME/.archive" "$root/bin" "$XDG_CONFIG_HOME/harbor"
mkdir "$HOME/Documents/reports/Dashboard"
touch "$HOME/dashboard-old~" "$HOME/.archive/dashboard-secret.txt" "$HOME/Documents/reports/Final dashboard.txt"
ln -s "$HOME/Documents" "$HOME/alias"
# A stalled optional index must not delay cancellation or prevent local matches.
printf '{"default_contents":true}\n' > "$XDG_CONFIG_HOME/harbor/settings.json"
cat > "$root/bin/tinysparql" <<'STUB'
#!/bin/sh
echo "$$" > "$root/index-started"
exec sleep 10
STUB
chmod +x "$root/bin/tinysparql"
export PATH="$root/bin:$PATH"
app=io.github.andershfranzen.Harbor
printf '[D-BUS Service]\nName=%s\nExec="%s" --gapplication-service\n' "$app" "$binary" > "$root/data/dbus-1/services/$app.service"
mkdir -p "$XDG_DATA_HOME/applications"
cat > "$XDG_DATA_HOME/applications/fixture.desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name=Fixture
Exec=/usr/bin/cp %f $root/opened
MimeType=text/plain;
DESKTOP
printf '[Default Applications]\ntext/plain=fixture.desktop;\n' > "$XDG_CONFIG_HOME/mimeapps.list"
export binary app root
timeout 35s xvfb-run -a -s '-screen 0 1240x840x24 -nolisten tcp' dbus-run-session -- bash -eu <<'INNER'
openbox --sm-disable >/dev/null 2>&1 &
search(){ gdbus call --session --dest "$app" --object-path /io/github/andershfranzen/Harbor/SearchProvider --method "org.gnome.Shell.SearchProvider2.$@"; }
result=$(search GetInitialResultSet "['dashbo']")
echo "$result"
[[ "$result" = *dashboard.txt* && "$result" != *private* && "$result" != *secret* && "$result" != *old~* && "$result" != *alias* ]]
search GetInitialResultSet "['example']" | grep -q dashboard.txt
search GetInitialResultSet "['dashboard','final']" | grep -q Final%20dashboard
rm -f "$root/index-started"
search GetInitialResultSet "['dashboard']" > "$root/cancelled" &
pending=$!
for i in {1..100}; do [[ -s "$root/index-started" ]] && break; sleep .005; done
[[ -s "$root/index-started" ]]
search XUbuntuCancel
wait "$pending"
grep -q '[@]as \[\]' "$root/cancelled"
index_pid=$(cat "$root/index-started")
for i in {1..100}; do [[ -d "/proc/$index_pid" ]] || break; sleep .005; done
[[ ! -d "/proc/$index_pid" ]]
ln -sf /usr/bin/false "$root/bin/tinysparql"
result=$(search GetInitialResultSet "['dashboard']")
[[ "$result" = *reports/Dashboard*dashboard.txt*Final%20dashboard.txt* ]]
meta=$(search GetResultMetas "['file://$HOME/Documents/reports/Dashboard']")
[[ "$meta" = *gicon* && "$meta" = *folder* && "$meta" = *Dashboard* ]]
search GetResultMetas "['file://$HOME/dashboard.txt']" | grep -q description
search GetSubsearchResultSet "['file://$HOME/dashboard.txt']" "['dashboard']" | grep -q dashboard.txt
# Names only, although this account searches contents by default. Parallel calls
# must not cancel each other or the search provider.
names(){ gdbus call --session --dest "$app" --object-path /io/github/andershfranzen/Harbor/FileNames --method "$app.FileNames.Find" "$@"; }
[[ $(names example 10) == '(@a(ssssx) [], true)' ]]
result=$(names dashboard 24)
[[ "$result" = *"'folder'"*dashboard.txt*text/plain*Final%20dashboard.txt*', true)' && "$result" != *private* && "$result" != *secret* ]]
[[ $(names dashboard 1 | grep -o file:// | wc -l) == 1 ]]
[[ $(names d 24) == '(@a(ssssx) [], true)' ]]
jobs=()
for i in 1 2 3; do names dashboard 24 > "$root/names-$i" & jobs+=($!); done
result=$(search GetInitialResultSet "['dashboard']")
wait "${jobs[@]}"
[[ "$result" = *dashboard.txt* ]]
for i in 1 2 3; do grep -q dashboard.txt "$root/names-$i"; done
search ActivateResult "file://$HOME/dashboard.txt" "['dashboard']" 0
for i in {1..50}; do [[ -f "$root/opened" ]] && break; sleep .1; done
cmp "$root/opened" "$HOME/dashboard.txt"
"$binary" --file-manager --select "$HOME/Documents/demo.txt"
xdotool search --sync --onlyvisible --name 'Documents — Files' >/dev/null
gdbus call --session --dest org.freedesktop.FileManager1 --object-path /org/freedesktop/FileManager1 --method org.freedesktop.FileManager1.ShowFolders "['file://$HOME/Downloads']" ''
xdotool search --sync --onlyvisible --name 'Downloads — Files' >/dev/null
search LaunchSearch "['dashboard']" 0
xdotool search --sync --onlyvisible --name 'Home — Files' >/dev/null
"$binary" --quit
echo 'Desktop integration checks passed'
INNER
