# Storage and recovery

The first `run` creates a private data directory. It generates an overlay identity, caches publisher lists, records observed evidence in `observations` and stores complete ledger bodies in segment files. The guard holds a separately locked head. No operator-supplied bootstrap, evidence or identity file is needed.

## Durability

The writer syncs bodies before recording a decision, syncs the journal and replaces the guard head atomically. Recovery checks the policy fingerprint and guarded digest before accepting replay. Every body entry must carry a SHA-256 digest. Journals that predate this field require fresh database and guard paths. The node reconstructs coverage and transaction indexes, checks retained bodies and schedules damaged data for verified repair. It must not expose incomplete coverage.

A segment spans 256 ledger sequences. Transaction lookups use eight-byte index prefixes and compare the full ID after reading a candidate. Capacity checks cap entries at 1,100,000 ledgers and 167,772,160 transaction locators. Very large retention windows can exceed those limits.

## Retention

The node protects two successors and a predecessor beyond the time cutoff. It retires whole segments only when both the ledger count and elapsed-time floors remain satisfied. Trust history is retained independently. These floors are **not a disk quota**. Budget for transaction volume, the growing journal and temporary compaction space.

| Free space | Behavior |
|---|---|
| Database at or below 4 GiB | Pause optional history. Resume above 5 GiB if the guard also has headroom. |
| Database at or below 1 GiB or guard at or below 256 MiB | Pause body acquisition. Resume above 2 GiB and 384 MiB respectively. |
| Database below 512 MiB or guard below 128 MiB | Journal writes cannot safely proceed. Investigate before restarting. |

## Maintenance

1. Stop the node gracefully and confirm the writer has exited.
2. Back up both locations together and protect the overlay key. Preserve the independently trusted guard when recovering from data rollback.
3. Run `xrplite compact --config FILE` against an existing healthy store to repack the journal. Leave free space greater than the original journal size plus 512 MiB. Compaction preserves the logical digest and checks the packed data before replacement.
4. Restart with the same configuration. Confirm coverage, refresh age and repair status.

Do not edit the guard, delete it to bypass an error, or share a store between processes. For a policy change or incompatible format, use fresh paths and reacquire data. Keep old volumes until the replacement has been checked. There is no supported import from retired storage formats.

## Grouped validation persistence

Up to 64 verified deliveries already waiting for the collector share a single journal sync and guard replacement. There is no batching timer. The collector resolves membership under its lock, retains conflicting hashes and writes separate ordered vote frames with one observation time. It processes votes and wakes the writer only after the entire group is durable. A failed write halts collection. Replay uses the same individual evidence records and digest chain. Interruption before guard replacement leaves the old guarded prefix authoritative.

With `observer_batches=true`, a dedicated observer can drain up to eight adjacent validation envelopes from an already readable socket before taking the collector lock. There is no intentional delay. The extra reads share a two-millisecond deadline and the existing session frame and byte budgets. A partial frame stays in the reader. Other messages end the group and are handled after its votes. Each signature and each master's current membership still require separate checks. The entire group fits the existing queue or waits locally for the collector, which drains earlier queued work first. Only the original guarded journal format is written. The writer and any active history acquisition continue reading one message at a time. Compare `xrplite_vote_writes_total`, `xrplite_vote_groups_total` and `xrplite_vote_write_us_total` across matching intervals.

## Measuring restart

At info level, Storage reports the time to authenticate the journal, replay decisions and rebuild indexes, along with the retained body count, logical bytes and number of bodies already checked during replay. It reports remaining scan progress about every 15 seconds and ends with remaining scan time, repair count and total recovery time. Publisher refresh and network catch-up follow recovery. Measure time to a fresh validated response separately.

Both journal passes use buffered reads and restore the logical cursor before discarding an unguarded suffix. At most two readers scan distinct segments in file offset order, reuse bounded buffers and compare every retained body with its guarded digest. A mismatch still requires full body and index verification or repair. Coverage stays unavailable during recovery. No new database format or migration is required.

Run `cargo test --release --offline --locked --bin xrplite startup_scan_cost -- --ignored --nocapture` to compare scan orders on identical synced 512 MiB synthetic files. This measures warm reads and digest checks. A cold restart also depends on storage throughput, journal length and accumulated signature work.

### Reading the replay profile

The first Storage detail line reports physical journal length, uncompressed length, authenticated block count, event count, time to authenticate the complete guarded prefix and time for the second pass. The second pass includes event processing. Its overhead is the time left after measured event handlers, including rereading, unpacking, frame parsing, block integrity checks and coordinating the scan worker.

The next line separates validation parsing and signature checks from collector processing, manifests, publisher updates (including refresh markers), ledger decisions, historical entries and retirements. Index insertion includes locator checksums, table updates and segment sorts. It is already included in decision and history times. Locator count is the retained count after pruning. Timings round down to whole milliseconds.

Run `cargo test --release --offline --locked --bin xrplite startup_vote_cost -- --ignored --nocapture` to measure 8,192 signature checks on a disposable journal. The fixture repeats one public validation with no trusted membership. Write time is reported separately. Use the actual node profile to assess the mix of signature, trust and ledger work on a particular store.

### Overlapping recovery work

After authentication of the full guarded prefix, one background reader can check complete 256-ledger segments as their entries are replayed from rechecked blocks. Replay continues in the original event order. The queue holds at most one waiting segment alongside the one in progress. The reader checks all guarded digests. A successful result is usable only during this open. Retirement invalidates it, and any file identity, length or timestamp change detected at the final check requires another scan. No success marker survives a restart.

The worker joins before the remaining scan and on replay errors. Incomplete segments, missed jobs, failed checks and unavailable workers use the normal verification path, including full verification of alternate repaired body orderings. Startup still waits for all checks. Use total recovery time when comparing versions because replay and body verification now overlap.

For a local comparison run `cargo test --offline --locked --release --bin xrplite startup_overlap_cost -- --ignored --nocapture`. It alternates the two schedules on the same synced files. The separate `startup_retention_cost` test exercises 360,227 synthetic entries, 100 locators per ledger and one public validation per two entries. It hashes 38.5 GiB of logical data per schedule using repeated links to a disposable warm file. This is a CPU scaling check. It excludes cold storage, full evidence replay and network startup. The synthetic layouts never become a usable database.
