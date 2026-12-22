"""Bounded, read-only paired Mainnet observations. Aggregate statistics and optional relative arrival timings."""
import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
import http.client
import ipaddress
import json
import math
from statistics import median
from queue import Full, Queue
import re
from threading import Event, Thread
import time

from ledger_stream import decode, message, messages, require
from tip_report import EPOCH, stats

COUNTERS = ("history_committed_total", "history_failed_batches_total",
            "history_live_wait_ms_total", "history_backoff_ms_total",
            "history_peer_success_total", "history_peer_failure_total",
            "live_committed_total", "join_committed_total", "repair_committed_total",
            "overlay_received_bytes_total", "overlay_sent_bytes_total")
from history_cost import COST_KEYS, breakdown

EXPERIMENT_FLAGS = ("low_latency_enabled", "direct_wait_enabled", "deep_live_enabled", "observer_batches_enabled", "idle_proofs_enabled",
                    "early_header_enabled", "early_body_enabled", "preclose_cache_enabled")
OPTIONAL = COST_KEYS + EXPERIMENT_FLAGS + (
            "early_header_attempts_total", "early_header_reused_total",
            "live_tx_replies_total", "announcement_waits_total",
            "direct_waits_total", "direct_announcements_total",
            "idle_proof_rounds_total", "idle_proof_ready_total", "idle_proof_failures_total",
            'live_errors_total{reason="timeout"}',
            "live_failed_batches_total", "live_backoff_ms_total",
            "early_body_attempts_total", "early_body_reused_total",
            "preclose_seen_total", "preclose_hit_total", "preclose_saved_total",
            "live_switch_total", "live_peer_success_total", "live_peer_failure_total",
            "vote_frames_total", "vote_cache_hits_total", "vote_lock_ns_total",
            "vote_verify_ns_total", "vote_collect_ns_total", "optional_history_enabled", "live_probes_total", "live_probe_ms_total", "live_pacing_us_total",
            "vote_write_us_total", "vote_writes_total", "vote_groups_total", "process_read_bytes_total",
            "process_write_bytes_total", "cgroup_memory_high_total", "cgroup_oom_kill_total",
            "cgroup_cpu_throttled_us_total",
            'history_errors_total{reason="busy"}', 'live_errors_total{reason="busy"}')
GAUGES = ("startup_ms", "first_ready_ms", "journal_bytes", "segment_bytes", "guard_bytes",
          "join_pending_seconds", "repair_pending_seconds", "first_retained", "bodies_through", "history_staged_peak_bytes", "process_resident_bytes", "process_cpu_millicores", "cgroup_memory_current_bytes",
          "cgroup_memory_peak_bytes", "cgroup_inactive_file_bytes", "history_stalled_ms",
          "history_paused", "peer_sessions", "cgroup_memory_limit_bytes",
          "cgroup_cpu_limit_millicores")
DIRECT = {"direct_samples", "direct_support_samples"} | {
    f"direct_{name}_ms_p{p}" for p in (50, 95, 99) for name in (
        "support_to_unlock", "before_attempt", "connect", "header", "proofs",
        "body", "locks", "commit", "prune")}
DIRECT |= {f"direct_{which}_{phase}_us" for which in ("latest", "slowest") for phase in
           ("support_to_unlock", "before_attempt", "connect", "header", "proofs", "body", "locks", "commit", "prune")}
ERRORS = (OSError, http.client.HTTPException, ValueError, KeyError, TypeError, AttributeError)


def request(endpoint, method=None, **options):
    with closing(http.client.HTTPConnection(*endpoint, timeout=2)) as conn:
        if method:
            conn.request("POST", "/", json.dumps(dict(method=method, params=[options])),
                         {"Content-Type": "application/json"})
        else:
            conn.request("GET", "/metrics")
        response = conn.getresponse()
        data = response.read(65537)
        end = time.monotonic()
        require(response.status == 200 and len(data) <= 65536)
        if method:
            result = decode(data)["result"]
            require(result["status"] == "success")
            return end, result
        gauges = {}
        for line in data.decode().splitlines():
            name, value = line.split()
            key = name.removeprefix("xrplite_")
            if key in COUNTERS + OPTIONAL + GAUGES or key in DIRECT:
                require(key not in gauges and value.isdecimal())
                gauges[key] = int(value)
        require(all(k in gauges for k in COUNTERS))
        return end, gauges


def identity(seq, digest):
    require(type(seq) is int and 0 < seq < 2**32 and isinstance(digest, str)
            and re.fullmatch("[0-9a-fA-F]{64}", digest))
    return seq, digest.upper()


class Node:
    def __init__(self, endpoint, lite):
        self.endpoint, self.lite = endpoint, lite
        self.headers = {}

    def poll(self):
        start = time.monotonic()
        try:
            end, result = request(self.endpoint, "server_info")
            info = result["info"]
            require(info["network_id"] == 0 and
                    info["build_version"].startswith("XRPLite/") == self.lite)
            row = dict(start=start, end=end)
            tip = info.get("validated_ledger")
            if tip is None:
                state = info.get("server_state")
                if state in ("waiting_for_lists", "syncing", "connecting", "halted", "disconnected"):
                    row["unavailable_state"] = state
                return row
            seq, digest = identity(tip["seq"], tip["hash"])
            age = tip["age"]
            require(type(age) is int and 0 <= age < 2**32)
            row.update(seq=seq, hash=digest, age=age,
                       ready=info["server_state"] in
                       (("tracking",) if self.lite else ("full", "proposing", "validating")))
            if (seq, digest) not in self.headers:
                try:
                    _, reply = request(self.endpoint, "ledger", ledger_index=seq)
                    h = reply["ledger"]
                    require(reply["validated"] is True and int(h["ledger_index"]) == seq
                            and h["ledger_hash"].upper() == digest
                            and type(h["close_time"]) is int and 0 <= h["close_time"] < 2**32)
                    self.headers[seq, digest] = h["close_time"]
                except ERRORS:
                    return row
            row["close"] = self.headers[seq, digest]
            return row
        except ERRORS:
            return {}


def history(samples):
    if len(samples) < 2:
        return None
    counters = set(COUNTERS)
    for k in OPTIONAL:
        present = [row[k] for _, row in samples if k in row]
        if any(y < x for x, y in zip(present, present[1:])):
            raise ValueError("optional counter reset")
        if len(present) == len(samples):
            counters.add(k)
    for (t, prev), (u, cur) in zip(samples, samples[1:]):
        if u <= t or any(cur[k] < prev[k] for k in counters):
            raise ValueError("acquisition counters reset")
    (start, first), (end, last) = samples[0], samples[-1]
    require(end > start)
    delta = {k: last[k]-first[k] for k in sorted(counters)}
    enabled = first.get("optional_history_enabled")
    if any(delta.pop(key, 0) for key in EXPERIMENT_FLAGS):
        raise ValueError("candidate configuration changed")
    if delta.pop("optional_history_enabled", 0):
        raise ValueError("history configuration changed")
    commits = delta["history_committed_total"]
    requests = delta["history_peer_success_total"] + delta["history_peer_failure_total"]
    gauges = {k: stats([m[k] for _, m in samples if k in m]) for k in GAUGES}
    return dict(sources=breakdown(delta), seconds=round(end-start, 3), samples=len(samples), delta=delta,
                gauges={k: v for k, v in gauges.items() if v},
                final_direct_window={k: v for k, v in last.items() if k in DIRECT},
                requests_per_commit=round(requests/commits, 3) if commits else None,
                optional_history_enabled=enabled if "optional_history_enabled" in counters else None,
                **{key: first[key] if key in counters else None for key in EXPERIMENT_FLAGS},
                durable_per_s=round(delta["history_committed_total"]/(end-start), 3))


def report(pairs, measures=(), max_age=30):
    first = [{}, {}]
    seen, closes = {}, {}
    counts = Counter()
    rtts, ages, reported = ([], []), ([], []), ([], [])
    lag, offsets, skew = [], [], []
    outage = longest = 0
    behind = None
    recoveries = []
    for utc, a, b in pairs:
        counts["scheduled"] += 1
        ok = []
        for i, row in enumerate((a, b)):
            if "end" in row:
                rtts[i].append(1000*(row["end"]-row["start"]))
            if "seq" not in row:
                ok.append(False)
                continue
            n = row["seq"]
            if seen.setdefault(n, row["hash"]) != row["hash"]:
                raise ValueError("conflicting validated hash")
            if "close" in row and closes.setdefault(n, row["close"]) != row["close"]:
                raise ValueError("conflicting close time")
            if first[i] and n < next(reversed(first[i])):
                raise ValueError("validated sequence regression")
            if row["ready"] and row["age"] <= max_age:
                first[i].setdefault(n, row["end"])
            ok.append(row["ready"] and row["age"] <= max_age)
        if not ok[1]:
            counts["reference_unavailable"] += 1
            if behind is not None:
                counts["interrupted_recoveries"] += 1
                behind = None
            outage = 0
            continue
        counts["reference_healthy"] += 1
        if not ok[0]:
            counts["local_unavailable"] += 1
            counts["unavailable_" + a.get("unavailable_state", "other")] += 1
            outage += 1
            longest = max(longest, outage)
            continue
        outage = 0
        gap = max(abs(a[k]-b[k]) for k in ("start", "end"))
        skew.append(gap*1000)
        if gap > .1:
            counts["skew_over_100ms"] += 1
            continue
        at = max(a["end"], b["end"])
        if a["seq"] < b["seq"]:
            if behind is None:
                behind = at
        elif behind is not None:
            recoveries.append(at-behind)
            behind = None
        lag.append(b["seq"]-a["seq"])
        for i, row in enumerate((a, b)):
            reported[i].append(row["age"])
        if "close" not in a or "close" not in b:
            counts["missing_headers"] += 1
            continue
        for i, row in enumerate((a, b)):
            ages[i].append(utc-EPOCH-row["close"])
        offsets.append(b["close"]-a["close"])
    if not all(first) or not lag:
        raise ValueError("no healthy paired observations")
    lo = max(next(iter(side)) for side in first)
    shared = sorted(n for n in first[1] if n > lo and n in first[0])
    delays = [first[0][n]-first[1][n] for n in shared]
    if behind is not None:
        counts["unfinished_recoveries"] += 1
    return dict(counts=dict(counts), max_unavailable_polls=longest,
                regained_parity_s=stats(recoveries),
                paired=len(lag), skew_ms=stats(skew), lag_counts=dict(sorted(Counter(lag).items())),
                first_polled_delay_s=stats(delays), skipped_reference_sequences=sum(
                    n-m-1 for m, n in zip(first[1], list(first[1])[1:])),
                unmatched_reference=sum(n > lo and n not in first[0] for n in first[1]),
                paired_age_difference_s=stats(offsets), history=history(measures),
                **{name: dict(rtt_ms=stats(rtts[i]), reported_age_s=stats(reported[i]),
                              common_clock_age_s=stats(ages[i]))
                   for i, name in enumerate(("lite", "reference"))})


def listen(endpoint, stop, sink, clock_offsets=None):
    delay = 5
    while not stop.is_set():
        try:
            with closing(messages(endpoint, timed=True)) as stream:
                ack = True
                for at, raw in stream:
                    if stop.is_set():
                        return
                    if clock_offsets is not None and not ack:
                        # Capture alongside the receipt, before decoding or queuing.
                        clock_offsets[at] = time.time() - time.monotonic() - EPOCH
                    obj = decode(raw)
                    tag = message(obj)[0]
                    require(tag == (b"A" if ack else b"C"))
                    if ack:
                        obj = obj["result"]
                    seq, digest = identity(obj["ledger_index"], obj["ledger_hash"])
                    close = obj["ledger_time"]
                    require(type(close) is int and 0 <= close < 2**32)
                    sink.put_nowait((at, "snapshot" if ack else "close", seq, digest, close))
                    if not ack:
                        delay = 5
                    ack = False
        except ERRORS:
            pass
        except Full:
            return
        if not stop.is_set():
            try:
                sink.put_nowait((time.monotonic(), "error", None, None, None))
            except Full:
                return
            stop.wait(delay)
            delay = min(delay*2, 60)


def latency_windows(a, b, closes, offsets, start, count):
    """Partition by first reference receipt. Match across all window edges."""
    windows = []
    for i in range(count):
        left = start + i*300
        refs = [(n, t) for n, t in b.items() if left <= t < left+300]
        delays = [1000*(a[n]-t) for n, t in refs if n in a]
        floors = [1000*max(0, closes[n]-(t+offsets[t])) for n, t in refs]
        residual = [1000*(a[n]-t)-floor for (n, t), floor in zip(refs, floors) if n in a]
        windows.append(dict(
            reference_closes=len(refs), unmatched=len(refs)-len(delays),
            raw_ms=stats(delays), clock_floor_ms=stats(floors), after_eligible_ms=stats(residual),
            at_least_750ms=sum(d >= 750 for d in delays),
            clock_at_least_750ms=sum(f >= 750 for f in floors)))
    return windows


def streams_report(streams, pairs, relative_timings=False, measures=(), clock_offsets=None,
                   windows=None):
    seen, closes = {}, {}
    arrivals, health = [], []
    for _, a, b in pairs:
        for row in (a, b):
            if "seq" in row:
                n = row["seq"]
                seen[n] = row["hash"]
                if "close" in row:
                    closes[n] = row["close"]
    for events in streams:
        first, counts = {}, Counter()
        cursor = None
        for at, kind, n, digest, close in events:
            if kind == "error":
                counts["errors"] += 1
                continue
            if seen.setdefault(n, digest) != digest or closes.setdefault(n, close) != close:
                raise ValueError("conflicting stream identity")
            if cursor is not None and n < cursor:
                raise ValueError("stream sequence regression")
            if kind == "snapshot":
                counts["snapshots"] += 1
            elif n == cursor:
                counts["duplicates"] += 1
            else:
                first[n] = at
            if cursor is not None:
                counts["skipped"] += max(0, n-cursor-1)
            cursor = n
        arrivals.append(first)
        health.append(dict(counts))
    a, b = arrivals
    delays = [a[n]-b[n] for n in b if n in a]
    # Keep sub-millisecond differences at the qualification thresholds.
    distribution = stats(delays)
    if delays:
        delays.sort()
        distribution.update(min=delays[0], median=median(delays), max=delays[-1],
                            p95=delays[math.ceil(.95*len(delays))-1],
                            p99=delays[math.ceil(.99*len(delays))-1])
    result = dict(lite=health[0], reference=health[1], delay_s=distribution,
                  reference_closes=len(b), unmatched_reference=len(b)-len(delays),
                  unmatched_lite=len(a)-len(delays))
    if windows:
        if any(not events or events[0][1] != "snapshot" or events[0][0] > windows[0]
               for events in streams):
            raise ValueError("missing stream subscription before first measurement window")
        result["five_minutes"] = latency_windows(a, b, closes, clock_offsets, *windows)
    if relative_timings:
        # Emit no absolute timestamps, endpoint information or ledger identifiers.
        # Map monotonic receipts to the observer's XRPL clock. This estimate
        # explains possible deferrals without subtracting them from delay.
        # Offline callers may only have the original monotonic events.
        if clock_offsets is None:
            clock_offsets = dict.fromkeys(b.values(), time.time() - time.monotonic() - EPOCH)
        elif b:
            offsets = [clock_offsets[t] for t in b.values()]
            result["clock_offset_range_ms"] = round(1000*(max(offsets)-min(offsets)))
        result["close_lead_ms"] = [round(1000*(closes[n] - (t + clock_offsets[t])))
                                   for n, t in b.items()]
        origin = next(iter(b.values()), measures[0][0] if measures else 0)
        if measures:
            baseline = measures[0][1]["history_committed_total"]
            result["history_series"] = [
                [round(1000*(t-origin)), m["history_committed_total"]-baseline,
                 m["bodies_through"]-m["first_retained"]+1
                 if "bodies_through" in m and "first_retained" in m else None]
                for t, m in measures]
            result["availability"] = [
                [round(1000*(a.get("end", ref.get("end"))-origin)),
                 int(bool(a.get("ready") and a.get("age", 31) <= 30))]
                for _, a, ref in pairs if "end" in a or "end" in ref]
        result["relative_ms"] = [
            [round(1000*(t-origin)), round(1000*(a[n]-t)) if n in a else None]
            for n, t in b.items()]
        # Match each delay to its own eligibility boundary before ranking.
        # These rounded diagnostics never enter the qualification gate.
        matched = [(delay, max(0, lead)) for (_, delay), lead in
                   zip(result["relative_ms"], result["close_lead_ms"], strict=True)
                   if delay is not None]
        result["clock_floor_ms"] = stats(floor for _, floor in matched)
        result["after_eligible_ms"] = stats(delay-floor for delay, floor in matched)
    return result


def diagnostics(report):
    # These are per-window observations, never an overall qualification.
    counts = report["counts"]
    healthy = counts["reference_healthy"]
    ready = healthy - counts.get("local_unavailable", 0)
    within = sum(v for k, v in report["lag_counts"].items() if k <= 1)
    stream = report.get("streams", {})
    closes = stream.get("reference_closes", 0)
    missed = stream.get("unmatched_reference", 0)
    issues = []
    if counts["scheduled"] < 3600:
        issues.append("short_window")
    if healthy != counts["scheduled"]:
        issues.append("reference_gaps")
    if counts.get("skew_over_100ms") or counts.get("missing_headers"):
        issues.append("incomplete_pairs")
    if report["missed_metrics"] or not report["history"]:
        issues.append("incomplete_metrics")
    if not closes or not stream.get("delay_s"):
        issues.append("missing_stream_pairs")
    if any(stream.get(side, {}).get(key) for side in ("lite", "reference")
           for key in ("errors", "skipped")):
        issues.append("stream_interruption")
    if missed:
        issues.append("unmatched_reference_events")
    return dict(fresh_pct=round(100*ready/healthy, 4),
                within_one_pct=round(100*within/healthy, 4),
                matched_stream_pct=round(100*(closes-missed)/closes, 4) if closes else None,
                limitations=issues)


def observe(lite, reference, seconds, sockets=(), relative_timings=False, five_minutes=False):
    stop = Event()
    queues = [Queue(maxsize=8192) for _ in sockets]
    clock_offsets = {} if relative_timings or five_minutes else None
    for i, (endpoint, sink) in enumerate(zip(sockets, queues)):
        Thread(target=listen, args=(endpoint, stop, sink, clock_offsets if i == 1 else None),
               daemon=True).start()
    windows = None
    if five_minutes:
        # Collect both sides of the first and last boundary. polls() starts
        # at tick zero, so 316 polls include ten seconds of trailing time.
        windows = (time.monotonic()+5, seconds//300)
        seconds += 16
    try:
        pairs, measures = polls(lite, reference, seconds)
    finally:
        stop.set()
    result = report(pairs, measures)
    expected = len(range(0, seconds, 15)) + int((seconds-1) % 15 != 0)
    result["missed_metrics"] = expected-len(measures)
    if sockets:
        require(not any(q.full() for q in queues))
        events = [[q.get_nowait() for _ in range(q.qsize())] for q in queues]
        result["streams"] = streams_report(events, pairs, relative_timings, measures, clock_offsets, windows)
    result["diagnostics"] = diagnostics(result)
    return result


def polls(lite, reference, seconds):
    a, b = Node(lite, True), Node(reference, False)
    pairs, measures = [], []
    start = time.monotonic()
    wall = time.time()
    with ThreadPoolExecutor(max_workers=2) as pool:
        for tick in range(seconds):
            due = start+tick
            time.sleep(max(0, due-time.monotonic()))
            now = time.monotonic()
            utc = time.time()
            if abs((utc-wall)-(now-start)) > .25:
                raise ValueError("observer clock step")
            if now-due >= .25:
                pairs.append((utc, {}, {}))
                continue
            x, y = pool.submit(a.poll), pool.submit(b.poll)
            pairs.append((utc, x.result(), y.result()))
            if tick % 15 == 0 or tick == seconds-1:
                try:
                    measures.append(request(lite))
                except ERRORS:
                    pass
    return pairs, measures


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--online", required=True, action="store_true")
    p.add_argument("--host", default="127.0.0.1")
    p.add_argument("--lite", type=int, required=True)
    p.add_argument("--reference", type=int, required=True)
    p.add_argument("--seconds", type=int, default=120)
    p.add_argument("--ws", nargs=2, type=int, metavar=("LITE", "REFERENCE"))
    p.add_argument("--relative-timings", action="store_true")
    args = p.parse_args()
    try:
        host = ipaddress.IPv4Address(args.host)
        ports = [args.lite, args.reference, *(args.ws or [])]
        require((host.is_loopback or any(host in ipaddress.ip_network(net)
                for net in ("10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16")))
                and 60 <= args.seconds <= 3600 and len(set(ports)) == len(ports)
                and all(1 <= port <= 65535 for port in ports))
    except ValueError:
        p.error("expected a private IPv4 host, distinct ports and 60–3600 seconds")
    sockets = [(str(host), port) for port in args.ws or []]
    print(json.dumps(observe((str(host), args.lite), (str(host), args.reference),
                             args.seconds, sockets, args.relative_timings), indent=2))


if __name__ == "__main__":
    main()
