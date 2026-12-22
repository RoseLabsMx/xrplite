"""Run an isolated loopback XRPLite against an authorized read-only reference."""
import argparse
from collections import Counter, deque
from contextlib import closing
import ipaddress
import json
from pathlib import Path
import re
import signal
import socket
import subprocess
import tempfile
from threading import Thread
import time

from paired_tip import ERRORS, EXPERIMENT_FLAGS, observe, request
from ledger_stream import check_websockets

LOCAL = "127.0.0.1"

TIMEOUT = re.compile(
    rb" InboundLedger:WRN Acquisition delayed while "
    rb"(connecting|fetching headers|checking parent proofs|fetching transactions|committing verified data)"
    rb" \(peer timeout\)\. Ledger ")


def read_timeouts(stream, events):
    """Discard log text. Keep only local receipt time and a known phase."""
    with stream:
        for line in stream:
            if match := TIMEOUT.search(line):
                events.append((time.monotonic(), match[1].decode("ascii")))


def assessment(report, history=False):
    """Only apply this to a checked output of observe, after identity validation."""
    issues = set(report["diagnostics"]["limitations"])
    issues.discard("unmatched_reference_events")  # Apply the explicit 99.9% gate below.
    counts = report["counts"]
    scheduled = counts["scheduled"]
    ties = sum(v for k, v in report["lag_counts"].items() if int(k) == 0)
    near = sum(v for k, v in report["lag_counts"].items() if int(k) <= 1)
    if scheduled != 3600:
        issues.add("short_window")
    if ties * 100 < scheduled * 95:
        issues.add("same_tip")
    if near * 1000 < scheduled * 999:
        issues.add("within_one")
    if (counts["reference_healthy"] - counts.get("local_unavailable", 0)) * 1000 < 999 * scheduled:
        issues.add("availability")
    stream = report.get("streams", {})
    closes = stream.get("reference_closes", 0)
    delay = stream.get("delay_s") or {}
    if (not closes or 1000 * stream.get("unmatched_reference", closes) > closes
            or delay.get("n", 0) != closes - stream.get("unmatched_reference", 0)):
        issues.add("coverage")
    if any(stream.get(side, {}).get("snapshots") != 1 for side in ("lite", "reference")):
        issues.add("subscription")
    for name, threshold in (("median", .2), ("p95", .75), ("p99", 2)):
        if delay.get(name, float("inf")) > threshold:
            issues.add("delay_" + name)
    metrics = report.get("history") or {}
    if metrics.get("optional_history_enabled") != int(history):
        issues.add("history_mode")
    if metrics.get("early_header_enabled") != 0:
        issues.add("early_header_mode")
    if any(metrics.get(key) for key in EXPERIMENT_FLAGS if key != "early_header_enabled"):
        issues.add("experimental_mode")
    if not metrics.get("final_direct_window", {}).get("direct_samples"):
        issues.add("missing_direct_sample")
    delta = metrics.get("delta", {})
    if (delta.get("history_committed_total", 0) > 0) != history:
        issues.add("history_activity")
    if delta.get("live_committed_total", 0) < 1:
        issues.add("no_live_progress")
    if delta.get("cgroup_oom_kill_total", 0):
        issues.add("memory_pressure")
    return dict(passed=not issues, issues=sorted(issues),
                same_tip_pct=round(100*ties/scheduled, 4))


EXPERIMENTS = {
    "wait": ("direct_wait", "deep_live", "idle_proofs", "early_header", "early_body"),
    "depth": ("deep_live", "idle_proofs", "early_header", "early_body"),
    "votes": ("observer_batches", "idle_proofs", "early_header", "early_body"),
    "proofs": ("idle_proofs",),
    "proofs-header": ("idle_proofs", "early_header"),
    "proofs-body": ("idle_proofs", "early_header", "early_body"),
    "header": ("early_header",),
    "body": ("early_header", "early_body"),
    "cache": ("early_header", "early_body", "preclose_cache"),
}


def experimental_config(text, experiment, seconds, history):
    if experiment is None:
        return text
    if seconds != 180 or history:
        raise ValueError("experiments require a 180-second live-only window")
    if "low_latency=" in text:
        if text.splitlines().count("low_latency=false") != 1 or text.count("low_latency=") != 1:
            raise ValueError("missing or ambiguous low_latency setting")
        # The full experiment exercises the public switch. Generate individual
        # settings only for developer comparisons with earlier experiments.
        settings = "low_latency=true" if experiment == "wait" else "\n".join(
            key + "=true" for key in EXPERIMENTS[experiment])
        return text.replace("low_latency=false", settings)
    for key in EXPERIMENTS[experiment]:
        if text.count(key + "=false") != 1:
            raise ValueError("missing or ambiguous experiment setting")
        text = text.replace(key + "=false", key + "=true")
    return text


def latency_profile(text, peers_max):
    if text.splitlines().count("/var/lib/xrplite/mainnet") != 1:
        raise ValueError("unexpected server database path")
    setting = "[peers_max]\n20\n"
    if text.count(setting) != 1 or type(peers_max) is not int or not 2 <= peers_max <= 50:
        raise ValueError("expected server sample and peer limit between 2 and 50")
    return (text.replace("/var/lib/xrplite/mainnet", "db")
            .replace(setting, f"[peers_max]\n{peers_max}\n")
            .replace("low_latency=false", "low_latency=true"))


def trial(reference, ws, seconds, history=False, relative_timings=False, experiment=None,
          low_latency=False, peers_max=None):
    if low_latency and (experiment or seconds not in (300, 900)):
        raise ValueError("low latency diagnostics require 300 or 900 seconds without experiments")
    if peers_max is not None and not low_latency:
        raise ValueError("peer limit override requires low latency diagnostics")
    check_websockets()
    with tempfile.TemporaryDirectory(prefix="xrplite-tip-") as temp:
        config = Path(temp) / "local.cfg"
        sample = "deploy/xrplite.cfg" if low_latency else "deploy/local.cfg"
        text = Path(sample).read_text().replace("ip=0.0.0.0", "ip=" + LOCAL)
        with closing(socket.socket()) as a, closing(socket.socket()) as b:
            a.bind((LOCAL, 0))
            b.bind((LOCAL, 0))
            lite, stream = a.getsockname(), b.getsockname()
            text = text.replace("port=5005", f"port={lite[1]}").replace("port=6006", f"port={stream[1]}")
        if not history:
            text = text.replace("optional_history=true", "optional_history=false")
        if text.count("ip=" + LOCAL) != 2 or text.splitlines().count("low_latency=false") != 1:
            raise ValueError("unexpected sample configuration")
        if low_latency:
            peers_max = 20 if peers_max is None else peers_max
            text = latency_profile(text, peers_max)
        config.write_text(experimental_config(text, experiment, seconds, history))
        trace = low_latency or (relative_timings and seconds == 180)
        events = deque(maxlen=512)
        proc = subprocess.Popen(["target/release/xrplite", "run", str(config)],
                                stdout=subprocess.DEVNULL,
                                stderr=subprocess.PIPE if trace else subprocess.DEVNULL)
        try:
            if trace:
                reader = Thread(target=read_timeouts, args=(proc.stderr, events), daemon=True)
                reader.start()
            state = "startup"
            for _ in range(90):
                time.sleep(2)
                if proc.poll() is not None:
                    raise RuntimeError("local node exited during warmup")
                try:
                    info = request(lite, "server_info")[1]["info"]
                    state = info["server_state"]
                    if state == "tracking" and info["validated_ledger"]["age"] <= 10:
                        break
                except ERRORS:
                    pass
            else:
                raise RuntimeError("local warmup incomplete, last state " + state)
            start = time.monotonic()
            result = observe(lite, reference, seconds, (stream, ws), relative_timings, low_latency)
            end = time.monotonic()
            result["qualification"] = assessment(result, history)
            if low_latency:
                result["peers_max"] = peers_max
        finally:
            if proc.poll() is None:
                proc.send_signal(signal.SIGINT)
                try:
                    proc.wait(timeout=120)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait()
                    raise
            if proc.returncode:
                raise RuntimeError("disposable node did not shut down cleanly")
        if trace:
            reader.join()
            if len(events) == events.maxlen:
                raise RuntimeError("timeout diagnostics overflow")
            result["timeout_phases"] = dict(Counter(phase for at, phase in events if start <= at < end))
            result["warmup_timeouts"] = sum(at < start for at, _ in events)
        return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--online", action="store_true", required=True)
    parser.add_argument("--reference-host", required=True, type=ipaddress.IPv4Address)
    parser.add_argument("--reference", type=int, required=True)
    parser.add_argument("--reference-ws", type=int, required=True)
    parser.add_argument("--seconds", type=int, choices=(60, 180, 300, 600, 900, 3600), default=600)
    parser.add_argument("--low-latency", action="store_true", help="One or three five-minute server profile diagnostics")
    parser.add_argument("--peers-max", type=int, help="Override the outbound limit for low latency diagnostics")
    parser.add_argument("--experiment", choices=EXPERIMENTS, help="Cumulative 180s live-only experiment")
    parser.add_argument("--history", action="store_true", help="Enable optional backfill on the disposable node")
    parser.add_argument("--relative-timings", action="store_true")
    args = parser.parse_args()
    if args.peers_max is not None and (not args.low_latency or not 2 <= args.peers_max <= 50):
        parser.error("--peers-max requires --low-latency and a limit between 2 and 50")
    if args.low_latency != (args.seconds in (300, 900)):
        parser.error("use --low-latency together with --seconds 300 or 900")
    if args.experiment and (args.seconds != 180 or args.history):
        parser.error("experiments require --seconds 180 without --history")
    host = str(args.reference_host)
    if not (args.reference_host.is_loopback or any(args.reference_host in ipaddress.ip_network(net)
            for net in ("10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16"))) or not (
            0 < args.reference <= 65535 and 0 < args.reference_ws <= 65535 and args.reference != args.reference_ws):
        parser.error("expected authorized private or loopback host with distinct ports")
    result = trial((host, args.reference), (host, args.reference_ws), args.seconds, args.history,
                   args.relative_timings, args.experiment, args.low_latency, args.peers_max)
    print(json.dumps(result))
