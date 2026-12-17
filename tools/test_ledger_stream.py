"""Offline acquisition acceptance cases. No sockets or credentials."""
import unittest
from unittest.mock import MagicMock, patch

import ledger_stream as live


class LedgerStream(unittest.TestCase):
    def test_wire_limits(self):
        from websockets.utils import accept_key

        def receive(frame, redirect=False):
            sock = MagicMock()
            sock.__enter__.return_value = sock

            def response(_):
                if redirect:
                    return b"HTTP/1.1 302 Found\r\nLocation: wss://example.invalid/\r\nContent-Length: 0\r\n\r\n"
                request = sock.sendall.call_args.args[0]
                key = request.split(b"Sec-WebSocket-Key: ")[1].split(b"\r")[0]
                sock.recv.side_effect = [frame, b""]
                return (
                    b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\n"
                    b"Upgrade: websocket\r\nSec-WebSocket-Accept: "
                    + accept_key(key.decode()).encode()
                    + b"\r\n\r\n"
                )

            sock.recv.side_effect = response
            with (
                patch.object(
                    live.socket, "create_connection", return_value=sock
                ) as dial,
                patch.object(live.ssl, "create_default_context") as tls,
            ):
                tls.return_value.wrap_socket.return_value = sock
                try:
                    return next(live.messages())
                finally:
                    dial.assert_called_once()

        self.assertEqual(receive(b"\x01\x01{\x89\x00\x80\x01}"), b"{}")
        for frame in [
            b"\x82\x02{}",
            b"\x01\x00" + b"\x00\x00" * 63 + b"\x80\x00",
            b"\x81\x7f" + (live.MESSAGE + 1).to_bytes(8, "big"),
            b"\xc1\x02{}",
        ]:
            with self.assertRaises(ValueError):
                receive(frame)
        with self.assertRaises(ValueError):
            receive(b"", redirect=True)

    def test_json(self):
        for raw in [
            b'{"a":1,"a":2}',
            b'{"a":NaN}',
            b"[]",
            b'{"a":' + b"[" * 16 + b"]" * 16 + b"}",
        ]:
            with self.assertRaises(ValueError):
                live.decode(raw)

    def test_ledger_only(self):
        for kind in ("manifestReceived","validationReceived"):
            with self.assertRaises(ValueError):
                live.message({"type":kind})
        for value in (None, "0", "gg"*32, "ff"*33):
            with self.assertRaises(ValueError):
                live.message({"type":"ledgerClosed","ledger_index":42,"ledger_hash":value})
