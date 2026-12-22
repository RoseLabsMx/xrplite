"""Bounded autonomous Mainnet trial in a disposable private directory."""
import argparse
import http.client
import json
import os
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
        body = response.read(14337)
        if len(body) > 14336 or not body.endswith(b"\n"):
            raise ValueError("oversize or truncated scrape")
        gauges = {}
        for line in body.decode("ascii").splitlines():
            name, value = line.split()
            if name in gauges or not value.isdecimal():
                raise ValueError("invalid metric")
            gauges[name] = int(value)
        return gauges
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


def conversion(binary, legacy, config, guard, *, upgrade):
    """Use the actual previous reader on a stopped disposable store."""
    def inspect(reader, *, reject=False):
        result = subprocess.run([reader, "verify-store", str(config)], check=False,
                                capture_output=True, timeout=90)
        if reject:
            if result.returncode != 1 or result.stdout:
                raise RuntimeError("legacy reader did not reject v1")
            return None
        result.check_returncode()
        return json.loads(result.stdout)

    head = guard.read_bytes()
    before = inspect(binary)
    if upgrade:
        inspect(legacy)
    op = "migrate-bodies" if upgrade else "rollback-bodies"
    subprocess.run([binary, op, str(config)], check=True, timeout=180)
    after = inspect(binary)
    if guard.read_bytes() != head or after["body_store_version"] != int(upgrade):
        raise RuntimeError("guard changed or wrong store version")
    if after["raw_segments" if upgrade else "versioned_segments"]:
        raise RuntimeError("incomplete conversion")
    keys = ("retained_bodies", "retained_body_bytes", "pending_join",
            "journal_logical_bytes", "journal_guarded_bytes")
    old = inspect(legacy, reject=upgrade)
    for key in keys:
        if before[key] != after[key] or (old and old[key] != after[key]):
            raise RuntimeError("conversion changed guarded state")
    print(dict(conversion=op, retained=after["retained_bodies"],
               raw_bytes=after["retained_body_bytes"],
               stored_bytes=after["stored_segment_bytes"]), flush=True)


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
    load = monitor = None
    for stage in range(2 if args.restart else 1):
        start = time.monotonic()
        end = start + args.seconds / (2 if args.restart else 1)
        previous = tip
        fresh = set()
        log = work / f"node-{stage}.log"
        with log.open("xb") as sink:
            binary = args.legacy_binary if stage == 0 and args.legacy_binary else args.binary
            proc = subprocess.Popen([binary, "run", str(config)], stderr=sink)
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
                        if not fresh and binary == args.binary:
                            subprocess.run([binary, "health", "--config", config, "--ready"],
                                           timeout=6, check=True)
                        if args.load and load is None and binary == args.binary:
                            load = subprocess.Popen([sys.executable, "-B", "tools/indexer_load.py",
                                "--online", "--port", str(port), "--seconds", "30"])
                            monitor_sink = (work/"monitor.jsonl").open("w+")
                            monitor = subprocess.Popen([sys.executable, "-B", "tools/monitor_node.py",
                                "--port", str(port), "--seconds", "35", "--profile", "release"],
                                stdout=monitor_sink, text=True)
                        fresh.add(seq)
                    size = sum(f.stat().st_size for f in work.glob("db/ledger-*.bin"))
                    journal = work / "db/observations.v1"
                    evidence = (journal if journal.exists() else work / "db/observations").stat().st_size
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
                for child in (load, monitor):
                    if child and child.poll() is None:
                        child.terminate()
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
        if args.legacy_binary:
            conversion(args.binary, args.legacy_binary, config, guard, upgrade=(stage == 0))
    if args.load:
        from qualification_report import diagnostics
        if not load or load.wait(timeout=10) or monitor.wait(timeout=10):
            raise RuntimeError("incomplete load trial")
        with monitor_sink:
            monitor_sink.seek(0)
            print(json.dumps(diagnostics(monitor_sink)), flush=True)
    if args.restore:
        dest = work / "restored.cfg"
        dest.write_text(config.read_text().replace("\ndb\n", "\nrestored\n"))
        archive = work / "backup"
        def offline(*parts):
            return json.loads(subprocess.check_output([args.binary, *parts], timeout=180))
        snap = offline("backup", "--config", config, archive)
        result = offline("restore", "--config", dest, archive, "--trusted-guard", guard.parent)
        before = offline("verify-store", "--config", config)
        after = offline("verify-store", "--config", dest)
        if (snap["through"] != result["through"] or result["through"] < tip or
                any(before[k] != after[k] for k in before if not k.endswith("_free_bytes")) or
                guard.read_bytes() != (work/"restored/guard/head").read_bytes() or
                key.read_bytes() == (work/"restored/identity/overlay.key").read_bytes()):
            raise RuntimeError("inconsistent restore")
        print(dict(backup=snap, restore=result), flush=True)
    if args.body_cost:
        # The node has exited. Read the guarded input offline and write only
        # to fresh disposable benchmark stores. Never export body contents.
        subprocess.run([
            "cargo", "test", "--offline", "--locked", "--release", "--bin", "xrplite",
            "body_storage_cost", "--", "--ignored", "--nocapture", "--test-threads=1",
        ], check=True, env=dict(os.environ, XRPLITE_COST_STORE=str(work / "db")))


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
    parser.add_argument("--legacy-binary", metavar="PATH",
                        help="start on the previous binary, migrate, restart on v1 and roll back")
    parser.add_argument("--load", action="store_true", help="30-second two-client workload after readiness")
    parser.add_argument("--restore", action="store_true", help="verify an isolated stopped copy")
    parser.add_argument("--body-cost", action="store_true",
                        help="compare body codecs offline on the stopped disposable trial")
    args = parser.parse_args()
    if args.legacy_binary and not args.restart:
        parser.error("--legacy-binary requires --restart")
    if (args.abrupt or args.compact) and not args.restart:
        parser.error("--abrupt and --compact require --restart")
    if not (4 <= args.peers <= 50 and (120 if args.restart else 60) <= args.seconds <= 3600):
        parser.error("use 4–50 peers and 60–3600 seconds, minimum 120 with restart")
    with tempfile.TemporaryDirectory(prefix="xrplite-trial-") as root:
        run(args, Path(root).resolve())
