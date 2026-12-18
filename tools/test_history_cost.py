import unittest
from history_cost import COST_KEYS, breakdown


class Accounting(unittest.TestCase):
    def test_partial_and_stalled_work(self):
        counters = dict.fromkeys(COST_KEYS, 0)
        counters.update(history_committed_total=0, history_peer_starts_total=4,
                        live_committed_total=100, join_committed_total=5)
        self.assertIsNone(breakdown(counters)["overlay_starts_per_fill"])
        counters.update(history_committed_total=4, history_pack_commits_total=1,
                        history_mixed_commits_total=1, history_rpc_commits_total=1)
        result = breakdown(counters)
        self.assertEqual(result["commits"]["ordinary"], 1)
        self.assertEqual(result["overlay_starts_per_fill"], 4 / 3)

    def test_paired_plot(self):
        import xml.etree.ElementTree as et
        from backfill_plot import plot
        from paired_tip import streams_report
        metrics = [(i*15, dict(history_committed_total=i*150, bodies_through=10000,
                              first_retained=9000-150*i)) for i in range(21)]
        stream = streams_report([[], []], [], True, metrics)
        stream["relative_ms"] = [[5000, -10], [10000, None]]
        drawing, summary = plot(dict(streams=stream))
        et.fromstring(drawing)
        self.assertEqual(summary["worst_sampled_minute"], 10)
        self.assertEqual(summary["five_minute_rates"], [10])
