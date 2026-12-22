# Changelog

## Unreleased

* Add [xrpld release and amendment warnings](docs/amendments.md), enabled by default. Set `xrpld_version_check=false` to disable outbound release checks. Remove this new option before running an older binary.
* Add loopback [health probes and alerts](docs/operations.md#probes-and-alerts), fix deferred-tip monitoring and limit new local sample and Compose host bindings to loopback. Existing explicit listeners and omitted `ip` behavior stay unchanged.
* Add stopped-store [backup and restore](docs/storage.md#verified-backup-and-restore) with an independent protected head and fresh identity on restore.
* Add resumable local comparisons, bounded load tests and a [release rehearsal](docs/release.md). Sustained qualification and independent reviews remain open.

* Use versioned Zstandard level 1 body segments for new databases. Existing raw stores remain readable and writable. Add [offline migration and rollback](docs/storage.md#upgrading-and-rolling-back) with verified copy-on-write repairs.

* Halt direct publication on a failed segment directory sync. Exercise returned disk errors and short writes alongside process exits. Compare [body storage costs](docs/body-storage.md) on disposable stores.

* Add read-only offline `verify-store` and recover space after interrupted journal packing, segment appends and retirements with [offline compaction](docs/storage.md#maintenance). Fully packed journals skip the rewrite.

* Render known permissions by name in expanded transactions and affected objects. Include `offer_id` when a successful NFT mint creates an offer. See the [Mainnet comparison](docs/testing.md#expanded-ledger-comparison).

* Separate peer status and relayed validation hints in health RPC and logs. Report observations below the Mainnet fingerprint separately and expire hints after 60 seconds.

* Add experimental xrpld fetch packs and optional XRPLA binary RPC or signed archive reads for older history. Both modes default to off. See the [qualification limits](docs/backfill-results.md).

* Add paired Mainnet observations, direct publication timings, peer pressure counters and Linux cgroup resource measurements.
* Wake the idle writer on signed support and retain checked parent nodes across route changes. Keep subscriptions open through brief future close times without sending data early.
* Permit live-only comparisons with `optional_history=false`. Required repairs and joins remain active.
* Include metadata-derived compact transaction IDs in expanded ledger results.
* Add an offline history packer and `check-bundle` comparison. Neither changes node coverage.

* Keep checking the clock during slow acquisitions, recheck both publishers after clock faults and explain validator-list waits in RPC.
* Follow XRP Ledger Mainnet with signed validator lists, quorum checks and transaction commitment verification.
* Retain and backfill verified history with bounded storage, recovery checks and offline compaction.
* Recover history pacing after a durable commit, preserve ordered speculative work and report acquisition, coverage and process metrics.
* Default HTTP RPC, enabled metrics and WebSocket listeners to all IPv4 interfaces. Existing configurations that omit `ip` now accept remote connections. Set `ip=127.0.0.1` explicitly for loopback only.

The experimental on-disk format may change. Use a fresh directory for evaluation and preserve any existing data separately.
