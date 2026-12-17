import hashlib
import json
from pathlib import Path
import tempfile
import unittest

from history_bundle import pack
from ledger_digest import half


def export():
    lines = (Path(__file__).parents[1]/"tests/fixtures/109037289.txt").read_text().splitlines()
    header, digest = lines[0].split()
    rows = [dict(zip(("tx_blob", "meta_blob", "hash"), line.split())) for line in lines[1:]]
    return dict(result=dict(ledger_index=109037289, ledger_hash=digest, status="success",
                            ledger=dict(ledger_data=header, closed=True, transactions=rows)))


class HistoryBundle(unittest.TestCase):
    def test_public_export(self):
        with tempfile.TemporaryDirectory() as tmp:
            f = Path(tmp)/"export"
            raw = export()
            f.write_text(json.dumps(raw))
            b = pack([f])
            self.assertEqual(b[:4], b"XLHB")
            self.assertEqual(b[24:56], hashlib.sha256(b[56:]).digest())
            self.assertEqual(hashlib.sha256(b).hexdigest(), "fea5140414ca9426e43ed6dab904a195d22e8b4b7d192a4542ec5b20e60d4f12")
            for paths in ([], [f, f], [f]*33):
                with self.assertRaises(ValueError):
                    pack(paths)
            raw["result"]["ledger"]["transactions"].pop()
            f.write_text(json.dumps(raw))
            with self.assertRaises(ValueError):
                pack([f])

    def test_order(self):
        with tempfile.TemporaryDirectory() as tmp:
            paths = []
            parent = bytes(32)
            for n in (7, 8):
                h = bytearray(118)
                h[:4] = n.to_bytes(4)
                h[12:44] = parent
                h[108:112] = (n-1).to_bytes(4)
                h[112:116] = n.to_bytes(4)
                parent = half(b"LWR\0"+h)
                p = Path(tmp)/str(n)
                p.write_text(json.dumps(dict(result=dict(ledger_index=str(n), status="success",
                    ledger_hash=parent.hex().upper(), ledger=dict(closed=True, transactions=[],
                    ledger_data=h.hex().upper())))))
                paths.append(p)
            self.assertEqual(len(pack(paths[::-1])), 20+2*(36+118+4))
            with self.assertRaises(ValueError):
                pack(paths)
