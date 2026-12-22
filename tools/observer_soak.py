"""Bounded autonomous Mainnet trial in a disposable private directory."""
import argparse
import http.client
import json
from pathlib import Path
import resource
import signal
import socket
import subprocess
import sys
import tempfile
import time

from check_node import call, compare


def sample(port):
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
    try:
        connection.request("GET", "/metrics")
        response = connection.getresponse()
        if response.status != 200:
            raise ValueError("scrape failed")
        body = response.read(12289)
        if len(body) > 12288 or not body.endswith(b"\n"):
            raise ValueError("oversize or truncated scrape")
        return {k: int(v) for k, v in
                (line.split() for line in body.decode().splitlines())}
    finally:
        connection.close()


def compact(binary, config, guard):
    def inspect():
        result = subprocess.run([binary, "verify-store", str(config)], check=True,
                                stdout=subprocess.PIPE, timeout=90)
        return json.loads(result.stdout)

    head = guard.read_bytes()
    before = inspect()
    subprocess.run([binary, "compact", str(config)], check=True, timeout=90)
    after = inspect()
    if guard.read_bytes() != head:
        raise RuntimeError("maintenance changed guard")
    for key in ("retained_bodies", "retained_body_bytes", "pending_join", "journal_logical_bytes"):
        if before[key] != after[key]:
            raise RuntimeError("maintenance changed guarded state")
    if after["journal_guarded_bytes"] > before["journal_guarded_bytes"]:
        raise RuntimeError("journal expanded")
    if any(after[key] for key in ("journal_tail_bytes", "packing_bytes",
                                  "segment_tail_bytes", "retired_segment_bytes")):
        raise RuntimeError("incomplete cleanup")


def run(args, work):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    config = work / "node.cfg"
    config.write_text(f"""[network_id]
main
[database_path]
db
[ips]
r.ripple.com:51235
[peers_max]
{args.peers}
[node]
log=info
report_seconds=5
prometheus=true
[server]
port_metrics
[port_metrics]
ip=127.0.0.1
port={port}
protocol=http
""")
    key = work / 'db/identity/overlay.key'
    guard = work / 'db/guard/head'
    tip = 0
    begin = time.monotonic()
    last_compare = -100
    for stage in range(2 if args.restart else 1):
        start = time.monotonic()
        end = start + args.seconds / (2 if args.restart else 1)
        previous = tip
        fresh = set()
        log = work / f"node-{stage}.log"
        with log.open("xb") as sink:
            proc = subprocess.Popen([args.binary, "run", str(config)], stderr=sink)
            try:
                while time.monotonic() < end:
                    time.sleep(min(5, max(0, end - time.monotonic())))
                    if proc.poll() is not None:
                        raise RuntimeError("node exited early")
                    try:
                        metrics = sample(port)
                    except ConnectionRefusedError:
                        if time.monotonic() - start < 30:
                            continue
                        raise
                    if metrics["xrplite_observer_quarantined"] or metrics["xrplite_pending_repairs"]:
                        raise ValueError("unhealthy store")
                    if metrics["xrplite_bodies_through"] < tip:
                        raise ValueError("coverage regression")
                    tip = metrics["xrplite_bodies_through"]
                    info = call(port, "server_info", {})["info"]
                    seq = info.get("validated_ledger", {}).get("seq")
                    if seq:
                        fresh.add(seq)
                    size = sum(f.stat().st_size for f in work.glob("db/ledger-*.bin"))
                    evidence = (work / "db/observations").stat().st_size
                    if size + evidence + log.stat().st_size > 16 << 30:
                        raise ValueError("trial budget exceeded")
                    print(dict(stage=stage, elapsed=round(time.monotonic()-begin),
                               state=info["server_state"], coverage=info["complete_ledgers"],
                               tip=seq, segments=size, journal=evidence,
                               peer_hints=info.get("peer_hints", {}),
                               low_status=metrics.get("xrplite_below_fingerprint_status_total"),
                               low_validation=metrics.get("xrplite_below_fingerprint_validation_total"),
                               low_resolved=metrics.get(
                                   "xrplite_below_fingerprint_resolved_validation_total")),
                          flush=True)
                    if args.compare and seq and time.monotonic()-last_compare >= 45:
                        proof = call(port, "ledger_provenance", {"ledger_index": seq})
                        if proof["supporting_sequence"] < seq:
                            raise ValueError("invalid support")
                        compare(port, seq)
                        last_compare = time.monotonic()
            finally:
                stop = time.monotonic()
                abrupt=args.abrupt and stage==0
                if proc.poll() is None:
                    proc.send_signal(signal.SIGKILL if abrupt else signal.SIGINT)
                try:
                    proc.wait(timeout=90)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait()
                    raise
                usage = resource.getrusage(resource.RUSAGE_CHILDREN)
                peak = usage.ru_maxrss * (1 if sys.platform == "darwin" else 1024)
                print(dict(exit=proc.returncode, shutdown=round(time.monotonic()-stop, 2),
                           user=usage.ru_utime, system=usage.ru_stime, peak_rss_bytes=peak,
                           fresh_samples=len(fresh)), flush=True)
        with log.open() as source:
            counts = dict.fromkeys(("Network", "Backfill", "Resources"), 0)
            latest = {}
            for line in source:
                for topic in counts:
                    if f" {topic}:NFO " in line:
                        counts[topic] += 1
                        latest[topic] = line.strip()
            if min(counts.values()) < 2:
                raise RuntimeError("missing periodic reports")
            for topic in counts:
                print(latest[topic], flush=True)
        if stage == 0:
            identity = key.stat()
        elif (identity.st_ino, identity.st_dev) != (key.stat().st_ino, key.stat().st_dev):
            raise RuntimeError("overlay identity replaced on restart")
        if stage == 0 and args.compact:
            compact(args.binary, config, guard)
        if proc.returncode != (-signal.SIGKILL if abrupt else 0) or len(fresh) < 2 or tip <= previous:
            raise RuntimeError("insufficient fresh progress or shutdown failure")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--online", action="store_true", required=True)
    parser.add_argument("--binary", default="target/release/xrplite")
    parser.add_argument("--seconds", type=int, default=180)
    parser.add_argument("--peers", type=int, default=5)
    parser.add_argument("--restart", action="store_true")
    parser.add_argument("--compare", action="store_true")
    parser.add_argument("--abrupt",action="store_true",help="kill the disposable child before restart")
    parser.add_argument("--compact", action="store_true", help="repack evidence between runs")
    args = parser.parse_args()
    if (args.abrupt or args.compact) and not args.restart:
        parser.error("--abrupt and --compact require --restart")
    if not (4 <= args.peers <= 50 and (120 if args.restart else 60) <= args.seconds <= 3600):
        parser.error("use 4–50 peers and 60–3600 seconds, minimum 120 with restart")
    with tempfile.TemporaryDirectory(prefix="xrplite-trial-") as root:
        run(args, Path(root))
