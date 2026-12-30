#!/usr/bin/env bash
# Drive a private desktop and an independently defined TinySPARQL test database.
set -euo pipefail
binary=$(realpath "${1:-target/debug/harbor}")
root=$(mktemp -d)
trap 'rm -rf -- "$root"' EXIT
mkdir -m700 "$root"/{home,run,config,data,cache,state}
mkdir -m700 "$root/home/Documents"
env -i HARBOR_DISABLE_TAILSCALE=1 HOME="$root/home" USER="$(id -un)" PATH=/usr/bin:/bin LANG=C.UTF-8 \
    XDG_RUNTIME_DIR="$root/run" XDG_CONFIG_HOME="$root/config" XDG_DATA_HOME="$root/data" \
    XDG_CACHE_HOME="$root/cache" XDG_STATE_HOME="$root/state" GDK_BACKEND=x11 GSK_RENDERER=cairo \
    GTK_A11Y=none GSETTINGS_BACKEND=memory binary="$binary" shots="${HARBOR_SCREENSHOTS:-}" \
    timeout 40s xvfb-run -a -s '-screen 0 1240x840x24 -nolisten tcp' dbus-run-session -- bash -eu <<'TEST'
dir="$HOME/fixture"
db="$XDG_DATA_HOME/nautilus/tags"
mkdir -p "$dir" "$db"
cat > "$dir/98-fixture.ontology" <<'TTL'
@prefix nrl: <http://tracker.api.gnome.org/ontology/v3/nrl#> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix fx: <https://gitlab.gnome.org/GNOME/nautilus#> .
fx: a nrl:Namespace, nrl:Ontology ; nrl:prefix "fx" ; nrl:lastModified "2026-01-01T00:00:00Z" .
fx:File a rdfs:Class ; rdfs:subClassOf rdfs:Resource .
fx:starred a rdf:Property ; rdfs:domain fx:File ; rdfs:range xsd:boolean ; nrl:maxCardinality 1 .
TTL

tinysparql endpoint -d "$db" -p "$dir"
touch "$HOME"/Documents/{report,second}.txt
source_uri="file://$HOME/Documents/report.txt"
second_uri="file://$HOME/Documents/second.txt"
update(){ tinysparql query -d "$db" -u -q "$1"; }
update "INSERT DATA { <$source_uri> a fx:File ; fx:starred true . }"
cache="$XDG_CONFIG_HOME/harbor/gnome-stars.json"
openbox --sm-disable >"$HOME/wm.log" 2>&1 &
start(){
    "$binary" "$HOME" >>"$HOME/app.log" 2>&1 &
    pid=$!
    main=$(xdotool search --sync --onlyvisible --name 'Home — Files' | tail -n1)
    sleep .5
    # Keep the first item predictable for both list and grid defaults.
    xdotool key ctrl+1
    sleep .3
}
favorites() {
    xdotool mousemove --window "$main" 90 150 click "$1"
}
snap(){
    sleep .35
    if [[ -n "$shots" ]];then
        mkdir -p "$shots"
        import -window root "$shots/$1.png"
    fi
}
start
trap 'kill "$pid" 2>/dev/null || true; cat "$HOME/app.log"' EXIT
test ! -f "$cache"
favorites 3
snap menu
before=$(sha256sum "$db"/meta.db*)
xdotool key Down Down Down Return
snap confirm
xdotool key Return
sleep .5
grep -Fq "$source_uri" "$cache"
favorites 1
snap followed
mv "$HOME/Documents/report.txt" "$HOME/Documents/renamed.txt"
sleep 1
grep -Fq "renamed.txt" "$cache"
snap renamed
test "$before" = "$(sha256sum "$db"/meta.db*)"
update "INSERT DATA { <$second_uri> a fx:File ; fx:starred true . }"
sleep 3
grep -Fq "$second_uri" "$cache"
grep -Fq "renamed.txt" "$cache"
snap added
xdotool mousemove --window "$main" 325 110 click 3
snap remove-favorite
before=$(sha256sum "$db"/meta.db*)
# Remove from Favorites is third from the bottom.
xdotool key Up Up Up Return
snap hidden
grep -q '"hidden":true' "$cache"
test "$before" = "$(sha256sum "$db"/meta.db*)"
xdotool key ctrl+w
wait "$pid"
start
favorites 1
snap resumed
grep -q '"hidden":true' "$cache"
update "DELETE DATA { <$source_uri> fx:starred true . }"
sleep 3
if grep -Fq "$source_uri" "$cache"; then exit 1; fi
grep -Fq "$second_uri" "$cache"
# Import separately to protect this star from future remote changes.
favorites 3
sleep .35
xdotool key Down Down Return
sleep .35
xdotool key Return
sleep .5
grep -Fq "$second_uri" "$XDG_CONFIG_HOME/harbor/settings.json"
update "DELETE DATA { <$second_uri> fx:starred true . }"
sleep 3
grep -q '^{}$' "$cache"
grep -Fq "$second_uri" "$XDG_CONFIG_HOME/harbor/settings.json"
snap imported
favorites 3
sleep .35
xdotool key Down Down Down Return
snap stop
xdotool key Return
sleep .5
test ! -f "$cache"
grep -Fq "$second_uri" "$XDG_CONFIG_HOME/harbor/settings.json"
snap finished
kill -0 "$pid"
TEST
