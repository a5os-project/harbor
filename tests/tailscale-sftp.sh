#!/usr/bin/env bash
# An offline network namespace, a disposable OpenSSH configuration and a real
# loopback SFTP server. Even a failed fixture cannot contact a real peer.
set -euo pipefail
binary=$(realpath "${1:-target/debug/harbor}")
root=$(mktemp -d)
trap 'rm -rf -- "$root"' EXIT
mkdir -p "$root"/{usr,etc,var,tmp,dev,proc,sys,run,root,home,ssh}
ln -s usr/bin usr/lib usr/lib64 usr/sbin "$root/"
modules=${ASYNCSSH_PATH:-/usr/lib/python3/dist-packages}
test -d "$modules/asyncssh" || { echo "Install python3-asyncssh or set ASYNCSSH_PATH." >&2; exit 1; }
podman run --rm -i --network=none --read-only \
    --volume /usr:/usr:ro --volume /etc:/etc:ro --volume "$root/ssh:/etc/ssh:ro" \
    --volume "$modules:/fixture-python:ro" --volume "$binary:/files:ro" \
    --tmpfs /root:rw,mode=700 --tmpfs /tmp:rw,exec,mode=1777 \
    --rootfs "$root" /bin/bash -eu -o pipefail <<'CONTAINER'
export HOME=/root LANG=C.UTF-8 XDG_RUNTIME_DIR=/tmp/run
mkdir -m700 /tmp/{run,bin,share} "$HOME"/{.ssh,Downloads}
printf 'A file from a Tailscale peer\n' >/tmp/share/Beacon.txt
cat > /tmp/bin/tailscale <<'CLI'
#!/bin/sh
[ "$*" = "status --json" ] || exit 1
echo '{"BackendState":"Running","Peer":{"fixture":{"HostName":"Atlas","Online":true,"TailscaleIPs":["100.64.1.2"]}}}'
CLI
chmod +x /tmp/bin/tailscale
export PATH="/tmp/bin:/usr/bin:/bin"
cat >/tmp/serve.py <<'PY'
import asyncio, asyncssh
from pathlib import Path

class Fixture(asyncssh.SSHServer):
    def begin_auth(self, username):
        return False

async def main():
    key=asyncssh.generate_private_key('ssh-ed25519')
    server=await asyncssh.create_server(Fixture, "127.0.0.1", 0,
        server_host_keys=[key],
        sftp_factory=lambda chan: asyncssh.SFTPServer(chan, chroot="/tmp/share"))
    port=server.get_port()
    home=Path.home()/".ssh"
    (home/"known_hosts").write_bytes(f"[127.0.0.1]:{port} ".encode()+key.export_public_key())
    (home/"config").write_text(f"Host 100.64.1.2\n    HostName 127.0.0.1\n    Port {port}\n    StrictHostKeyChecking yes\n")
    await server.wait_closed()

asyncio.run(main())
PY
PYTHONPATH=/fixture-python python3 /tmp/serve.py &
server=$!
trap 'kill "$server" 2>/dev/null || true' EXIT
for _ in {1..100}; do test -s "$HOME/.ssh/config" && break; sleep .05; done
test -s "$HOME/.ssh/config"
export GDK_BACKEND=x11 GSK_RENDERER=cairo GTK_A11Y=atspi GSETTINGS_BACKEND=memory
export LIBGL_ALWAYS_SOFTWARE=1 __EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json
timeout 35s xvfb-run -a -e /dev/stderr -s '-screen 0 1240x840x24 -nolisten tcp -extension GLX' dbus-run-session -- bash -eu <<'DESKTOP'
export AT_SPI_BUS_ADDRESS="$DBUS_SESSION_BUS_ADDRESS"
/usr/libexec/at-spi2-registryd >/tmp/atspi.log 2>&1 &
openbox --sm-disable >/tmp/wm.log 2>&1 &
/files "$HOME" >/tmp/app.log 2>&1 &
pid=$!
trap 'kill "$pid" 2>/dev/null || true; cat /tmp/app.log' EXIT
xdotool search --sync --onlyvisible --name 'Home — Files' >/dev/null
python3 - <<'PY'
import gi, subprocess, time
gi.require_version("Atspi","2.0")
from gi.repository import Atspi, GLib
Atspi.init()
def walk(n):
    if n is None:
        return
    yield n
    for i in range(n.get_child_count()):
        yield from walk(n.get_child_at_index(i))
def find(label):
    for _ in range(60):
        time.sleep(.15)
        try:
            rows=list(walk(Atspi.get_desktop(0)))
            for row in rows:
                if row.get_name()==label:
                    return row
        except GLib.Error:
            pass
    raise AssertionError((label, [r.get_name() for r in rows]))
peer=find("Atlas")
time.sleep(.4)
box=peer.get_extents(Atspi.CoordType.WINDOW)
window=subprocess.check_output(["xdotool","getactivewindow"],text=True).strip()
subprocess.run(["xdotool","mousemove","--window",window,str(box.x+45),str(box.y+18),"click","1"],check=True)
find("Beacon.txt")
PY
key(){ xdotool key --clearmodifiers "$@"; sleep .3; }
go(){ key ctrl+l; xdotool type --delay 12 "$1"; key Return; sleep .6; }
key ctrl+a
key ctrl+c
go '~/Downloads'
key ctrl+v
for _ in {1..60};do test -s "$HOME/Downloads/Beacon.txt" && break; sleep .1; done
cmp /tmp/share/Beacon.txt "$HOME/Downloads/Beacon.txt"
printf 'Reply\n' >"$HOME/Downloads/Reply.txt"
sleep .5
key ctrl+s
xdotool type 'Reply.txt'
key Return
key ctrl+c
go 'sftp://100.64.1.2/'
key ctrl+v
for _ in {1..60};do test -s /tmp/share/Reply.txt && break; sleep .1; done
cmp "$HOME/Downloads/Reply.txt" /tmp/share/Reply.txt
go '~'
gio mount -u 'sftp://100.64.1.2/'
key ctrl+w
wait "$pid"
! grep -Eq 'panicked|CRITICAL' /tmp/app.log || exit 1
echo 'Tailscale sidebar and two-way SFTP transfer passed on isolated loopback'
DESKTOP
CONTAINER
