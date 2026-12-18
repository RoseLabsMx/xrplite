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
