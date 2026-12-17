"""Observe an existing loopback node alongside the public Mainnet ledger stream."""
import argparse
from contextlib import closing
import json
import threading
import time

from check_node import call
from ledger_stream import decode, message, messages
from observer_soak import sample


def reference(stop, emit):
    delay = 5
    while not stop.is_set():
        try:
            with closing(messages()) as stream:
                if message(decode(next(stream)))[0] != b"A":
                    raise ValueError("subscription failed")
                for raw in stream:
                    if stop.is_set():
                        return
                    obj = decode(raw)
                    if message(obj)[0] != b"C" or type(obj["ledger_time"]) is not int:
                        raise ValueError("invalid close")
                    emit("ref", seq=obj["ledger_index"], hash=obj["ledger_hash"].upper(),
                         close=obj["ledger_time"])
                    delay = 5
        except (OSError, ValueError, KeyError, StopIteration) as exc:
            emit("ref_error", reason=type(exc).__name__)
            stop.wait(delay)
            delay = min(60, delay*2)


def run(port, seconds):
    import websockets
    if websockets.__version__ != "17.4":
        raise ValueError("use the reviewed websockets 17.4 environment")
    start = time.monotonic()
    stop = threading.Event()
    lock = threading.Lock()

    seen = set()

    def emit(kind, **values):
        with lock:
            if stop.is_set():
                return
            seen.add(kind)
            print(json.dumps(dict(kind=kind, at=round(time.monotonic()-start, 3),
                                  utc=time.time(), **values)), flush=True)

    thread = threading.Thread(target=reference, args=(stop, emit), daemon=True)
    thread.start()
    seq = close = digest = None
    try:
        for i in range(seconds):
            deadline = start+i
            time.sleep(max(0, deadline-time.monotonic()))
            if time.monotonic()-deadline >= 1:
                emit("miss", reason="late")
                continue
            try:
                m = sample(port)
                info = call(port, "server_info", {})["info"]
                if info["network_id"] != 0 or not info["build_version"].startswith("XRPLite/"):
                    raise SystemExit("expected XRPLite on Mainnet")
                fresh = info.get("validated_ledger", {})
                coverage = info["complete_ledgers"]
                n = int(coverage.split("-")[-1]) if coverage != "empty" else None
                if n and n != seq:
                    header = call(port, "ledger", {"ledger_index": n})["ledger"]
                    if int(header["ledger_index"]) != n:
                        raise SystemExit("wrong header")
                    close, digest, seq = header["close_time"], header["ledger_hash"], n
                if fresh and (fresh["seq"] != n or fresh["hash"] != digest):
                    raise SystemExit("inconsistent local tip")
                emit("local", state=info["server_state"], seq=n, hash=digest if n else None,
                     close=close if n else None, age=fresh.get("age"),
                     peers=m["xrplite_recent_peers"],
                     sessions=m.get("xrplite_peer_sessions"),
                     received=m.get("xrplite_overlay_received_bytes_total"),
                     sent=m.get("xrplite_overlay_sent_bytes_total"),
                     requests=m.get("xrplite_ledger_requests_total"),
                     subnets=m["xrplite_peer_subnets"], join=m["xrplite_join_pending"],
                     failures=m["xrplite_peer_failures_total"], filled=m["xrplite_backfilled_total"],
                     quarantine=m["xrplite_observer_quarantined"], repair=m["xrplite_pending_repairs"])
            except (OSError, ValueError, KeyError) as exc:
                emit("miss", reason=type(exc).__name__)
    finally:
        with lock:
            stop.set()
    if not {"ref", "local"}.issubset(seen):
        raise SystemExit("missing local or reference samples, check metrics and connectivity")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--online", required=True, action="store_true")
    parser.add_argument("--seconds", type=int, default=360)
    parser.add_argument("--port", type=int, default=5005)
    args = parser.parse_args()
    if not 1 <= args.port <= 65535 or not 60 <= args.seconds <= 3600:
        parser.error("invalid port or duration")
    run(args.port, args.seconds)
