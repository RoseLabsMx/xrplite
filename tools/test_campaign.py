import io
import sqlite3
import unittest
from types import SimpleNamespace
from unittest.mock import patch

from check_node import difference, compare
from ledger_digest import half
from compare_campaign import campaign, history, preflight
from indexer_load import check
from qualification_report import comparisons, diagnostics, samples
from test_qualification import pair, monitor, log


class Comparison(unittest.TestCase):
    def test_private_reference(self):
        for args in [(0, 1), (1, 0), (1, 1), (1, None)]:
            with self.assertRaises((ValueError, TypeError)), patch("compare_campaign.call") as call:
                preflight(*args, 1, 4)
            call.assert_not_called()
        lite = dict(network_id=0, build_version="XRPLite/0.1", complete_ledgers="1-4")
        ref = dict(lite, build_version="3.5.0")
        for change in [dict(network_id=1), dict(build_version="3.5.1"), dict(complete_ledgers="1-2,4-5")]:
            with patch("compare_campaign.call", side_effect=[dict(info=lite), dict(info=dict(ref, **change))]):
                with self.assertRaises(ValueError):
                    preflight(1, 2, 1, 4)

    def test_all_forms_and_header_types(self):
        raw = (40).to_bytes(4, "big")+bytes(114)
        identity = half(b"LWR\0"+raw).hex().upper()
        binary = dict(ledger_index=40, ledger_hash=identity, validated=True,
                      ledger=dict(closed=True, transactions=[], ledger_data=raw.hex().upper()))
        ledger = dict(closed=True, transactions=[], ledger_hash=identity, ledger_index="40",
                      total_coins="0", parent_hash="0"*64, transaction_hash="0"*64,
                      account_hash="0"*64, parent_close_time=0, close_time=0,
                      close_time_resolution=0, close_flags=0)
        v1 = dict(binary, ledger=ledger)
        v2 = dict(binary, ledger=dict(ledger, ledger_index=40))
        for change in [{}, dict(ledger_index="40"), dict(close_flags=False)]:
            other = dict(v2, ledger=dict(v2["ledger"], **change))
            with patch("check_node.call", side_effect=[binary]*4+[v1, v1, v2, other]):
                lines = []
                if change:
                    with self.assertRaises(ValueError):
                        compare(1, 40, reference=2, emit=lines.append, all_versions=True)
                else:
                    compare(1, 40, reference=2, emit=lines.append, all_versions=True)
                    self.assertEqual(len(lines), 2)

    @patch("compare_campaign.time.sleep")
    @patch("compare_campaign.preflight", return_value=["XRPLite/0.1", "3.5.0"])
    def test_restart(self, _, __):
        db = sqlite3.connect(":memory:")
        self.addCleanup(db.close)
        args = SimpleNamespace(first=2, end=3, port=1, reference=2, revision="a"*40)
        a, b = pair(2, "A", "B"), pair(3, "B", "C")
        with patch("compare_campaign.pair", side_effect=[a, OSError()]), self.assertRaises(OSError):
            campaign(db, args)
        self.assertEqual(history(db, 2)[0], 2)
        with patch("compare_campaign.pair", return_value=pair(2, "A", "C")), self.assertRaises(ValueError):
            campaign(db, args)
        with patch("compare_campaign.pair", side_effect=[a, b]) as fetch:
            report = campaign(db, args)
        self.assertEqual(fetch.call_args.args[-1], bytes.fromhex("B"*64))
        self.assertEqual(report["exact_pairs"], 2)
        self.assertEqual(report["failures"]["OSError"], 1)
        rows = []
        history(db, 2, rows.append)
        self.assertEqual(comparisons(io.StringIO("".join(rows)), 2)["last"], 3)
        db.execute("DELETE FROM pairs WHERE n=2")
        with self.assertRaises(ValueError):
            history(db, 2)

    def test_missing_ctid_and_type_regressions(self):
        # Shape of the 97 omissions at 109156914. No captured transactions.
        remote = [dict(position=i) for i in range(97)]
        local = [dict(row, ctid=f"C{109156914:07X}{i:04X}0000") for i, row in enumerate(remote)]
        self.assertEqual(difference(local, remote), "0.ctid")
        self.assertEqual(difference([{"n": 1}], [{"n": True}]), "0.n.value")
        expected = dict(hash="A", tx_blob="AA", meta_blob="BB")
        with self.assertRaises(ValueError):
            check(dict(expected, validated=True, meta_blob="CC"), "tx", {}, expected)


class Reports(unittest.TestCase):
    def test_v2(self):
        rows = list(monitor())
        for i, r in enumerate(rows[:-1]):
            r.update(schema=2, slot=i, deferred=0, build="XRPLite/0.1", support=dict(
                ledger_index=i+1, direct_quorum=True, supporting_sequence=i+1))
            r["fresh"]["hash"] = str(i)*64
            r["metrics"].update(xrplite_process_start_ms=42, xrplite_uptime_ms=30000*i,
                                xrplite_ready=1, xrplite_low_latency_enabled=0, events_total=i)
        rows[-1].update(schema=2, visible=3, slots=3, period=30, seconds=90,
                        revision="a"*40, profile="release")
        samples(log(rows), 90)
        with self.assertRaises(ValueError):
            samples(log([rows[0], *rows[2:]]), 90)
        rows[2]["metrics"]["events_total"] = 0
        with self.assertRaises(ValueError):
            samples(log(rows), 90)
        rows[2]["metrics"]["xrplite_process_start_ms"] += 1
        self.assertEqual(diagnostics(log(rows))["restarts_observed_minimum"], 1)
        self.assertEqual(diagnostics(log(rows))["counter_resets"], 1)
        self.assertEqual(diagnostics(log(rows[:2]))["scheduled"], None)

    def test_reserve(self):
        rows = [dict(slot=i, utc=i*30, elapsed=i*30, fresh=dict(seq=i+1),
                     metrics=dict(xrplite_available_bytes=(4 << 30)+240-i,
                                  xrplite_guard_available_bytes=5 << 30)) for i in range(121)]
        self.assertFalse(diagnostics(log(rows[:-1]))["seconds_to_reserve"])
        self.assertEqual(diagnostics(log(rows))["seconds_to_reserve"], {"available_bytes": 3600})
        rows[60]["metrics"]["xrplite_available_bytes"] += 100
        self.assertFalse(diagnostics(log(rows))["seconds_to_reserve"])
