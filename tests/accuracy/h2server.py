"""HTTP/2 side of the mock: the same recorded responses, one DATA frame per event for a stream, within the
client's flow-control window. Needs the `h2` package (python3-h2)."""
import base64
import socket
import time
from collections.abc import Callable

import h2.config
import h2.connection
import h2.events

Lookup = Callable[[str], dict | None]
Split = Callable[[bytes, str | None], list[bytes]]


def serve(sock: socket.socket, lookup: Lookup, split: Split, case_header: str) -> None:
    """Answers every request on one HTTP/2 connection until the client closes it."""
    conn = h2.connection.H2Connection(h2.config.H2Configuration(client_side=False, header_encoding="utf-8"))
    conn.initiate_connection()
    sock.sendall(conn.data_to_send())
    cases: dict[int, str] = {}
    while data := sock.recv(65535):
        for ev in conn.receive_data(data):
            if isinstance(ev, h2.events.RequestReceived):
                cases[ev.stream_id] = dict(ev.headers).get(case_header.lower(), "")
            elif isinstance(ev, h2.events.DataReceived):
                conn.acknowledge_received_data(ev.flow_controlled_length, ev.stream_id)
            elif isinstance(ev, h2.events.StreamEnded):
                reply(conn, sock, ev.stream_id, lookup(cases.pop(ev.stream_id, "")), split)
            elif isinstance(ev, h2.events.ConnectionTerminated):
                sock.sendall(conn.data_to_send())
                return
        sock.sendall(conn.data_to_send())


def reply(conn: h2.connection.H2Connection, sock: socket.socket, sid: int, case: dict | None, split: Split) -> None:
    """The recorded status, headers and body of `case`, or 404 when there is none."""
    if case is None:
        conn.send_headers(sid, [(":status", "404"), ("content-length", "0")], end_stream=True)
        return
    body = base64.b64decode(case["body"])
    headers = [(":status", str(case["status"])), ("content-length", str(len(body)))]
    headers += [(n, v) for n, v in [("content-type", case["type"]), ("content-encoding", case["encoding"])] if v]
    headers += [(n.lower(), v) for n, v in case["headers"].items()]
    conn.send_headers(sid, headers)
    streaming = bool(case["framing"]) and not case["encoding"]
    parts = split(body, case["framing"]) if streaming else [body]
    gap = min(0.02, 1.0 / len(parts)) if streaming else 0.0
    for i, part in enumerate(parts or [b""]):
        send(conn, sock, sid, part, end=i == max(len(parts), 1) - 1)
        time.sleep(gap)


def send(conn: h2.connection.H2Connection, sock: socket.socket, sid: int, data: bytes, end: bool) -> None:
    """DATA frames for `data`, waiting for WINDOW_UPDATE when the client's window is spent."""
    while True:
        room = min(conn.local_flow_control_window(sid), conn.max_outbound_frame_size)
        if room > 0 or not data:
            part, data = data[:room], data[room:]
            conn.send_data(sid, part, end_stream=end and not data)
            sock.sendall(conn.data_to_send())
            if not data:
                return
            continue
        incoming = sock.recv(65535)
        if not incoming:
            return
        conn.receive_data(incoming)
        sock.sendall(conn.data_to_send())
