"""Bounded, read-only paired Mainnet observations. Output only aggregate statistics."""
import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
import http.client
import ipaddress
import json
import re
import time

from ledger_stream import decode, require
from tip_report import EPOCH, stats

COUNTERS = ("history_committed_total", "history_failed_batches_total",
            "history_live_wait_ms_total", "history_backoff_ms_total",
            "history_peer_success_total", "history_peer_failure_total",
            "live_committed_total", "join_committed_total", "repair_committed_total",
            "overlay_received_bytes_total", "overlay_sent_bytes_total")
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
            if key in COUNTERS:
                require(key not in gauges and value.isdecimal())
                gauges[key] = int(value)
        require(len(gauges) == len(COUNTERS))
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
    for (_, prev), (_, cur) in zip(samples, samples[1:]):
        if any(cur[k] < prev[k] for k in COUNTERS):
            raise ValueError("acquisition counters reset")
    (start, first), (end, last) = samples[0], samples[-1]
    require(end > start)
    delta = {k: last[k]-first[k] for k in COUNTERS}
    return dict(seconds=round(end-start, 3), samples=len(samples), delta=delta,
                durable_per_s=round(delta["history_committed_total"]/(end-start), 3))


def report(pairs, measures=(), max_age=30):
    first = [{}, {}]
    seen, closes = {}, {}
    counts = Counter()
    rtts, ages, reported = ([], []), ([], []), ([], [])
    lag, offsets, skew = [], [], []
    outage = longest = 0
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
            outage = 0
            continue
        counts["reference_healthy"] += 1
        if not ok[0]:
            counts["local_unavailable"] += 1
            outage += 1
            longest = max(longest, outage)
            continue
        outage = 0
        gap = max(abs(a[k]-b[k]) for k in ("start", "end"))
        skew.append(gap*1000)
        if gap > .1:
            counts["skew_over_100ms"] += 1
            continue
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
    return dict(counts=dict(counts), max_unavailable_polls=longest,
                paired=len(lag), skew_ms=stats(skew), lag_counts=dict(sorted(Counter(lag).items())),
                first_polled_delay_s=stats(delays), skipped_reference_sequences=sum(
                    n-m-1 for m, n in zip(first[1], list(first[1])[1:])),
                unmatched_reference=sum(n > lo and n not in first[0] for n in first[1]),
                paired_age_difference_s=stats(offsets), history=history(measures),
                **{name: dict(rtt_ms=stats(rtts[i]), reported_age_s=stats(reported[i]),
                              common_clock_age_s=stats(ages[i]))
                   for i, name in enumerate(("lite", "reference"))})


def observe(lite, reference, seconds):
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
    return report(pairs, measures)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--online", required=True, action="store_true")
    p.add_argument("--host", default="127.0.0.1")
    p.add_argument("--lite", type=int, required=True)
    p.add_argument("--reference", type=int, required=True)
    p.add_argument("--seconds", type=int, default=120)
    args = p.parse_args()
    try:
        host = ipaddress.IPv4Address(args.host)
        require((host.is_loopback or any(host in ipaddress.ip_network(net)
                for net in ("10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16")))
                and 60 <= args.seconds <= 3600 and args.lite != args.reference
                and all(1 <= port <= 65535 for port in (args.lite, args.reference)))
    except ValueError:
        p.error("expected a private IPv4 host, two distinct ports and 60–3600 seconds")
    print(json.dumps(observe((str(host), args.lite), (str(host), args.reference),
                             args.seconds), indent=2))


if __name__ == "__main__":
    main()
