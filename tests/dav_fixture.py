"""Loopback-only WebDAV fixture. All shared files live in memory."""
import argparse
import time
from base64 import b64encode
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import urlsplit
from xml.sax.saxutils import escape

parser = argparse.ArgumentParser()
parser.add_argument("address", type=Path)
parser.add_argument("--authenticated", action="store_true")
parser.add_argument("--slow", action="store_true")
parser.add_argument("--archives", action="store_true")
args = parser.parse_args()
AUTH = "Basic " + b64encode(b"harbor:seashell").decode()
files = {"/remote.txt": b"Harbor remote test\n"}
folders = {"/"}
if args.slow:
    for name in ("/first.txt", "/second.txt"):
        files[name] = name[1].encode() * (4 * 1024 * 1024)


class Share(BaseHTTPRequestHandler):
    def parse_request(self):
        if not super().parse_request():
            return False
        if args.authenticated and self.headers.get("Authorization") != AUTH:
            self.send(401)
            return False
        self.path = self.path.rstrip("/") or "/"
        return True

    def send(self, code, body=b"", mime="text/plain"):
        self.send_response(code)
        if code == 401:
            self.send_header("WWW-Authenticate", 'Basic realm="Harbor fixture"')
        self.send_header("Content-Type", mime)
        self.send_header("Content-Length", str(len(body)))
        methods = "OPTIONS, PROPFIND, HEAD, GET"
        if args.archives:
            methods += ", PUT, MKCOL, MOVE, DELETE"
        elif args.authenticated:
            methods += ", PUT"
        self.send_header("Allow", methods)
        self.send_header("DAV", "1")
        self.end_headers()
        if args.slow and self.command == "GET":
            try:
                for offset in range(0, len(body), 32768):
                    self.wfile.write(body[offset:offset + 32768])
                    time.sleep(0.03)
            except (BrokenPipeError, ConnectionResetError):
                pass  # The test cancels one of the transfers.
        elif self.command != "HEAD":
            self.wfile.write(body)

    def do_OPTIONS(self):
        self.send(200)

    def do_GET(self):
        if self.path in files:
            self.send(200, files[self.path])
        else:
            self.send(404)

    do_HEAD = do_GET

    def do_PUT(self):
        if not args.archives and (not args.authenticated or self.path != "/sample.txt"):
            self.send(403)
            return
        size = int(self.headers.get("Content-Length", -1))
        if not 0 <= size <= (8 * 1024 * 1024 if args.archives else 4096):
            self.send(411)
            return
        payload = self.rfile.read(size)
        if args.archives and self.path.endswith("/denied.txt"):
            self.send(403)
            return
        files[self.path] = payload
        if args.archives and self.path.endswith("/cancel.txt"):
            args.address.with_name("cancel-upload").touch()
            time.sleep(0.25)
        self.send(201)

    def do_MKCOL(self):
        if not args.archives:
            self.send(403)
        elif self.path in folders or self.path in files:
            self.send(405)
        else:
            folders.add(self.path)
            self.send(201)

    def do_DELETE(self):
        if not args.archives:
            self.send(403)
        elif self.path in files:
            del files[self.path]
            self.send(204)
        elif self.path in folders:
            if any(name.startswith(self.path + "/") for name in folders.union(files)):
                self.send(409)
            else:
                folders.remove(self.path)
                self.send(204)
        else:
            self.send(404)

    def do_MOVE(self):
        target = urlsplit(self.headers["Destination"]).path.rstrip("/")
        if not args.archives or target == "/blocked":
            self.send(403)
            return
        if target == "/late.zip":
            files[target] = b"created during upload"
        if target in folders or (target in files and self.headers.get("Overwrite") == "F"):
            self.send(412)
            return
        for name in folders.union(files):
            if name == self.path or name.startswith(self.path + "/"):
                dest = target + name[len(self.path):]
                if name in files:
                    files[dest] = files.pop(name)
                else:
                    folders.remove(name)
                    folders.add(dest)
        self.send(201)

    def do_PROPFIND(self):
        if self.path not in folders and self.path not in files:
            self.send(404)
            return
        names = [self.path]
        if self.path in folders and self.headers.get("Depth") != "0":
            names.extend(
                name for name in folders.union(files)
                if name != "/" and str(Path(name).parent) == self.path
            )
        xml = '<?xml version="1.0"?><D:multistatus xmlns:D="DAV:">'
        for name in names:
            kind = "<D:collection/>" if name in folders else ""
            mime = "httpd/unix-directory" if name in folders else "text/plain"
            href = name + "/" if name in folders and name != "/" else name
            xml += f"""<D:response><D:href>{escape(href)}</D:href><D:propstat><D:prop>
            <D:resourcetype>{kind}</D:resourcetype>
            <D:getcontenttype>{mime}</D:getcontenttype>
            <D:getcontentlength>{len(files.get(name, b""))}</D:getcontentlength>
            <D:getlastmodified>Tue, 01 Jan 2019 00:00:00 GMT</D:getlastmodified>
            </D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>"""
        self.send(207, (xml + "</D:multistatus>").encode(), "application/xml")


with ThreadingHTTPServer(("127.0.0.1", 0), Share) as server:
    args.address.write_text(f"dav://127.0.0.1:{server.server_port}/")
    server.serve_forever()
