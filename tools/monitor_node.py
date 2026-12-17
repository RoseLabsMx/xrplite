"""Sample an existing loopback node for a qualification interval. No public RPC."""
import argparse
import json
import time

from check_node import call
from observer_soak import sample


def record(port, through):
    metrics = sample(port)
    info = call(port, "server_info", {})["info"]
    n = metrics["xrplite_bodies_through"]
    fresh = info.get("validated_ledger", {})
    if n < through or metrics["xrplite_observer_quarantined"]:
        raise ValueError("regressed or quarantined")
    if fresh:
        if fresh["seq"] < n or info["server_state"] != "tracking":
            raise ValueError("inconsistent progress")
        support = call(port, "ledger_provenance", {"ledger_index": fresh["seq"]})
        if (support["supporting_sequence"] < fresh["seq"] or
                support["direct_quorum"] != (fresh["seq"] == support["supporting_sequence"])):
            raise ValueError("inconsistent support")
    return dict(utc=int(time.time()), through=n, state=info["server_state"],
                coverage=info["complete_ledgers"], fresh=fresh, metrics=metrics)


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--port", type=int, default=5005)
    p.add_argument("--seconds", required=True, type=int)
    args = p.parse_args()
    if not 1 <= args.port <= 65535 or not 1 <= args.seconds <= 31 * 86400:
        p.error("invalid port or duration")
    start = time.monotonic()
    through = missed = observed = 0
    while time.monotonic() - start < args.seconds:
        try:
            row = record(args.port, through)
            through = max(row["through"], row["fresh"].get("seq", 0))
            observed += 1
            missed += int(not row["fresh"])
        except OSError as exc:
            missed += 1
            row = dict(utc=int(time.time()), error=type(exc).__name__)
        row["elapsed"] = time.monotonic() - start
        print(json.dumps(row, sort_keys=True), flush=True)
        time.sleep(min(30, max(0, args.seconds - (time.monotonic()-start))))
    print(json.dumps(dict(elapsed=time.monotonic()-start, samples=observed,
                          unavailable=missed, through=through)), flush=True)
    if missed or not observed:
        raise SystemExit("review missing or stale samples")
