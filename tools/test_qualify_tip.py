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
    def test_peer_limit_diagnostic(self):
        from pathlib import Path
        from qualify_tip import latency_profile
        sample = (Path(__file__).resolve().parents[1] / "deploy/xrplite.cfg").read_text()
        base = latency_profile(sample, 20)
        self.assertIn("[database_path]\ndb\n", base)
        self.assertIn("low_latency=true", base.splitlines())
        self.assertEqual(latency_profile(sample, 40), base.replace("[peers_max]\n20\n", "[peers_max]\n40\n"))
        for limit in (1, 51, "40"):
            with self.assertRaises(ValueError):
                latency_profile(sample, limit)

    def test_timeout_warnings_keep_only_known_phases(self):
        from io import BytesIO
        from qualify_tip import read_timeouts
        prefix = b" UTC InboundLedger:WRN Acquisition delayed while "
        suffix = b" (peer timeout). Ledger 42 took 1500 ms\n"
        data = (prefix + b"fetching headers" + suffix + prefix + b"remote text" + suffix
                + prefix + b"checking parent proofs (io error). Ledger 42\n"
                + prefix + b"fetching transactions" + suffix)
        events = []
        read_timeouts(BytesIO(data), events)
        self.assertEqual([phase for _, phase in events], ["fetching headers", "fetching transactions"])

    def test_low_latency_samples(self):
        from pathlib import Path
        from qualify_tip import EXPERIMENTS, experimental_config
        for file in ("local.cfg", "xrplite.cfg"):
            text = (Path(__file__).resolve().parents[1] / "deploy" / file).read_text()
            self.assertIn("low_latency=false", text.splitlines())
            for mode, flags in EXPERIMENTS.items():
                result = experimental_config(text, mode, 180, False)
                if mode == "wait":
                    self.assertEqual(result, text.replace("low_latency=false", "low_latency=true"))
                else:
                    self.assertNotIn("low_latency=", result)
                    for flag in flags:
                        self.assertIn(flag + "=true", result.splitlines())
            with self.assertRaises(ValueError):
                experimental_config(text + "\nlow_latency=true", "wait", 180, False)
        result = sample()
        result["history"]["low_latency_enabled"] = 1
        self.assertIn("experimental_mode", assessment(result)["issues"])

    def test_experimental_config(self):
        from qualify_tip import experimental_config
        from paired_tip import history, COUNTERS
        text = "early_header=false\nearly_body=false\npreclose_cache=false"
        for i, mode in enumerate([None, "header", "body", "cache"]):
            self.assertEqual(experimental_config(text, mode, 180, False).count("=true"), i)
        proofs = text + "\nidle_proofs=false"
        self.assertEqual(experimental_config(proofs, "proofs", 180, False).count("=true"), 1)
        self.assertEqual(experimental_config(proofs, "proofs-header", 180, False).count("=true"), 2)
        self.assertEqual(experimental_config(proofs, "proofs-body", 180, False).count("=true"), 3)
        votes = proofs + "\nobserver_batches=false"
        self.assertEqual(experimental_config(votes, "votes", 180, False).count("=true"), 4)
        deep = votes + "\ndeep_live=false"
        config = experimental_config(deep, "depth", 180, False)
        self.assertIn("deep_live=true", config)
        self.assertIn("observer_batches=false", config)
        self.assertEqual(config.count("=true"), 4)
        config = experimental_config(deep + "\ndirect_wait=false", "wait", 180, False)
        self.assertIn("direct_wait=true", config)
        self.assertIn("observer_batches=false", config)
        self.assertEqual(config.count("=true"), 5)
        for seconds, loaded in [(3600, False), (180, True)]:
            with self.assertRaises(ValueError):
                experimental_config(text, "cache", seconds, loaded)
        counters = dict.fromkeys(COUNTERS, 0)
        a = dict(counters, preclose_cache_enabled=1, preclose_hit_total=5)
        b = dict(a, preclose_hit_total=9)
        measured = history([(0, a), (1, b)])
        self.assertEqual(measured["delta"]["preclose_hit_total"], 4)
        self.assertEqual(measured["preclose_cache_enabled"], 1)
        with self.assertRaises(ValueError):
            history([(0, dict(a, preclose_cache_enabled=0)), (1, b)])
        result = sample()
        result["history"]["preclose_cache_enabled"] = 1
        self.assertIn("experimental_mode", assessment(result)["issues"])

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

class ConcurrentHistory(unittest.TestCase):
    def test_checks_both_modes_and_increment(self):
        from compare_tip_windows import compare
        import json
        live, loaded = sample(), sample()
        for report in (live, loaded):
            report.update(paired=3600, missed_metrics=0)
            report["streams"]["delay_s"]["median"] = .1
        live["streams"]["delay_s"]["p95"] = .5
        loaded["history"]["optional_history_enabled"] = 1
        loaded["history"]["delta"]["history_committed_total"] = 300
        result = compare(json.loads(json.dumps(live)), loaded)
        self.assertTrue(result["passed"])
        self.assertEqual(result["additional_p95_ms"], 250)
        self.assertIn("incomplete_rate_window", compare(live, loaded, 10)["issues"])
        loaded["missed_metrics"] = 0
        loaded["history"].update(seconds=3600, sources={"commits": {"archive": 300}})
        self.assertEqual(compare(live, loaded, 10)["issues"], ["backfill_rate"])
        live["streams"]["delay_s"]["p95"] = .499
        self.assertEqual(compare(live, loaded)["issues"], ["p95_increase"])
        loaded["history"]["delta"]["history_committed_total"] = 0
        loaded["qualification"] = {"passed": True}
        self.assertIn("loaded_window", compare(live, loaded)["issues"])
        loaded["paired"] = 4000
        with self.assertRaises(ValueError):
            compare(live, loaded)
