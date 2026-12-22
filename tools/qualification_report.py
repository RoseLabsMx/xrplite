"""Check the shape and continuity of campaign logs. Does not certify their origin."""
import argparse
import json
import math
import re

from check_node import unique


def lines(source):
    while line := source.readline(20481):
        if len(line) > 20480 or not line.endswith("\n"):
            raise ValueError("oversize or truncated record")
        yield line


def validate_progress(row, stored, tip):
    m = row["metrics"]
    n = row["fresh"]["seq"]
    low, high = map(int, row["coverage"].split("-"))
    current = row.get("schema") == 2
    if (type(n) is not int or type(row["through"]) is not int or
            type(row["fresh"]["age"]) is not int or row["state"] != "tracking"
            or not 0 < low <= high == n <= 0xffffffff
            or not stored <= row["through"] == m["xrplite_bodies_through"]
            or n < tip or not 0 <= row["fresh"]["age"] <= 120):
        raise ValueError("inconsistent progress")
    if current or "deferred" in row:
        d = row.get("deferred")
        support = row.get("support") or {}
        if (type(d) is not int or d not in (0, 1) or n+d != row["through"]
                or support.get("ledger_index") != n or type(support.get("supporting_sequence")) is not int
                or not n <= support["supporting_sequence"] <= row["through"]
                or support.get("direct_quorum") is not (support["supporting_sequence"] == n)
                or (d and not support["direct_quorum"])):
            raise ValueError("inconsistent support or deferral")
        if current and not re.fullmatch("[0-9A-F]{64}", row["fresh"].get("hash", "")):
            raise ValueError("missing identity")
    elif row["through"] > n or row["through"] < tip:
        raise ValueError("legacy sample lacks deferral evidence")


def samples(source, required=30*86400):
    elapsed = tip = stored = count = 0
    start = last_progress = previous = identity = flags = schema = build = None
    summary = None
    for line in lines(source):
        row = json.loads(line, object_pairs_hook=unique)
        if summary is not None:
            raise ValueError("data after summary")
        if "samples" in row:
            summary = row
            continue
        if schema is None:
            schema = row.get("schema", 1)
        if schema not in (1, 2) or row.get("schema", 1) != schema or not row.get("fresh"):
            raise ValueError("missing or incompatible observation")
        t = row["elapsed"]
        if not math.isfinite(t) or not 0 < t - elapsed <= 45:
            raise ValueError("sample gap or monotonic clock regression")
        if start is None:
            start = row["utc"]-t
        if abs(row["utc"] - start - t) > 5:
            raise ValueError("clock drift")
        m = row["metrics"]
        n = row["fresh"]["seq"]
        validate_progress(row, stored, tip)
        if (m["xrplite_network_id"] != 0 or m["xrplite_peer_subnets"] < 2
                or m["xrplite_observer_quarantined"] or m["xrplite_pending_repairs"]
                or m["xrplite_join_pending"] or m["xrplite_history_paused"]):
            raise ValueError("unhealthy sample or regression")
        if schema == 2:
            settings = {k: v for k, v in m.items() if k.endswith("_enabled")}
            if (row["slot"] != count or not 0 <= t-count*30 <= 20
                    or not re.fullmatch(r"XRPLite/[A-Za-z0-9.+-]{1,64}", row.get("build") or "")
                    or not settings or m["xrplite_ready"] != 1 or m.get("xrplite_writer_failed")
                    or not all(k in m for k in ("xrplite_process_start_ms", "xrplite_uptime_ms"))
                    or (previous and previous.get("xrplite_clock_resets_total", 0) !=
                        m.get("xrplite_clock_resets_total", 0))
                    or (tip == n and identity != row["fresh"]["hash"])
                    or (previous and (settings != flags or build != row["build"]
                        or previous["xrplite_process_start_ms"] != m["xrplite_process_start_ms"]
                        or previous["xrplite_uptime_ms"] > m["xrplite_uptime_ms"]
                        or any(m.get(k, -1) < v for k, v in previous.items()
                               if k.partition("{")[0].endswith("_total"))))):
                raise ValueError("missing slot, build change, restart, reset or conflicting hash")
            previous, flags, build, identity = m, settings, row["build"], row["fresh"]["hash"]
        if n > tip:
            last_progress = t
        if t - last_progress > 120:
            raise ValueError("stalled tip")
        elapsed, tip, stored, count = t, n, row["through"], count+1
    if (not summary or not count or summary.get("schema", 1) != schema
            or summary["samples"] != count or summary["unavailable"]
            or summary["through"] != (stored if schema == 2 else tip)
            or not math.isfinite(summary["elapsed"]) or not 0 <= summary["elapsed"]-elapsed <= 45
            or summary["elapsed"] < required):
        raise ValueError("missing, short or inconsistent monitoring interval")
    if schema == 2 and (summary["visible"] != tip or summary["slots"] != count
            or summary["period"] != 30 or (summary["seconds"]+29)//30 != count
            or not required <= summary["seconds"] <= summary["elapsed"]
            or (required and (not re.fullmatch("[a-f0-9]{40}", summary["revision"])
                              or summary["profile"] != "release"))):
        raise ValueError("incomplete schedule or missing build metadata")
    return summary


def diagnostics(source):
    """Bounded diagnostic summary, even when strict continuity fails."""
    from collections import deque
    recent = deque(maxlen=121)
    previous = summary = None
    restarts = []
    observed = ready = restarts_seen = resets = missing = deferred = 0
    peaks = {}
    for line in lines(source):
        row = json.loads(line, object_pairs_hook=unique)
        if "samples" in row:
            summary = row
            continue
        slot = row.get("slot", observed)
        missing += max(0, slot-observed-missing)
        observed += 1
        m = row.get("metrics", {})
        ready += int(bool(row.get("fresh")))
        deferred += int(row.get("deferred") == 1)
        for key in ("process_resident_bytes", "process_cpu_millicores", "cgroup_memory_current_bytes"):
            if "xrplite_"+key in m:
                peaks[key] = max(peaks.get(key, 0), m["xrplite_"+key])
        if previous and m:
            old = previous["metrics"]
            changed = old.get("xrplite_process_start_ms") != m.get("xrplite_process_start_ms")
            reset = any(k.endswith("_total") and m.get(k, v) < v for k, v in old.items())
            resets += int(reset)
            if changed:
                restarts_seen += 1
                if len(restarts) < 100:
                    restarts.append([previous["utc"], row["utc"]])
            if changed or reset or row["elapsed"]-previous["elapsed"] > 45:
                recent.clear()
        if m:
            previous = row
        if not row.get("fresh"):
            recent.clear()
        else:
            recent.append(row)
    forecast = {}
    if recent and recent[-1] is previous and (dt := recent[-1]["elapsed"]-recent[0]["elapsed"]) >= 3590:
        for name, reserve in [("available_bytes", 4 << 30), ("guard_available_bytes", 256 << 20)]:
            free = [r["metrics"].get("xrplite_"+name) for r in recent]
            if (None not in free and free[-1] < free[0]
                    and all(a >= b for a, b in zip(free, free[1:]))):
                forecast[name] = int(max(0, free[-1]-reserve)*dt/(free[0]-free[-1]))
    total = max(observed+missing, (summary or {}).get("slots", 0))
    return dict(observations=observed, ready=ready, unavailable=total-ready, gaps=total-observed,
                scheduled=total if summary else None, deferred=deferred if summary and
                summary.get("schema") == 2 else None, restarts_observed_minimum=restarts_seen
                if previous and "xrplite_process_start_ms" in previous["metrics"] else None,
                restart_intervals_utc=restarts, counter_resets=resets, peaks=peaks,
                seconds_to_reserve=forecast, summary_present=bool(summary))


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
        print(json.dumps(diagnostics(args.monitor)), flush=True)
        args.monitor.seek(0)
        try:
            print("Monitor continuity", samples(args.monitor))
        except (ValueError, KeyError, TypeError) as exc:
            raise SystemExit(f"Monitoring incomplete or failed ({exc})") from None
    if args.comparisons:
        print("Comparison continuity", comparisons(args.comparisons))
