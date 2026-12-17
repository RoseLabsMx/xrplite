"""Regression vectors from the public, independently captured ledger fixture."""
import unittest
from pathlib import Path

from ledger_digest import verify, frame


class Commitment(unittest.TestCase):
    def test_blob_lengths(self):
        for n, code in [(192, "c0"), (193, "c100"), (12480, "f0ff"), (12481, "f10000")]:
            self.assertEqual(frame(bytes(n))[:-n].hex(), code)

    def test_public_ledger(self):
        header, *rows = (Path(__file__).parents[1] / "tests/fixtures/109037289.txt").read_text().splitlines()
        raw, digest = header.split()
        txs = [dict(zip(("tx_blob", "meta_blob", "hash"), row.split())) for row in rows]
        r = dict(ledger_hash=digest, ledger=dict(closed=True, ledger_data=raw, transactions=txs))
        verify(r, 109037289)
        with self.assertRaisesRegex(ValueError, "parent"):
            verify(r, 109037289, bytes(32))
        txs.append(txs[0])
        with self.assertRaisesRegex(ValueError, "duplicate"):
            verify(r, 109037289)
        txs.pop()
        txs[0]["meta_blob"] += "00"
        with self.assertRaisesRegex(ValueError, "root"):
            verify(r, 109037289)


if __name__ == "__main__":
    unittest.main()
