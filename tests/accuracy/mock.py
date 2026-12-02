"""TLS mock of the providers' APIs: answers each request with the response recorded for the case named in its
X-Accuracy-Case header, streaming one event per HTTP chunk as the provider did."""
import base64
import errno
import http.server
import re
import socketserver
import ssl
import struct
import subprocess
import threading
import time
from pathlib import Path

from .cases import read_json

CASE_HEADER = "X-Accuracy-Case"


def events(body: bytes, framing: str | None) -> list[bytes]:
    """A recorded stream split into the pieces a streaming server sends one at a time."""
    if framing == "sse":
        return [e for e in re.split(rb"(?<=\n\n)|(?<=\r\n\r\n)", body) if e]
    if framing == "ndjson":
        return body.splitlines(keepends=True)
    if framing == "eventstream":  # AWS event stream: each message starts with its 4-byte total length
        parts, i = [], 0
        while i + 4 <= len(body):
            n = struct.unpack(">I", body[i : i + 4])[0] or len(body) - i
            parts.append(body[i : i + n])
            i += n
        return parts
    return [body]


class Handler(http.server.BaseHTTPRequestHandler):
    """Replays the recorded response of the requested case."""

    protocol_version = "HTTP/1.1"
    responses_by_case: dict[str, dict] = {}

    def do_POST(self) -> None:
        self.rfile.read(int(self.headers.get("Content-Length", 0)))
        case = self.responses_by_case.get(self.headers.get(CASE_HEADER, ""))
        if case is None:
            self.send_response(404)
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        self.reply(case)

    def reply(self, case: dict) -> None:
        body = base64.b64decode(case["body"])
        self.send_response(int(case["status"]))
        for name, value in [("Content-Type", case["type"]), ("Content-Encoding", case["encoding"]), *case["headers"].items()]:
            if value:
                self.send_header(name, value)
        if not case["framing"] or case["encoding"]:
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return
        # One HTTP chunk per event, at most 1 s in all, so each event reaches the client in its own read.
        parts = events(body, case["framing"])
        gap = min(0.02, 1.0 / len(parts))
        self.send_header("Transfer-Encoding", "chunked")
        self.end_headers()
        for part in parts:
            time.sleep(gap)
            self.wfile.write(f"{len(part):x}\r\n".encode() + part + b"\r\n")
            self.wfile.flush()
        self.wfile.write(b"0\r\n\r\n")

    def handle(self) -> None:
        if self.request.selected_alpn_protocol() == "h2":
            from . import h2server  # only when a client asks for HTTP/2, so HTTP/1.1 runs need no h2 package

            h2server.serve(self.request, self.responses_by_case.get, events, CASE_HEADER)
        else:
            super().handle()

    def log_message(self, *_: object) -> None:
        pass


class Server(socketserver.ThreadingMixIn, socketserver.TCPServer):
    allow_reuse_address = True
    daemon_threads = True


def bind(port: int, wait: float = 70.0) -> Server:
    """A server on 127.0.0.1:port. Connections a server stopped just before closed itself wait 60 s in TIME_WAIT,
    and keep the port if that server did not set SO_REUSEADDR."""
    deadline = time.monotonic() + wait
    while True:
        try:
            return Server(("127.0.0.1", port), Handler)
        except OSError as e:
            if e.errno != errno.EADDRINUSE:
                raise
            if time.monotonic() >= deadline:
                holder = subprocess.run(["ss", "-tanp", f"sport = :{port}"], capture_output=True, text=True, check=False)
                raise OSError(e.errno, f"port {port} stays in use: {holder.stdout.strip() or holder.stderr.strip()}") from e
            time.sleep(0.2)


def start(cases_file: Path, cert: Path, key: Path, port: int) -> Server:
    """Serves the recorded responses on 127.0.0.1:port from a background thread."""
    Handler.responses_by_case = {c["id"]: c for c in read_json(cases_file)}
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.minimum_version = ssl.TLSVersion.TLSv1_2  # as the providers' APIs
    context.set_alpn_protocols(["h2", "http/1.1"])
    context.load_cert_chain(cert, key)
    server = bind(port)
    server.socket = context.wrap_socket(server.socket, server_side=True)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server
