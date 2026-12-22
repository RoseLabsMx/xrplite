"""Bounded, read-only Mainnet ledger notifications for the tip probe."""

from contextlib import nullcontext
import json
import re
import socket
import ssl
import time

MESSAGE = 128 * 1024
LIMIT = 128 * 1024 * 1024


def require(ok):
    if not ok:
        raise ValueError("invalid ledger stream message")


def decode(raw):
    def unique(pairs):
        obj = dict(pairs)
        require(len(obj) == len(pairs))
        return obj

    # Limit nesting even in ignored projection fields before object construction.
    depth = 0
    quoted = escaped = False
    for c in raw:
        if escaped:
            escaped = False
        elif c == 34:
            quoted = not quoted
        elif quoted:
            escaped = c == 92
        elif c in (91, 123):
            depth += 1
            require(depth <= 16)
        elif c in (93, 125):
            depth -= 1
    obj = json.loads(
        raw.decode("utf-8"),
        object_pairs_hook=unique,
        parse_constant=lambda _: require(False),
    )
    require(isinstance(obj, dict))
    return obj


def binary(value, limit):
    require(
        isinstance(value, str)
        and 0 < len(value) <= 2 * limit
        and len(value) % 2 == 0
        and re.fullmatch("[0-9A-Fa-f]+", value)
    )
    return bytes.fromhex(value)


def message(obj):
    match obj.get("type"):
        case "ledgerClosed":
            seq = obj.get("ledger_index")
            digest = binary(obj.get("ledger_hash"), 32)
            require(type(seq) is int and 0 < seq < 2**32 and len(digest) == 32)
            return b"C", seq.to_bytes(4) + digest
        case "response":
            require(
                type(obj.get("id")) is int
                and obj["id"] == 1
                and obj.get("status") == "success"
                and isinstance(obj.get("result"), dict)
                and "error" not in obj
            )
            return b"A", b""
        case _:
            raise ValueError("unexpected stream event")


def check_websockets():
    import websockets
    require(websockets.__version__ == "17.4")


def messages(endpoint=None, *, timed=False):
    # Direct connections only. The default public reference always uses TLS.
    # The paired probe supplies an explicitly authorized private HTTP/WS host.
    from websockets.client import ClientProtocol
    from websockets.frames import Opcode
    from websockets.http11 import Response
    from websockets.protocol import OPEN
    from websockets.uri import parse_uri

    check_websockets()
    uri = parse_uri("wss://s1.ripple.com/" if endpoint is None else f"ws://{endpoint[0]}:{endpoint[1]}/")
    ws = ClientProtocol(uri, max_size=MESSAGE)
    ws.send_request(ws.connect())
    with (
        socket.create_connection((uri.host, uri.port), timeout=5) as tcp,
        (ssl.create_default_context().wrap_socket(tcp, server_hostname=uri.host)
         if uri.secure else nullcontext(tcp)) as sock,
    ):

        def flush():
            for buf in ws.data_to_send():
                if buf:
                    sock.sendall(buf)

        flush()
        deadline = time.monotonic() + 10
        parts = bytearray()
        frames = controls = 0
        remaining = LIMIT
        while remaining:
            delay = deadline - time.monotonic()
            require(delay > 0)
            sock.settimeout(delay)
            data = sock.recv(min(4096, remaining))
            received = time.monotonic()
            require(data)
            remaining -= len(data)
            ws.receive_data(data)
            require(ws.handshake_exc is None and ws.parser_exc is None)
            flush()
            for event in ws.events_received():
                if isinstance(event, Response):
                    require(event.status_code == 101 and ws.state is OPEN)
                    ws.send_text(
                        b'{"command":"subscribe","id":1,"api_version":2,"streams":["ledger"]}'
                    )
                    flush()
                    deadline = time.monotonic() + 20
                elif event.opcode in (Opcode.PING, Opcode.PONG):
                    controls += 1
                    require(controls <= 2048)
                else:
                    require(event.opcode in (Opcode.TEXT, Opcode.CONT))
                    frames += 1
                    require(frames <= 64 and len(parts) + len(event.data) <= MESSAGE)
                    parts.extend(event.data)
                    if event.fin:
                        yield (received, bytes(parts)) if timed else bytes(parts)
                        parts.clear()
                        frames = 0
                        deadline = time.monotonic() + 20
    raise ValueError("stream exhausted")
