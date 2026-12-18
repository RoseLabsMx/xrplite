"""Summarize a continuous tracking interval from monitor_node.py, offline."""
import argparse
import json
from statistics import median

from history_cost import COST_KEYS, breakdown
from check_node import unique
from qualification_report import lines, samples


def report(source):
    # Apply the same continuity, clock, availability and quarantine checks as
    # long-term qualification. A short diagnostic has no duration requirement.
    summary = samples(source, required=0)
    if not 2 <= summary["samples"] <= 90000:
        raise ValueError("need 2 to 90000 tracking samples")
    source.seek(0)
    ages = []
    first = last = None
    peak_rss = peak_cpu = free = None
    keys = ("history_committed_total", "history_failed_batches_total",
            "history_peer_success_total", "history_peer_failure_total",
            "history_live_wait_ms_total", "history_backoff_ms_total",
            "history_batch_ms_total", "history_batches_total",
            "history_recoveries_total", "history_recoveries_ge_15s_total",
            "history_recoveries_ge_60s_total", "history_reused_total", "live_committed_total",
            "overlay_received_bytes_total", "overlay_sent_bytes_total")
    io_keys = ("process_read_bytes_total", "process_write_bytes_total")
    for line in lines(source):
        row = json.loads(line, object_pairs_hook=unique)
        if "samples" in row:
            break
        m = {k.removeprefix("xrplite_"): v for k, v in row["metrics"].items()}
        if last is not None:
            for key in keys + io_keys + COST_KEYS:
                if key in COST_KEYS and key not in first and key not in m:
                    continue
                if key in io_keys and (key not in last or key not in m):
                    continue
                if m[key] < last[key]:
                    raise ValueError("counter reset during interval")
        else:
            first, start = m, row["elapsed"]
        last, end = m, row["elapsed"]
        ages.append(row["fresh"]["age"])
        if "process_resident_bytes" in m:
            peak_rss = max(peak_rss or 0, m["process_resident_bytes"])
        if "process_cpu_millicores" in m:
            peak_cpu = max(peak_cpu or 0, m["process_cpu_millicores"])
        free = min(free if free is not None else m["available_bytes"], m["available_bytes"])
    seconds = end - start
    delta = {k: last[k] - first[k] for k in keys + COST_KEYS if k in first}
    commits = delta["history_committed_total"]
    batches = delta["history_batches_total"]
    requests = delta["history_peer_success_total"] + delta["history_peer_failure_total"]
    for key in io_keys:
        delta[key] = last[key] - first[key] if key in first and key in last else None
    return dict(sources=breakdown(delta), seconds=seconds, samples=len(ages), deltas=delta,
                history_ledgers_per_second=commits / seconds,
                peer_requests_per_commit=requests / commits if commits else None,
                mean_batch_ms=delta["history_batch_ms_total"] / batches if batches else None,
                median_tip_age_seconds=median(ages), max_tip_age_seconds=max(ages),
                peak_resident_bytes=peak_rss, peak_cpu_millicores=peak_cpu,
                minimum_available_bytes=free, stalled_ms=last.get("history_stalled_ms"),
                eta_seconds=last.get("history_eta_seconds"))


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("monitor", type=argparse.FileType("r"))
    print(json.dumps(report(p.parse_args().monitor), indent=2, sort_keys=True))
