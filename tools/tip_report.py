"""Summarize tip_probe JSONL. Reference data is diagnostic only."""
import argparse
from bisect import bisect_left
from collections import Counter
import json
import math
import re
from statistics import median

from check_node import unique

EPOCH = 946684800


def stats(values):
    data = sorted(values)
    if not data:
        return None
    return dict(n=len(data), min=round(data[0], 3), median=round(median(data), 3),
                p95=round(data[math.ceil(.95 * len(data))-1], 3),
                p99=round(data[math.ceil(.99 * len(data))-1], 3), max=round(data[-1], 3))


def summarize(events, max_age=30):
    first = last = last_ref = last_change = first_tracking = first_current = None
    ref, local = {}, {}
    counters = ("requests", "received", "sent")
    traffic_start = traffic_end = None
    sessions = []
    ages, ref_ages, lead, stalls = [], [], [], []
    settled_age, settled_lag = [], []
    states = Counter()
    missing = before = lost = unavailable = errors = breaks = joins = 0
    issues = 0
    clock = -1
    for e in events:
        t = e["at"]
        if not math.isfinite(t) or t < clock:
            raise ValueError("non-monotonic events")
        clock = t
        kind = e["kind"]
        if kind == "ref_error":
            last_ref = None
            errors += 1
            continue
        if kind == "miss":
            missing += 1
            lost += first is not None
            continue
        seq = e["seq"]
        if seq is not None:
            if (type(seq) is not int or not 0 < seq < 2**32
                    or type(e["close"]) is not int or not 0 <= e["close"] < 2**32
                    or not re.fullmatch("[A-F0-9]{64}", e["hash"])):
                raise ValueError("malformed ledger identity")
            for seen in (ref, local):
                if seq in seen and (seen[seq]["hash"], seen[seq]["close"]) != (e["hash"], e["close"]):
                    raise ValueError(f"conflicting ledger {seq}")
        if kind == "ref" and seq is not None:
            if last_ref and seq != last_ref["seq"] + 1:
                breaks += 1
            last_ref = e
            ref.setdefault(seq, e)
            continue
        if kind != "local":
            raise ValueError("unknown event")
        if e.get("sessions") is not None:
            if any(type(e[k]) is not int or e[k] < 0 for k in ("sessions", *counters)):
                raise ValueError("invalid overlay metrics")
            if traffic_end and any(e[k] < traffic_end[k] for k in counters):
                raise ValueError("overlay counters reset during capture")
            traffic_start = traffic_start or e
            traffic_end = e
            if seq is not None:
                sessions.append(e["sessions"])
        if e["quarantine"] or e["repair"]:
            issues += 1
        if first is None:
            if seq is None:
                before += 1
                continue
            first = e
            last_change = t
        states[e["state"]] += 1
        unavailable += e["age"] is None
        joins += bool(e["join"])
        if first_tracking is None and e["age"] is not None:
            first_tracking = t
        if seq is None:
            continue
        if last and seq < last["seq"]:
            raise ValueError("coverage regressed")
        if last and seq > last["seq"]:
            stalls.append(t-last_change)
            last_change = t
        local.setdefault(seq, e)
        last = e
        # Reconstruct age from the explicit header even when latest reads are blocked.
        now = int(e["utc"]) - EPOCH
        ages.append(now - e["close"])
        if last_ref and 0 <= t - last_ref["at"] <= 12:
            ref_ages.append(now - last_ref["close"])
            lead.append(last_ref["seq"] - seq)
            if first_current is None and lead[-1] == 0 and e["age"] is not None:
                first_current = t
            if first_current is not None:
                settled_lag.append(lead[-1])
        if first_current is not None:
            settled_age.append(ages[-1])
    if first is None or not lead:
        raise ValueError("no paired observations")
    matched = sorted(ref.keys() & local.keys())
    if not matched:
        raise ValueError("no shared ledger hashes")
    # Omit the first retained tip, which may predate the monitor.
    delay = [local[n]["at"]-ref[n]["at"] for n in matched if n != first["seq"]]
    overlay = None
    if traffic_start and traffic_end["at"] > traffic_start["at"]:
        duration = traffic_end["at"]-traffic_start["at"]
        overlay = dict(sessions=stats(sessions), elapsed_s=round(duration, 3))
        for key in counters:
            overlay[key+"_per_s"] = round((traffic_end[key]-traffic_start[key])/duration, 3)
    return dict(first_tip_s=first["at"], first_tracking_s=first_tracking, overlay=overlay,
                first_equal_s=first_current, first_seq=first["seq"], last_seq=last["seq"],
                last_paired_lag=lead[-1], distinct_tips=len(local),
                startup_empty=before, missing=missing, missing_after_start=lost,
                states=dict(states), latest_unavailable=unavailable,
                tip_age_s=stats(ages), over_limit=sum(a > max_age for a in ages),
                future_close=sum(a < 0 for a in ages), ref_age_s=stats(ref_ages),
                sequence_lag=stats(lead), lag_counts=dict(sorted(Counter(lead).items())),
                since_first_equal=dict(tip_age_s=stats(settled_age),
                                       sequence_lag=stats(settled_lag),
                                       over_limit=sum(a > max_age for a in settled_age)),
                first_seen_delay_s=stats(delay), matched_hashes=len(matched),
                ref_errors=errors, ref_discontinuities=breaks, joins=joins,
                repair_or_quarantine=issues, max_unchanged_s=round(max(stalls+[clock-last_change]), 3),
                backfilled=last["filled"]-first["filled"], peer_failures=last["failures"])


def compare_rpc(events, samples):
    """Pair by receipt time on one host. Never retain a stale RPC observation."""
    hashes = {}
    rpc_first, local_first = {}, {}
    times = []
    for row in samples:
        t, seq, digest = row["utc"], row["seq"], row["hash"]
        if (not math.isfinite(t) or (times and t <= times[-1])
                or type(seq) is not int or not 0 < seq < 2**32
                or not re.fullmatch("[A-F0-9]{64}", digest)):
            raise ValueError("malformed RPC observation")
        if hashes.setdefault(seq, digest) != digest:
            raise ValueError(f"conflicting RPC ledger {seq}")
        times.append(t)
        rpc_first.setdefault(seq, t)

    lag, skew = [], []
    for e in events:
        if e["kind"] not in ("ref", "local") or e["seq"] is None:
            continue
        seq = e["seq"]
        if seq in hashes and hashes[seq] != e["hash"]:
            raise ValueError(f"conflicting RPC ledger {seq}")
        if e["kind"] != "local":
            continue
        t = e["utc"]
        local_first.setdefault(seq, t)
        i = bisect_left(times, t)
        near = min(samples[max(0, i-1):i+1], key=lambda r: abs(r["utc"]-t), default=None)
        if near and abs(near["utc"]-t) <= .75:
            lag.append(near["seq"]-seq)
            skew.append(abs(near["utc"]-t))
    matched = local_first.keys() & rpc_first.keys()
    if not matched or not lag:
        raise ValueError("no shared RPC ledger hashes or paired samples")
    first = next(iter(local_first))
    delay = [local_first[n]-rpc_first[n] for n in matched if n != first]
    return dict(matched_hashes=len(matched), sequence_lag=stats(lag),
                first_seen_delay_s=stats(delay), lag_counts=dict(sorted(Counter(lag).items())),
                sample_skew_s=stats(skew))


def records(source):
    for _ in range(10000):
        line = source.readline(4097)
        if not line:
            return
        if len(line) > 4096 or not line.endswith("\n"):
            raise ValueError("invalid record length")
        yield json.loads(line, object_pairs_hook=unique)
    raise ValueError("too many records")


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("log", type=argparse.FileType("r"))
    p.add_argument("--max-age", type=int, default=30)
    p.add_argument("--rpc-samples", type=argparse.FileType("r"),
                   help="optional sanitized server_info observations in JSONL")
    args = p.parse_args()
    if not 1 <= args.max_age <= 120:
        p.error("max age must be in 1–120 seconds")
    events = list(records(args.log))
    result = summarize(events, args.max_age)
    if args.rpc_samples:
        result["rpc"] = compare_rpc(events, list(records(args.rpc_samples)))
    print(json.dumps(result, indent=2))
