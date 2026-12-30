#!/usr/bin/env bash
# Use a private session, an original provider and a throwaway link-time stub.
set -euo pipefail
unset DISPLAY WAYLAND_DISPLAY XAUTHORITY SESSION_MANAGER DBUS_SESSION_BUS_ADDRESS AT_SPI_BUS_ADDRESS
root=$(mktemp -d)
trap 'rm -rf -- "$root"' EXIT
source_file=$(realpath "$(dirname "$0")/extension-fixture.c")
soname=libnautilus-extension.so.4

build_fixture() {
    local output=$1
    mkdir -p "$(dirname "$output")"
    # Force the same DT_NEEDED entry as a native plugin. No Nautilus library,
    # headers, or sources participate in the build. The host supplies the ABI.
    cc -shared -fPIC -Wl,-soname,"$soname" -x c -o "$root/$soname" - </dev/null
    local -a gio_flags
    read -ra gio_flags <<<"$(pkg-config --cflags --libs gio-2.0)"
    cc -std=c11 -shared -fPIC -Wall -Wextra -Werror "$source_file" \
        -Wl,--no-as-needed "$root/$soname" -Wl,--as-needed "${gio_flags[@]}" -o "$output"
    readelf -d "$output" | grep -F '(NEEDED)' | grep -F "[$soname]"
}

if [[ ${1:-} == --build-fixture ]]; then
    build_fixture "${2:?Expected an output .so path}"
    exit
fi
binary=$(realpath "${1:-target/debug/harbor}")
host="$(dirname "$binary")/harbor-extension-host"
readelf -d "$host" | grep -F '(SONAME)' | grep -F "[$soname]"
mkdir -m700 "$root"/{home,run,config,data,cache,state}
build_fixture "$root/data/harbor/extensions-4/fixture.so"
# If the executable ever stops satisfying the dependency, the empty private
# stub shadows any installed library and the fixture's maps check fails.
env -i HOME="$root/home" USER="$(id -un)" PATH=/usr/bin:/bin LANG=C.UTF-8 \
    XDG_RUNTIME_DIR="$root/run" XDG_CONFIG_HOME="$root/config" XDG_DATA_HOME="$root/data" \
    XDG_CACHE_HOME="$root/cache" XDG_STATE_HOME="$root/state" GDK_BACKEND=x11 GSK_RENDERER=cairo GDK_DISABLE=gl,vulkan \
    GTK_A11Y=none GSETTINGS_BACKEND=memory G_DEBUG=fatal-criticals LD_LIBRARY_PATH="$root" \
    timeout 40s xvfb-run -a -s '-screen 0 1240x840x24 -nolisten tcp' dbus-run-session -- python3 - "$host" <<'PY'
import json
import os
from pathlib import Path
import subprocess
import sys

home = Path.home()
sample = home / "café file.txt"
sample.write_text("test data")
uri, folder = sample.as_uri(), home.as_uri()
marker = Path(os.environ["XDG_STATE_HOME"]) / "harbor-fixture-activated"


def ask(query, uris=(), reject=False):
    request = json.dumps({"query": query, "uris": uris})
    proc = subprocess.run([sys.argv[1], "fixture.so"], input=request, text=True,
                          capture_output=True, timeout=9)
    assert "Harbor fixture loaded" in proc.stderr, proc.stderr
    if reject:
        assert proc.returncode > 0 and not proc.stdout, proc
        assert "Action is no longer available" in proc.stderr, proc.stderr
        assert not marker.exists()
        return
    assert proc.returncode == 0, proc.stderr
    assert "Harbor fixture unloaded" in proc.stderr, proc.stderr
    return json.loads(proc.stdout)


info = ask("inspect")
assert info["has_info"] and info["has_menu"] and info["has_properties"], info
assert info["columns"] == [{"label": "Fixture Status", "attribute": "fixture::status",
                            "description": "Asynchronous status", "visible": True}], info
files = [uri, folder]
data = ask("metadata", files)["metadata"]
for key, status in [(uri, "File ready"), (folder, "Folder ready")]:
    assert data[key] == {"attributes": {"fixture::status": status},
                         "emblems": ["emblem-ok-symbolic"]}, data
models = ask("properties", files)["properties"]
assert models == [["Harbor Fixture", [["Selected", sample.name], ["Selected", home.name]]]], models


def menu(background=False, activate=None):
    return {"menu": {"background": background, "activate": activate}}


parent, = ask(menu(), files)["items"]
assert parent["label"] == "Harbor Fixture" and parent["icon"] == "folder-symbolic", parent
record, disabled = parent["children"]
assert record["label"] == "Record Selection" and record["enabled"], record
assert record["path"] == ["HarborFixture", "fixture", "record"], record
assert not disabled["enabled"] and not marker.exists()
ask(menu(activate=disabled["path"]), files, reject=True)
ask(menu(activate=["HarborFixture", "fixture", "missing"]), files, reject=True)
ask(menu(activate=record["path"]), files)
assert marker.read_text() == uri
marker.unlink()
assert ask(menu(True), [uri])["items"] == []
background, = ask(menu(True), [folder])["items"]
assert background["label"] == "Record Folder" and not marker.exists()
ask(menu(True, background["path"]), [folder])
assert marker.read_text() == folder
print("Extension fixture passed for columns, asynchronous metadata, properties and menu actions")
PY
