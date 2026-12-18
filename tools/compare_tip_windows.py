"""Evaluate two aggregate reports locally. No network access."""
import argparse
import json
import math
from pathlib import Path

from paired_tip import diagnostics
from qualify_tip import assessment


def compare(live, loaded, minimum_rate=None):
    issues = []
    assessments = []
    for name, report, history in [("live", live, False), ("loaded", loaded, True)]:
        # JSON serializes integer keys as strings. Recompute the gates instead
        # of trusting a saved pass flag or percentages rounded for display.
        report = dict(report, lag_counts={int(k): v for k, v in report["lag_counts"].items()})
        counts = report["counts"]
        if (sum(report["lag_counts"].values()) != report["paired"]
                or not 0 < report["paired"] <= counts["reference_healthy"] <= counts["scheduled"]
                or any(v < 0 for v in report["lag_counts"].values())):
            raise ValueError("inconsistent poll counts")
        report["diagnostics"] = diagnostics(report)
        verdict = assessment(report, history)
        assessments.append(verdict)
        if not verdict["passed"]:
            issues.append(name + "_window")
    if live["counts"]["scheduled"] != loaded["counts"]["scheduled"]:
        issues.append("different_durations")
    p95 = [(r["streams"].get("delay_s") or {}).get("p95") for r in (live, loaded)]
    extra = None
    if all(v is not None and math.isfinite(v) for v in p95):
        extra = (p95[1] - p95[0])*1000
        if extra > 250:
            issues.append("p95_increase")
    else:
        issues.append("insufficient_arrivals")
    rate = None
    if minimum_rate is not None:
        data = loaded.get("history") or {}
        duration = data.get("seconds", 0)
        if (not 3590 <= duration <= 3610 or loaded.get("missed_metrics") != 0
                or not (data.get("sources") or {}).get("commits")):
            issues.append("incomplete_rate_window")
        else:
            rate = data["delta"]["history_committed_total"] / duration
            if not math.isfinite(rate) or rate < minimum_rate:
                issues.append("backfill_rate")
    return dict(durable_per_s=rate, passed=not issues, issues=issues, live=assessments[0],
                loaded=assessments[1], additional_p95_ms=extra)


def load(path):
    with path.open("rb") as f:
        data = f.read(1_048_577)
    if len(data) > 1_048_576:
        raise ValueError("expected an aggregate report")
    return json.loads(data)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("live", type=Path)
    parser.add_argument("loaded", type=Path)
    parser.add_argument("--minimum-rate", type=int, choices=[2, 5, 10, 15])
    args = parser.parse_args()
    try:
        result = compare(load(args.live), load(args.loaded), args.minimum_rate)
    except (ValueError, KeyError, TypeError, OSError, ArithmeticError) as exc:
        parser.error("incomplete aggregate reports: " + type(exc).__name__)
    print(json.dumps(result, indent=2))
    raise SystemExit(0 if result["passed"] else 1)
