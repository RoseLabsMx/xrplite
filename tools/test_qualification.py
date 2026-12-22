import io
import json
import unittest
from unittest.mock import patch

from monitor_node import record

from qualification_report import comparisons, samples


def monitor():
    metrics = dict(xrplite_network_id=0, xrplite_peer_subnets=2,
                   xrplite_observer_quarantined=0, xrplite_pending_repairs=0,
                   xrplite_join_pending=0, xrplite_history_paused=0)
    for n in range(1, 4):
        yield dict(utc=1000+30*n, elapsed=30*n-29, through=n, coverage=f"1-{n}",
                   fresh=dict(seq=n, age=2), state="tracking",
                   metrics=dict(metrics, xrplite_bodies_through=n))
    yield dict(samples=3, unavailable=0, through=3, elapsed=90)


def log(rows):
    return io.StringIO("".join(json.dumps(r)+"\n" for r in rows))


def pair(n, parent, identity):
    return "".join(f"{n} {form} 8 {'a'*64} {identity*64} {parent*64}\n"
                   for form in ("binary", "expanded"))


class Campaign(unittest.TestCase):
    def test_continuity(self):
        self.assertEqual(samples(log(monitor()), 90)["samples"], 3)
        with self.assertRaises(ValueError):
            samples(log(monitor()))
        for field, value in [("state", "waiting_for_lists"), ("elapsed", 48),
                             ("through", 0), ("utc", 1500), ("coverage", "1-7")]:
            rows = list(monitor())
            rows[1][field] = value
            with self.assertRaises(ValueError):
                samples(log(rows), 90)
        with self.assertRaises(ValueError):
            samples(log(list(monitor())[:-1]), 90)

    def test_parent_and_resample(self):
        m = list(monitor())[0]["metrics"]
        info = dict(complete_ledgers="42-48", validated_ledger=dict(seq=48, age=2, hash="A"*64),
                    network_id=0, server_state="tracking", deferred_ledgers=1)
        support = dict(ledger_index=48, supporting_sequence=48, direct_quorum=True)

        def read(sequence):
            with patch("monitor_node.sample", side_effect=[dict(m, xrplite_bodies_through=n)
                                                        for n in sequence]), patch(
                    "monitor_node.call", side_effect=lambda p, name, args:
                    dict(info=info) if name == "server_info" else support):
                return record(5005, 47)
        row = read([49])
        self.assertEqual(row["deferred"], 1)
        self.assertEqual(read([47, 49])["first"]["through"], 47)
        with self.assertRaisesRegex(ValueError, "sampling skew") as exc:
            read([47, 48])
        self.assertEqual(len(exc.exception.observations), 2)
        for bad in [0, 2, True]:
            info["deferred_ledgers"] = bad
            with self.assertRaises(ValueError):
                read([49, 49])
        del info["deferred_ledgers"]
        with self.assertRaises(ValueError):
            read([49, 49])
        info.update(complete_ledgers="42-49", validated_ledger=dict(seq=49, age=0, hash="B"*64))
        support.update(ledger_index=49, supporting_sequence=49)
        self.assertEqual(read([48, 49])["deferred"], 0)
        support.update(direct_quorum=False)
        with self.assertRaises(ValueError):
            read([49])

    def test_deferred_report(self):
        rows = list(monitor())
        row = rows[1]
        row.update(through=3, deferred=1, support=dict(ledger_index=2, direct_quorum=True,
                                                      supporting_sequence=2))
        row["metrics"]["xrplite_bodies_through"] = 3
        self.assertEqual(samples(log(rows), 90)["samples"], 3)
        for key, bad in [("deferred", 0), ("support", {}), ("coverage", "1-1,2-2"),
                         ("fresh", dict(seq=2, age=121))]:
            with self.assertRaises(ValueError):
                samples(log([rows[0], dict(row, **{key: bad}), *rows[2:]]), 90)

    def test_backfill(self):
        from backfill_report import report

        rows = list(monitor())
        for i, row in enumerate(rows[:-1]):
            m = row["metrics"]
            m.update(xrplite_available_bytes=800-i, xrplite_process_read_bytes_total=i*100,
                     xrplite_overlay_received_bytes_total=i*500,
                     xrplite_overlay_sent_bytes_total=i*100, xrplite_live_committed_total=i)
            for key in ("recoveries", "recoveries_ge_15s", "recoveries_ge_60s",
                        "committed", "failed_batches", "peer_success", "peer_failure",
                        "live_wait_ms", "backoff_ms", "batch_ms", "batches", "reused"):
                m[f"xrplite_history_{key}_total"] = 0
        self.assertIsNone(report(log(rows))["peer_requests_per_commit"])
        rows[2]["metrics"].update(xrplite_history_committed_total=120,
                                  xrplite_history_peer_success_total=300)
        result = report(log(rows))
        self.assertEqual(result["history_ledgers_per_second"], 2)
        self.assertEqual(result["peer_requests_per_commit"], 2.5)
        self.assertEqual(result["deltas"]["process_read_bytes_total"], 200)
        self.assertIsNone(result["deltas"]["process_write_bytes_total"])
        rows[1]["metrics"]["xrplite_history_committed_total"] = 121
        with self.assertRaises(ValueError):
            report(log(rows))

    def test_sequence(self):
        a, b = pair(2, "A", "B"), pair(3, "B", "C")
        self.assertEqual(comparisons(io.StringIO(a+b), 2)["ledgers"], 2)
        for tail in [a, pair(4, "B", "C"), pair(3, "D", "C"), b[:-1],
                     b.replace("expanded 8", "expanded 7"), b.splitlines(True)[0]]:
            with self.assertRaises(ValueError):
                comparisons(io.StringIO(a+tail), 2)
        with self.assertRaises(ValueError):
            comparisons(io.StringIO(a+b))


if __name__ == "__main__":
    unittest.main()
