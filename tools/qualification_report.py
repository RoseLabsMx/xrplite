"""Check the shape and continuity of campaign logs. Does not certify their origin."""
import argparse
import json
import math
import re

from check_node import unique


def lines(source):
    while line := source.readline(16385):
        if len(line) > 16384 or not line.endswith("\n"):
            raise ValueError("oversize or truncated record")
        yield line


def samples(source, required=30*86400):
    elapsed = tip = count = 0
    start = last_progress = None
    summary = None
    for line in lines(source):
        row = json.loads(line, object_pairs_hook=unique)
        if summary is not None:
            raise ValueError("data after summary")
        if "samples" in row:
            summary = row
            continue
        t = row["elapsed"]
        if not math.isfinite(t) or not 0 < t - elapsed <= 45:
            raise ValueError("sample gap or monotonic clock regression")
        if start is None:
            start = row["utc"]
        if abs(row["utc"] - start - t) > 5:
            raise ValueError("clock drift")
        m = row["metrics"]
        n = row["fresh"]["seq"]
        low, high = map(int, row["coverage"].split("-"))
        if (row["state"] != "tracking" or m["xrplite_network_id"] != 0
                or m["xrplite_peer_subnets"] < 2 or m["xrplite_observer_quarantined"]
                or m["xrplite_pending_repairs"] or m["xrplite_join_pending"]
                or m["xrplite_history_paused"] or not 0 < low <= high == n
                or not tip <= row["through"] == m["xrplite_bodies_through"] <= n
                or not 0 <= row["fresh"]["age"] <= 120):
            raise ValueError("unhealthy sample or regression")
        if n > tip:
            last_progress = t
        if t - last_progress > 120:
            raise ValueError("stalled tip")
        elapsed, tip, count = t, n, count + 1
    if (not summary or not count or summary["samples"] != count or summary["unavailable"]
            or summary["through"] != tip or not math.isfinite(summary["elapsed"])
            or not 0 <= summary["elapsed"] - elapsed <= 45
            or summary["elapsed"] < required):
        raise ValueError("missing, short or inconsistent monitoring interval")
    return summary


def comparisons(source, required=1_000_000):
    previous = seq = binary = None
    count = 0
    for line in lines(source):
        number, form, size, digest, identity, parent = line.split()
        n = int(number)
        if (not 1 <= n <= 0xffffffff or not 0 <= int(size) <= 131072
                or not re.fullmatch("[a-f0-9]{64}", digest)
                or not all(re.fullmatch("[A-F0-9]{64}", h) for h in (identity, parent))):
            raise ValueError("invalid comparison")
        pair = n, size, identity, parent
        if binary is None:
            if form != "binary" or (seq is not None and (n != seq+1 or parent != previous)):
                raise ValueError("gap, duplicate or parent mismatch")
            binary = pair
        else:
            if form != "expanded" or pair != binary:
                raise ValueError("mismatched response pair")
            count += 1
            seq, previous, binary = n, identity, None
    if binary or count < required:
        raise ValueError("incomplete differential run")
    return dict(first=seq-count+1, last=seq, ledgers=count)


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--monitor", type=argparse.FileType("r"))
    p.add_argument("--comparisons", type=argparse.FileType("r"))
    args = p.parse_args()
    if not args.monitor and not args.comparisons:
        p.error("supply at least one log")
    if args.monitor:
        print("Monitor continuity", samples(args.monitor))
    if args.comparisons:
        print("Comparison continuity", comparisons(args.comparisons))
