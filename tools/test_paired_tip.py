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

    def test_recovery_and_unmatched(self):
        from paired_tip import diagnostics
        pairs = [(EPOCH+43, row(10, 0), row(10, 0)),
                 (EPOCH+44, row(10, 1), row(11, 1)),
                 (EPOCH+45, {}, row(11, 2)),
                 (EPOCH+46, row(11, 3), row(11, 3))]
        result = report(pairs)
        self.assertEqual(result["regained_parity_s"]["median"], 2)
        result["missed_metrics"] = 1
        result["streams"] = dict(reference_closes=4, unmatched_reference=1,
                                 lite=dict(errors=1), delay_s=dict(n=3))
        d = diagnostics(result)
        self.assertEqual(d["fresh_pct"], 75)
        self.assertEqual(d["within_one_pct"], 75)
        self.assertEqual(d["matched_stream_pct"], 75)
        self.assertIn("stream_interruption", d["limitations"])
        self.assertIn("short_window", d["limitations"])
        self.assertIn("incomplete_metrics", d["limitations"])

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

    def test_optional_measurements(self):
        a = dict(dict.fromkeys(COUNTERS, 0), process_resident_bytes=600,
                 process_read_bytes_total=12, optional_history_enabled=1)
        b = dict(a, process_resident_bytes=150, process_read_bytes_total=17,
                 process_cpu_millicores=45, direct_header_ms_p95=300)
        result = history([(0, a), (15, b)])
        self.assertEqual(result["gauges"]["process_resident_bytes"]["max"], 600)
        self.assertEqual(result["gauges"]["process_cpu_millicores"]["n"], 1)
        self.assertEqual(result["delta"]["process_read_bytes_total"], 5)
        self.assertEqual(result["final_direct_window"], {"direct_header_ms_p95": 300})
        self.assertIsNone(result["requests_per_commit"])
        with self.assertRaises(ValueError):
            history([(0, a), (15, dict(b, optional_history_enabled=0))])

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


class Streams(unittest.TestCase):
    @staticmethod
    def event(at, n, kind="close"):
        return (at, kind, n, f"{n:064X}", n*4)

    def test_five_minute_boundaries(self):
        from paired_tip import streams_report
        e = self.event
        # Keep a late reply across the split, an early one on the other
        # side, a missing close, and a reply received during drain.
        a = [e(0, 9, "snapshot"), e(5, 10), e(305.5, 11), e(305.75, 12), e(905.5, 14)]
        b = [e(0, 9, "snapshot"), e(4, 10), e(304, 11), e(306, 12), e(605, 13), e(904, 14), e(905, 15)]
        offsets = {t: close-t-1 for t, _, _, _, close in b}
        with self.assertRaises(ValueError):
            streams_report((a[1:], b), [], clock_offsets=offsets, windows=(5, 3))
        first, second, third = streams_report(
            (a, b), [], clock_offsets=offsets, windows=(5, 3))["five_minutes"]
        self.assertEqual(first["raw_ms"]["p95"], 1500)
        self.assertEqual(first["after_eligible_ms"]["p95"], 500)
        self.assertEqual(second["raw_ms"]["median"], -250)
        self.assertEqual(third["reference_closes"], 2)
        self.assertEqual(third["unmatched"], 1)
        self.assertEqual(third["at_least_750ms"], 1)
        self.assertEqual(third["clock_at_least_750ms"], 2)
        self.assertEqual(third["raw_ms"]["n"], 1)

    def test_snapshot_reconnect_and_skips(self):
        from paired_tip import streams_report
        e = self.event
        a = [e(0, 9, "snapshot"), e(1, 10), e(2, 10), (3, "error", None, None, None),
             e(5, 11, "snapshot"), e(9, 13)]
        b = [e(.1, 9, "snapshot"), e(1.2, 10), e(4, 11), e(7, 12), e(8, 13)]
        result = streams_report((a, b), [])
        self.assertEqual(result["lite"], dict(snapshots=2, duplicates=1, errors=1, skipped=1))
        self.assertEqual(result["unmatched_reference"], 2)
        self.assertNotIn("relative_ms", result)
        self.assertEqual(streams_report((a, b), [], True)["relative_ms"],
                         [[0, -200], [2800, None], [5800, None], [6800, 1000]])
        self.assertAlmostEqual(result["delay_s"]["min"], -.2)
        self.assertEqual(result["delay_s"]["p99"], 1)

    def test_stream_mismatch(self):
        from paired_tip import streams_report
        e = self.event
        for bad in [[e(1, 11), e(2, 10)], [(1, "close", 10, "B"*64, 40)],
                    [(1, "close", 10, f"{10:064X}", 41)]]:
            with self.assertRaises(ValueError):
                streams_report((bad, []), [(EPOCH+43, row(10, 0), {})])

    def test_close_lead_preserves_signed_delays_and_gaps(self):
        from paired_tip import streams_report
        e = self.event
        streams = ([e(2, 10)], [e(.75, 10), e(6.5, 11)])
        with patch("paired_tip.time.time", return_value=EPOCH+50), \
                patch("paired_tip.time.monotonic", return_value=12):
            result = streams_report(streams, [], True)
        self.assertEqual(result["close_lead_ms"], [1250, -500])
        self.assertNotIn("clock_offset_range_ms", result)
        self.assertEqual(result["relative_ms"], [[0, 1250], [5750, None]])
        self.assertEqual(result["delay_s"]["median"], 1.25)
        self.assertEqual(result["clock_floor_ms"]["n"], 1)
        self.assertEqual(result["clock_floor_ms"]["p95"], 1250)
        self.assertEqual(result["after_eligible_ms"]["p95"], 0)
        self.assertNotIn("close_lead_ms", streams_report(streams, []))

    def test_eligibility_is_paired_before_ranking(self):
        from paired_tip import streams_report
        e = self.event
        streams = ([e(2, 10), e(8, 11), e(11, 12)], [e(1, 10), e(6.5, 11), e(11.25, 12)])
        with patch("paired_tip.time.time", return_value=EPOCH+50), \
                patch("paired_tip.time.monotonic", return_value=12):
            result = streams_report(streams, [], True)
        self.assertEqual(result["after_eligible_ms"]["min"], -250)
        self.assertEqual(result["after_eligible_ms"]["p95"], 1500)
        self.assertEqual(result["clock_floor_ms"]["p95"], 1000)
        self.assertEqual(result["delay_s"]["p95"], 1.5)

    def test_offset_change_does_not_rewrite_earlier_receipts(self):
        from paired_tip import streams_report
        e = self.event
        streams = ([e(2, 10), e(6, 11)], [e(1, 10), e(5, 11)])
        result = streams_report(streams, [], True, clock_offsets={1: 38, 5: 38.1})
        self.assertEqual(result["clock_offset_range_ms"], 100)
        self.assertEqual(result["close_lead_ms"], [1000, 900])
        self.assertEqual(result["after_eligible_ms"]["p95"], 100)
        self.assertEqual(result["delay_s"]["p95"], 1)

    def test_subscription(self):
        from paired_tip import Event, Queue, listen
        stop, sink = Event(), Queue()
        def feed():
            yield 0, (b'{"id":1,"type":"response","status":"success","result":'
                      b'{"ledger_index":10,"ledger_time":40,"ledger_hash":"' + b'A'*64 + b'"}}')
            yield 1, (b'{"type":"ledgerClosed","ledger_index":11,"ledger_time":44,'
                      b'"ledger_hash":"' + b'B'*64 + b'"}')
            stop.set()
        offsets = {}
        with patch("paired_tip.messages", return_value=feed()) as stream:
            listen(("127.0.0.1", 6006), stop, sink, offsets)
            stream.assert_called_once_with(("127.0.0.1", 6006), timed=True)
        self.assertEqual(list(offsets), [1])
        self.assertEqual(sink.get_nowait()[:3], (0, "snapshot", 10))
        self.assertEqual(sink.get_nowait()[:3], (1, "close", 11))
