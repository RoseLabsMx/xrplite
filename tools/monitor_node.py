"""Sample an existing loopback node on a fixed schedule. No public RPC."""
import argparse
import http.client
import json
import platform
import re
import time

from check_node import call
from observer_soak import sample
from qualification_report import validate_progress


class SamplingSkew(ValueError):
    def __init__(self, first, last):
        super().__init__("unresolved sampling skew")
        self.observations = [first, last]


def record(port, through, visible=0):
    first = None
    for _ in range(2):
        metrics = sample(port)
        n = metrics["xrplite_bodies_through"]
        if n < through or metrics["xrplite_observer_quarantined"]:
            raise ValueError("regressed or quarantined")
        info = call(port, "server_info", {})["info"]
        fresh = info.get("validated_ledger", {})
        deferred = info.get("deferred_ledgers", 0)
        if (info["network_id"] != 0 or type(deferred) is not int or
                ("deferred_ledgers" in info and deferred <= 0)):
            raise ValueError("invalid network or deferral")
        if bool(fresh) != (info["server_state"] == "tracking"):
            raise ValueError("inconsistent readiness")
        if fresh and (deferred > 1 or fresh["seq"] < visible):
            raise ValueError("invalid tracking transition")
        if fresh and (n != fresh["seq"] + deferred or not metrics.get("xrplite_ready", 1)):
            point = dict(through=n, visible=fresh["seq"], deferred=deferred,
                         utc=int(time.time()), ready=metrics.get("xrplite_ready"))
            if first:
                raise SamplingSkew(first, point)
            first = point
            through = n
            visible = max(visible, fresh["seq"])
            continue
        row = dict(schema=2, utc=int(time.time()), through=n, state=info["server_state"],
                   coverage=info["complete_ledgers"], fresh=fresh, metrics=metrics,
                   deferred=deferred, first=first, build=info.get("build_version"))
        if fresh:
            row["support"] = call(port, "ledger_provenance", {"ledger_index": fresh["seq"]})
            validate_progress(row, through, visible)
        return row


def observe(args):
    start = time.monotonic()
    through = visible = missed = observed = 0
    slots = (args.seconds+29)//30
    for slot in range(slots):
        due = start + 30*slot
        time.sleep(max(0, due-time.monotonic()))
        try:
            if time.monotonic() - due > 5:
                raise TimeoutError
            row = record(args.port, through, visible)
            through = row["through"]
            visible = row["fresh"].get("seq", visible)
            observed += 1
            missed += int(not row["fresh"])
        except (OSError, http.client.HTTPException, ValueError, KeyError, TypeError) as exc:
            missed += 1
            row = dict(schema=2, utc=int(time.time()), error=type(exc).__name__)
            if isinstance(exc, SamplingSkew):
                row["skew"] = exc.observations
        row.update(slot=slot, elapsed=time.monotonic()-start)
        print(json.dumps(row, separators=(",", ":"), sort_keys=True), flush=True)
    time.sleep(max(0, start+args.seconds-time.monotonic()))
    print(json.dumps(dict(schema=2, elapsed=time.monotonic()-start, samples=observed,
                          unavailable=missed, through=through, visible=visible, slots=slots,
                          seconds=args.seconds, period=30, revision=args.revision,
                          profile=args.profile, platform=platform.system()+"-"+platform.machine())),
          flush=True)
    if missed or not observed:
        raise SystemExit("review missing or stale samples")


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--port", type=int, default=5005)
    p.add_argument("--seconds", required=True, type=int)
    p.add_argument("--revision", default="unknown", help="node commit, 40 hex digits")
    p.add_argument("--profile", choices=["release", "debug", "unknown"], default="unknown")
    args = p.parse_args()
    if not 1 <= args.port <= 65535 or not 1 <= args.seconds <= 31 * 86400:
        p.error("invalid port or duration")
    if not re.fullmatch("unknown|[a-f0-9]{40}", args.revision):
        p.error("invalid node revision")
    observe(args)
