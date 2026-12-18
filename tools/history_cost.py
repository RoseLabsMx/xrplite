"""Attribute durable optional fills and estimate their overlay cost."""
COST_KEYS = tuple("history_" + k + "_total" for k in (
    "peer_starts",
    "peer_bytes",
    "useful_bytes",
    "pack_starts",
    "pack_bytes",
    "state_bytes",
    "discarded_bytes",
    "pack_commits",
    "mixed_commits",
    "rpc_starts",
    "rpc_bytes",
    "rpc_commits",
    "archive_starts",
    "archive_bytes",
    "archive_commits",
    "source_failures",
    "no_coverage_ms",
    "supplements",
))


def breakdown(delta):
    commits = delta["history_committed_total"]
    if not all(key in delta for key in COST_KEYS):
        return None
    sources = {k: delta["history_" + k + "_commits_total"]
               for k in ("pack", "mixed", "rpc", "archive")}
    ordinary = commits - sum(sources.values())
    # Independent atomics can straddle a scrape. Never report negative work.
    if ordinary < 0:
        return {"inconsistent_sample": True}
    overlay = ordinary + sources["pack"] + sources["mixed"]
    starts = delta["history_peer_starts_total"]
    return dict(commits=dict(ordinary=ordinary, **sources),
                overlay_starts_per_fill=starts / overlay if overlay else None)
