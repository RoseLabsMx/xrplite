import unittest
from unittest.mock import patch

from paired_tip import COUNTERS, EPOCH, Node, history, report


def row(n, at, **changes):
    return dict(dict(seq=n, hash=f"{n:064X}", start=at, end=at+.01,
                     close=n*4, ready=True, age=3), **changes)


class Paired(unittest.TestCase):
    def test_same_clock(self):
        pairs = [(EPOCH+43, row(10, 0), row(10, 0, age=1)),
                 (EPOCH+44, row(11, 1), row(10, 1)),
                 (EPOCH+45, row(11, 2), row(11, 2))]
        result = report(pairs)
        self.assertEqual(result["first_polled_delay_s"]["median"], -1)
        self.assertEqual(result["paired_age_difference_s"]["min"], -4)
        self.assertEqual(result["lite"]["common_clock_age_s"]["median"], 1)
        self.assertEqual(result["reference"]["reported_age_s"]["min"], 1)

    def test_missing_and_skewed(self):
        pairs = [(EPOCH+43, row(10, 0), row(10, 0)), (EPOCH+44, {}, row(11, 1)),
                 (EPOCH+45, row(11, 2, age=31), row(11, 2)),
                 (EPOCH+46, row(11, 3), {}), (EPOCH+47, row(11, 4.2), row(11, 4)),
                 (EPOCH+52, row(11, 9), row(13, 9))]
        result = report(pairs)
        self.assertEqual(result["counts"]["local_unavailable"], 2)
        self.assertEqual(result["max_unavailable_polls"], 2)
        self.assertEqual(result["counts"]["reference_unavailable"], 1)
        self.assertEqual(result["counts"]["skew_over_100ms"], 1)
        self.assertEqual(result["unmatched_reference"], 1)
        self.assertEqual(result["skipped_reference_sequences"], 1)
        self.assertEqual(result["lag_counts"], {0: 1, 2: 1})

    def test_conflict_and_regression(self):
        for bad in (row(10, 1, hash="B"*64), row(10, 1, close=7), row(9, 1)):
            with self.assertRaises(ValueError):
                report([(EPOCH+43, row(10, 0), row(10, 0)), (EPOCH+44, bad, row(10, 1))])

    def test_history_reset(self):
        a = dict.fromkeys(COUNTERS, 0)
        b = dict(a, history_committed_total=15, join_committed_total=30)
        self.assertEqual(history([(0, a), (15, b)])["durable_per_s"], 1)
        with self.assertRaises(ValueError):
            history([(0, b), (5, a), (15, b)])

    def test_poll(self):
        node = Node(("127.0.0.1", 1), True)
        info = dict(network_id=0, build_version="XRPLite/test", server_state="tracking",
                    validated_ledger=dict(seq=42, hash="B"*64, age=5))
        header = dict(ledger_index=42, ledger_hash="B"*64, close_time=168)
        with patch("paired_tip.request", side_effect=[
                (3, dict(info=info)), (4, dict(validated=True, ledger=header)),
                (5, dict(info=info)), TimeoutError()]) as get:
            self.assertEqual(node.poll()["end"], 3)
            self.assertEqual(node.poll()["close"], 168)
            self.assertFalse(node.poll())
            self.assertEqual(get.call_count, 4)
