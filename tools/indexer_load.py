"""Fixed two-client loopback workload. Never sends requests to public RPC."""
import argparse
from collections import defaultdict
from concurrent.futures import ThreadPoolExecutor
import json
import math
import time

from check_node import call
from ledger_digest import verify
from observer_soak import sample


def requests(port):
    info = call(port, "server_info", {})["info"]
    if info["network_id"] != 0 or info["server_state"] != "tracking":
        raise ValueError("no fresh Mainnet tip")
    low, tip = map(int, info["complete_ledgers"].split("-"))
    candidates = [tip, low, (low+255)//256*256, (tip+low)//2]
    work = [("server_info", {}, None), ("ledger_closed", {}, None)]
    for n in dict.fromkeys(candidates):
        if not low <= n <= tip:
            continue
        params = dict(ledger_index=n, binary=True, transactions=True, expand=True, api_version=2)
        ledger = call(port, "ledger", params)
        verify(ledger, n)
        if ledger["validated"] is not True:
            raise ValueError("unvalidated response")
        work.extend([("ledger", params, ledger["ledger_hash"]),
                     ("ledger_provenance", dict(ledger_index=n), n)])
        rows = ledger["ledger"]["transactions"]
        if rows:
            row = rows[len(rows)//2]
            shared = dict(api_version=2, binary=True)
            work.extend([("tx", dict(shared, transaction=row["hash"]), row),
                         ("tx", dict(shared, ctid=row["ctid"]), row),
                         ("transaction_entry", dict(shared, tx_hash=row["hash"], ledger_index=n), row)])
    return work


def check(result, name, params, expected):
    if name == "server_info":
        ok = result["info"]["server_state"] == "tracking"
    elif name == "ledger_closed":
        ok = result["ledger_index"] > 0
    elif name == "ledger_provenance":
        ok = (result["ledger_index"] == expected <= result["supporting_sequence"] and
              result["direct_quorum"] is (result["supporting_sequence"] == expected))
    elif name == "ledger":
        verify(result, params["ledger_index"])
        ok = result["validated"] is True and result["ledger_hash"] == expected
    else:
        ok = result["validated"] is True and all(result[k] == expected[k]
                                                   for k in ("hash", "tx_blob", "meta_blob"))
    if not ok:
        raise ValueError("inconsistent read")


def workload(port, seconds):
    if not 1 <= port <= 65535 or not 1 <= seconds <= 3600:
        raise ValueError("invalid workload bounds")
    work = requests(port)
    before = sample(port)
    start = time.monotonic()

    def client(i):
        for tick in range(seconds):
            due = start+tick+i/2
            time.sleep(max(0, due-time.monotonic()))
            name, params, expected = work[(2*tick+i) % len(work)]
            now = time.monotonic()
            if now-due > 0.5:
                yield name, None, 0
                continue
            try:
                result = call(port, name, params)
                elapsed = (time.monotonic()-now)*1000
            except (OSError, ValueError):
                yield name, None, 0
                continue
            check(result, name, params, expected)
            yield name, elapsed, len(json.dumps(result, separators=(",", ":")).encode())

    stats = defaultdict(list)
    errors = defaultdict(int)
    size = defaultdict(int)
    with ThreadPoolExecutor(max_workers=2) as pool:
        for rows in pool.map(lambda i: list(client(i)), [0, 1]):
            for name, elapsed, length in rows:
                if elapsed is None:
                    errors[name] += 1
                else:
                    stats[name].append(elapsed)
                    size[name] += length
    after = sample(port)
    report = {}
    for name, samples in stats.items():
        samples.sort()
        report[name] = dict(count=len(samples), json_bytes=size[name], **{
            f"p{p}_ms": round(samples[math.ceil(len(samples)*p/100)-1], 2)
            for p in (50, 95, 99)})
    def counters(m):
        return {k: v for k, v in m.items() if k.startswith((
            "xrplite_direct_locks_", "xrplite_direct_commit_", "xrplite_process_",
            "xrplite_live_committed_", "xrplite_history_committed_", "xrplite_first_retained",
            "xrplite_bodies_through", "xrplite_ready", "xrplite_optional_history_enabled"))}
    return dict(seconds=seconds, clients=2, scheduled=seconds*2, methods=report, errors=dict(errors),
                before=counters(before), after=counters(after))


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--port", type=int, default=5005)
    p.add_argument("--seconds", type=int, default=60)
    p.add_argument("--online", action="store_true", required=True)
    args = p.parse_args()
    report = workload(args.port, args.seconds)
    print(json.dumps(report))
    if report["errors"]:
        raise SystemExit("failed requests or missed slots")
