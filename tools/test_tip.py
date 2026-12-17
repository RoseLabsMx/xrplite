"""Offline vectors for measuring freshness without hiding stale ledgers."""
import io
from threading import Event
import unittest
from unittest.mock import patch

from tip_probe import reference
from tip_report import EPOCH, compare_rpc, records, summarize


def ref(at, n, close):
    return dict(kind="ref", at=at, seq=n, hash=f"{n:064X}" if n is not None else None, close=close)


def sample(at, n, close, age):
    return dict(ref(at, n, close), kind="local", utc=EPOCH+100+at, age=age,
                state="tracking" if age is not None else "syncing",
                quarantine=0, repair=0, join=0, filled=0, failures=0)


class Tips(unittest.TestCase):
    def test_lag_and_age(self):
        rows = [sample(0, None, 0, None), ref(1, 5, 100),
                sample(2, 5, 100, 2), ref(4, 6, 104), sample(5, 5, 100, 5),
                sample(6, 6, 104, 2), sample(7, 7, 107, 0), ref(8, 7, 107)]
        result = summarize(rows)
        self.assertEqual(result["startup_empty"], 1)
        self.assertEqual(result["first_equal_s"], 2)
        self.assertEqual(result["lag_counts"], {-1: 1, 0: 2, 1: 1})
        self.assertEqual(result["first_seen_delay_s"]["min"], -1)
        self.assertEqual(result["first_seen_delay_s"]["max"], 2)
        self.assertEqual(result["tip_age_s"]["median"], 2)

    def test_blocked_or_stale(self):
        rows = [ref(0, 5, 70), sample(0, 5, 70, 30), ref(1, 6, 101),
                sample(1, 5, 70, None), dict(kind="ref_error", at=2),
                sample(3, 6, 101, 2), dict(kind="miss", at=4),
                ref(5, 7, 105), sample(18, 7, 105, 13)]
        result = summarize(rows)
        self.assertEqual(result["tip_age_s"]["max"], 31)
        self.assertEqual(result["over_limit"], 1)
        self.assertEqual(result["latest_unavailable"], 1)
        self.assertEqual(result["missing_after_start"], 1)
        self.assertEqual(result["sequence_lag"]["n"], 2)

    def test_warm_restart_retains_later_stalls(self):
        rows = [ref(0, 7, 100), sample(1, 5, 69, None),
                sample(2, 7, 100, 2), ref(3, 8, 104),
                sample(4, 8, 104, 0), ref(35, 9, 135),
                sample(36, 8, 104, None)]
        result = summarize(rows)
        self.assertEqual(result["over_limit"], 2)
        self.assertEqual(result["first_equal_s"], 2)
        self.assertEqual(result["since_first_equal"]["over_limit"], 1)
        self.assertEqual(result["since_first_equal"]["sequence_lag"]["max"], 1)

    def test_overlay_rates(self):
        rows = [dict(sample(0, None, 0, None), sessions=0, requests=2, received=4, sent=10),
                ref(1, 6, 98),
                dict(sample(2, 6, 98, 4), sessions=3, requests=7, received=72, sent=16)]
        result = summarize(rows)["overlay"]
        self.assertEqual(result["sessions"]["median"], 3)
        self.assertEqual(result["requests_per_s"], 2.5)
        self.assertEqual(result["received_per_s"], 34)
        self.assertEqual(result["sent_per_s"], 3)
        rows[-1]["requests"] = 1
        with self.assertRaises(ValueError):
            summarize(rows)

    def test_rpc_observations(self):
        local = [sample(0, 6, 98, 2), sample(1, 6, 98, 3),
                 sample(2, 7, 101, 1), sample(4, 8, 103, 1)]
        rpc = [dict(utc=EPOCH+100.1, seq=6, hash=f"{6:064X}"),
               dict(utc=EPOCH+100.9, seq=7, hash=f"{7:064X}"),
               dict(utc=EPOCH+102.5, seq=7, hash=f"{7:064X}")]
        result = compare_rpc(local, rpc)
        self.assertEqual(result["lag_counts"], {0: 2, 1: 1})
        self.assertEqual(result["sample_skew_s"]["max"], .5)
        self.assertEqual(result["matched_hashes"], 2)
        self.assertEqual(result["first_seen_delay_s"]["median"], 1.1)
        for bad in [[], rpc[::-1], [dict(rpc[0], hash="B"*64)],
                    [*rpc[:2], dict(rpc[2], hash="C"*64)]]:
            with self.assertRaises(ValueError):
                compare_rpc(local, bad)

    def test_bad_evidence(self):
        for events in [
            [ref(0, 5, 99), dict(sample(1, 5, 99, 2), hash="A"*64)],
            [ref(0, 5, 99), sample(1, 5, 99, 2), sample(2, 4, 94, 8)],
            [ref(0, 5, 99), sample(15, 5, 99, 16)],
            [sample(0, 5, 99, 1)],
        ]:
            with self.assertRaises(ValueError):
                summarize(events)
        for text in ['{"a":1,"a":2}\n', '{}', 'x'*4096+'\n']:
            with self.assertRaises(ValueError):
                list(records(io.StringIO(text)))

    def test_only_ledger_subscription(self):
        def events():
            yield b'{"type":"response","id":1,"result":{},"status":"success"}'
            yield (b'{"type":"ledgerClosed","ledger_index":7,"ledger_time":101,'
                   b'"ledger_hash":"' + b'A'*64 + b'"}')
            yield b'{}'
        stop = Event()
        seen = []

        def collect(kind, **fields):
            seen.append((kind, fields))
            stop.set()

        with patch("tip_probe.messages", return_value=events()) as ws:
            reference(stop, collect)
            ws.assert_called_once_with()
        self.assertEqual(seen, [("ref", dict(seq=7, close=101, hash="A"*64))])


if __name__ == "__main__":
    unittest.main()
