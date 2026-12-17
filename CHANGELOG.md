# Changelog

## Unreleased

* Keep checking the clock during slow acquisitions, recheck both publishers after clock faults and explain validator-list waits in RPC.
* Follow XRP Ledger Mainnet with signed validator lists, quorum checks and transaction commitment verification.
* Retain and backfill verified history with bounded storage, recovery checks and offline compaction.
* Recover history pacing after a durable commit, preserve ordered speculative work and report acquisition, coverage and process metrics.
* Default HTTP RPC, enabled metrics and WebSocket listeners to all IPv4 interfaces. Existing configurations that omit `ip` now accept remote connections. Set `ip=127.0.0.1` explicitly for loopback only.

The experimental on-disk format may change. Use a fresh directory for evaluation and preserve any existing data separately.
