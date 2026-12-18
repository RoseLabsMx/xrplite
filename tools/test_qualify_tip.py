import unittest

from qualify_tip import assessment


def sample():
    return dict(counts=dict(scheduled=3600, reference_healthy=3600),
                lag_counts={0: 3420, 1: 180},
                diagnostics=dict(limitations=[]),
                streams=dict(reference_closes=1000, unmatched_reference=1,
                             delay_s=dict(n=999, median=.2, p95=.75, p99=2),
                             lite=dict(snapshots=1), reference=dict(snapshots=1)),
                history=dict(optional_history_enabled=0, early_header_enabled=0,
                             final_direct_window=dict(direct_samples=256),
                             delta=dict(history_committed_total=0, live_committed_total=900)))


class Qualification(unittest.TestCase):
    def test_boundaries(self):
        result = sample()
        self.assertTrue(assessment(result)["passed"])
        result["streams"]["delay_s"]["median"] = .20001
        self.assertEqual(assessment(result)["issues"], ["delay_median"])
        result["streams"]["unmatched_reference"] = 2
        result["lag_counts"] = {0: 3419, 1: 181}
        self.assertEqual(assessment(result)["issues"], ["coverage", "delay_median", "same_tip"])

    def test_incomplete(self):
        result = sample()
        result["diagnostics"]["limitations"] = ["short_window", "stream_interruption"]
        result["history"] = None
        result["streams"] = {}
        self.assertFalse(assessment(result)["passed"])
        self.assertIn("short_window", assessment(result)["issues"])
        self.assertIn("early_header_mode", assessment(result)["issues"])
        self.assertIn("delay_p95", assessment(result)["issues"])
        self.assertIn("coverage", assessment(result)["issues"])

    def test_history_off(self):
        result = sample()
        result["history"]["delta"]["history_committed_total"] = 1
        self.assertEqual(assessment(result)["issues"], ["history_activity"])
