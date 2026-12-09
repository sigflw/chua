"""Serve the bundled explorer and byte ranges of a user-selected collection."""
import mimetypes
import re
import secrets
import sqlite3
from contextlib import closing
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from io import BytesIO
from pathlib import Path
from threading import Thread
from urllib.parse import unquote, urlsplit


class Viewer(ThreadingHTTPServer):
    def __init__(self, assets):
        super().__init__(("127.0.0.1", 0), ViewRequest)
        self.assets = assets.resolve()
        self.select(None)
        Thread(target=self.serve_forever, daemon=True).start()

    def select(self, collection):
        token = secrets.token_urlsafe(32)
        self.selection = token, collection
        self.url = f"http://127.0.0.1:{self.server_port}/{token}/index.html"
        if collection:
            self.url += "#collection"

    def close(self):
        self.shutdown()
        self.server_close()


class ViewRequest(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass  # Session URLs and user paths are private.

    def do_HEAD(self):
        self.serve(False)

    def do_GET(self):
        self.serve(True)

    def serve(self, body):
        token, root = self.server.selection
        if self.headers.get("Host") != f"127.0.0.1:{self.server.server_port}":
            return self.send_error(403)
        path = unquote(urlsplit(self.path).path)
        prefix = f"/{token}/"
        if not path.startswith(prefix):
            return self.send_error(404)
        relative = path[len(prefix):]
        if any(part in ("", ".", "..") for part in relative.split("/")):
            return self.send_error(404)
        try:
            if relative.startswith("collection/"):
                if root is None:
                    return self.send_error(404)
                name = relative.removeprefix("collection/")
                path = (root / name).resolve()
                if not path.is_relative_to(root):
                    return self.send_error(404)
                if name == "registry.sqlite":
                    # SQLite's backup API also sees committed WAL pages.
                    with closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)) as db:
                        with closing(sqlite3.connect(":memory:")) as snapshot:
                            db.backup(snapshot)
                            data = snapshot.serialize()
                    stream, size = BytesIO(data), len(data)
                elif name.startswith("data/") and path.is_relative_to(root / "data") and path.suffix == ".nc":
                    stream = path.open("rb")
                    size = stream.seek(0, 2)
                else:
                    return self.send_error(404)
                mime = "application/octet-stream"
            else:
                path = (self.server.assets / relative).resolve()
                if not path.is_relative_to(self.server.assets):
                    return self.send_error(404)
                stream = path.open("rb")
                size = stream.seek(0, 2)
                mime = mimetypes.guess_type(path)[0] or "application/octet-stream"
        except (ValueError, OSError, sqlite3.Error):
            return self.send_error(404)
        with stream:
            start, end = 0, size - 1
            byte_range = self.headers.get("Range")
            if byte_range:
                match = re.fullmatch(r"bytes=(\d+)-(\d*)", byte_range)
                if match:
                    start = int(match[1])
                    end = min(int(match[2]), end) if match[2] else end
                if not match or start > end:
                    return self.send_error(416)
            self.send_response(206 if byte_range else 200)
            self.send_header("Content-Type", mime)
            self.send_header("Cache-Control", "no-store")
            self.send_header("Referrer-Policy", "no-referrer")
            self.send_header("X-Content-Type-Options", "nosniff")
            self.send_header("Accept-Ranges", "bytes")
            self.send_header("Content-Length", str(end - start + 1))
            if byte_range:
                self.send_header("Content-Range", f"bytes {start}-{end}/{size}")
            self.end_headers()
            if body:
                stream.seek(start)
                left = end - start + 1
                try:
                    while left and (chunk := stream.read(min(left, 128 * 1024))):
                        self.wfile.write(chunk)
                        left -= len(chunk)
                except (BrokenPipeError, ConnectionResetError):
                    pass  # The user switched collections or closed the window.
