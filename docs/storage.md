# Storage and recovery

The first `run` creates a private data directory. It generates an overlay identity, caches publisher lists, records evidence in a guarded journal and stores complete ledger bodies in segment files. The guard holds a separately locked head. No operator-supplied bootstrap, evidence or identity file is needed.

## Durability

The writer syncs bodies before recording a decision, syncs the journal and replaces the guard head atomically. Recovery checks the policy fingerprint and guarded digest before accepting replay. Every body entry must carry a SHA-256 digest. Journals that predate this field require fresh database and guard paths. The node reconstructs coverage and transaction indexes, checks retained bodies and schedules damaged data for verified repair. It must not expose incomplete coverage.

If a direct write fails to sync the segment or its directory, the writer halts and withholds coverage. Pruning cannot reset that failure. Preserve the database and guard, investigate the volume and follow the [offline checks](#maintenance) before restarting. A failed guard directory sync can leave the replacement head visible. Never select a head manually.

A segment spans 256 ledger sequences. Transaction lookups use eight-byte index prefixes and compare the full ID after reading a candidate. Capacity checks cap entries at 1,100,000 ledgers and 167,772,160 transaction locators. Very large retention windows can exceed those limits.

## Body storage versions

New databases use version 1. An existing raw database opens and continues writing version 0 until an explicit offline upgrade. Both versions use the same policy, evidence, logical body offsets, raw lengths and SHA-256 digests. [Measurements](body-storage.md) cover durable writes, random reads and warm restart separately.

* Version 0 uses `observations` and raw segment files.
* Version 1 uses `observations.v1`. It reads both raw and versioned segments. New segments use Zstandard level 1 independently per ledger. A body stays raw when compression would not shrink it. An existing raw segment continues to receive raw appends until converted.
* The journal filename prevents a previous binary from opening a partially migrated database. Exactly one journal must exist. Never rename either file by hand. Include the active file and the guard in backups. Update any backup or monitoring rules that name `observations` explicitly.

Each versioned segment starts with the six bytes `XRPLSG` and a big-endian 16-bit version of 1. Its directory has 256 slots selected by the low byte of the sequence. Each contains a big-endian 64-bit physical offset and 32-bit stored length with the high bit marking Zstandard. The header totals 3,080 bytes. Only entries in the authenticated journal can select slots. Startup checks the physical spans in logical append order. An uncommitted slot cannot publish a body.

A compressed entry must be a single standard frame with an explicit content size matching the bounded journal length. Trailing bytes, unknown versions and invalid spans fail verification. Recovery decompresses before comparing the original body digest. The usual full transaction and locator checks still apply to alternate traversal orders after repair. Reads of a ledger decompress only its body.

### Upgrading and rolling back

Stop the writer and back up the database and guard together. Run these commands with the **new binary** on the stopped store. They use both writer locks and require successful evidence replay and retained-body verification.

```sh
xrplite verify-store --config FILE
xrplite migrate-bodies --config FILE
xrplite verify-store --config FILE
```

Check for `body_store_version=1` and `raw_segments=0`. Compare the protected guard head, logical journal length, retained count, raw byte total and pending join state before and after. Conversion preserves the guard and the journal contents. Run the following steps before switching back to a previous binary.

```sh
xrplite rollback-bodies --config FILE
xrplite verify-store --config FILE
```

Require `body_store_version=0` and `versioned_segments=0`. The old binary must support the original raw format with guarded body digests. Rollback expands all retained bodies including those admitted after upgrade. It preserves intervening trust events. It also completes guarded retirements and removes uncommitted segment tails before restoring the legacy journal name.

The upgrade first renames and syncs the locked journal. Rollback restores the legacy name only after all raw segment replacements and their directory have been synced. After interruption the current binary can check a mixture of raw and versioned segments. Repeat the desired command to resume or reverse direction. Keep both volumes intact on failure. Resolve any space, lock or integrity errors first. A store with outstanding repairs must finish them before conversion.

### Copy-on-write repair

Repairs and conversion rebuild one segment at a time in a private `ledger.replacing` file. The writer checks each available body, syncs the replacement, reads it back, compares the contents and atomically renames it over the old segment. It syncs the parent directory before clearing the repaired entry. Each replacement needs free space for the entire raw segment plus 3,080 bytes and the 512 MiB reserve. Allow for filesystem overhead, snapshots and the cumulative growth of previously expanded segments on rollback.

A crash before rename leaves the original segment in place. A crash after rename requires normal verification of the visible file. If several bodies are missing, the node can recover them individually. Coverage stays unavailable until all have been verified. A staged file never supplies evidence. Startup, conversion or compaction can discard interrupted scratch files. A repair interrupted before replacement may require another network fetch.

## Retention

The node protects two successors and a predecessor beyond the time cutoff. It retires whole segments only when both the ledger count and elapsed-time floors remain satisfied. Trust history is retained independently. These floors are **not a disk quota**. Budget for transaction volume, the growing journal and temporary compaction space.

| Free space | Behavior |
|---|---|
| Database at or below 4 GiB | Pause optional history. Resume above 5 GiB if the guard also has headroom. |
| Database at or below 1 GiB or guard at or below 256 MiB | Pause body acquisition. Resume above 2 GiB and 384 MiB respectively. |
| Database below 512 MiB or guard below 128 MiB | Journal writes cannot safely proceed. Investigate before restarting. |

## Verified backup and restore

Stop the writer. Record `complete_ledgers`, one known transaction and its provenance beforehand. Keep the effective configuration and any separate validator file securely alongside your recovery records. The manifest binds the policy fingerprint. It excludes configuration contents and paths. Use a fresh target under a private directory with mode 0700 and enough free space for a full copy. Use absolute paths without symlinks. The example assumes the original default guard is still independently trustworthy and the replacement configuration selects a **new** database with the same policy.

```sh
xrplite verify-store --config "$original"
xrplite backup --config "$original" "$private/copy-001"
xrplite restore --config "$replacement" "$private/copy-001" --trusted-guard "$original_db/guard"
xrplite verify-store --config "$replacement"
```

For a separate guard, mount its parent and keep the independently protected directory in place. Point both the replacement `[guard_path]` and `--trusted-guard` at that directory. Stop all processes using it. Never select the backup's own head as the independent reference. If the protected head is newer, the backup is stale. Preserve both, locate a matching store, or bootstrap into new paths. A backup alone cannot establish continuity after loss of the protected guard. Protecting the guard on the same volume does not protect against rollback of the entire volume.

The offline commands take exclusive journal and guard locks, replay and check retained bodies, then copy only the active journal, retained segment files, guard head, publisher cache and protected overlay identity. File lengths and SHA-256 digests are checked on readback. The private manifest covers this ordered inventory. The staged copy passes replay and cache validation before a no-replace rename and parent sync. Backups contain a private key. Protect them like the original store, store a separate encrypted copy and never start a node inside the archive. Restore creates a **fresh overlay identity**. Retire the old writer before starting the replacement.

A failed copy can leave a private `.xrplite-staging-*` directory or a published path if the final sync failed. Preserve it for investigation, check space, permissions, locks and evidence, then retry into a new location. Never repurpose an interrupted copy. Verify before starting, wait for readiness, then compare stored coverage, known transaction bytes and provenance before switching clients. Record time to readiness and any unavailable ranges.

### Compose rehearsal

Keep the same project, volume and service account. Stop the service first. Use `run` for stopped-store work. For this default layout prepare an absolute host directory `$backup_dir` private to UID 10001 and a readable `$replacement` file selecting `/var/lib/xrplite/recovered` with the same settings. The original guard must still be trusted. Place additional mounts on every command when using an external guard.

```sh
docker compose -f deploy/compose.yaml stop xrplite
docker compose -f deploy/compose.yaml run --rm --no-deps xrplite verify-store --config /etc/xrplite/xrplite.cfg
docker compose -f deploy/compose.yaml run --rm --no-deps -v "$backup_dir:/backup" xrplite backup --config /etc/xrplite/xrplite.cfg /backup/copy-001
docker compose -f deploy/compose.yaml run --rm --no-deps -v "$backup_dir:/backup:ro" -v "$replacement:/restore.cfg:ro" xrplite restore --config /restore.cfg /backup/copy-001 --trusted-guard /var/lib/xrplite/mainnet/guard
docker compose -f deploy/compose.yaml run --rm --no-deps -v "$replacement:/restore.cfg:ro" xrplite verify-store --config /restore.cfg
```

For a rehearsal, leave the verified copy stopped and restart only the original. For a real cutover, review the active mount and change the service configuration to the verified destination before starting. Once a writer advances the head, do not switch back to stale data.

## Maintenance

1. Stop the node gracefully and confirm the writer has exited.
2. Back up both locations together and protect the overlay key. Preserve the independently trusted guard when recovering from data rollback.
3. Run `xrplite verify-store --config FILE` to check the existing store without writing to it. Save the JSON summary. Both offline commands require exclusive access to the journal and guard. They use the normal policy, clock, replay, index and retained-body checks without starting RPC, opening network sessions or creating an identity.
4. To reclaim space, run `xrplite compact --config FILE`. Budget more than `journal_guarded_bytes` plus 512 MiB of free database space for packing. Allow additional space for filesystem overhead. A fully packed journal needs no replacement.
5. Repeat `verify-store`. Check that the logical journal length, retained body count and bytes, pending join status and protected guard head agree with the pre-maintenance values. Restart with the same configuration. Confirm coverage, refresh age and repair status.

Do not edit the guard, delete it to bypass an error, or share a store between processes. For a policy change or incompatible format, use fresh paths and reacquire data. Keep old volumes until the replacement has been checked. There is no supported import from retired storage formats.

### Interpreting the verification report

Success prints one JSON object to stdout. Diagnostics go to stderr. A nonzero exit means verification could not establish a healthy store. Preserve both locations and investigate lock, policy, clock, integrity or permission errors. If the only issue is damaged retained bodies, the normal node can fetch and verify repairs. Run the check again after repair and clean shutdown. An empty store or a pending join can pass offline verification. Live readiness still requires fresh evidence and complete coverage.

| Fields | Meaning |
|---|---|
| `journal_logical_bytes`, `journal_guarded_bytes` | Uncompressed frame bytes and file bytes for the authenticated journal prefix |
| `retained_bodies`, `retained_body_bytes`, `pending_join` | Retained entries including staged bodies, their raw length and whether a gap must still be joined |
| `body_store_version`, `versioned_segments`, `raw_segments` | Active storage version and counts of retained files in each layout |
| `stored_segment_bytes` | Physical file lengths through the last committed body, including versioned directories and excluding uncommitted tails |
| `journal_tail_bytes`, `segment_tail_bytes` | Bytes past the authenticated journal prefix and the final guarded append in each retained segment |
| `retired_segment_bytes`, `packing_bytes` | Files left by interrupted retirements and the temporary journal left by an interrupted pack |
| `database_free_bytes`, `guard_free_bytes` | Available space at each location. They may share a filesystem. |

File lengths exclude filesystem overhead. Snapshots, sparse files and open descriptors can affect actual space recovered. Keep unrelated files out of the database. A file with no guarded entry or retirement, such as the first interrupted write in a brand new segment, is left alone and excluded from these counts.

### Interrupted maintenance

After successful replay and body checks, `compact` truncates retained segments only beyond their authenticated ends. It completes an interrupted segment removal only for an explicit retirement with the expected file length and no remaining entries. It refuses links, exposed files and unexpected changes to cleanup targets. Normal startup still discards an unguarded journal tail. Offline compaction also handles these leftovers independently of conversion.

Compaction discards the journal tail and stale `observations.packing` before checking the packing reserve. It stops writing if the candidate cannot shrink the file, authenticates a smaller candidate against the existing guard and syncs the replacement. The guard and logical event stream stay unchanged. Cleanup can finish even if packing subsequently fails for lack of space. After an interruption, check the store again and repeat compaction when there is enough room.

## Grouped validation persistence

Up to 64 verified deliveries already waiting for the collector share a single journal sync and guard replacement. There is no batching timer. The collector resolves membership under its lock, retains conflicting hashes and writes separate ordered vote frames with one observation time. It processes votes and wakes the writer only after the entire group is durable. A failed write halts collection. Replay uses the same individual evidence records and digest chain. Interruption before guard replacement leaves the old guarded prefix authoritative.

With `observer_batches=true`, a dedicated observer can drain up to eight adjacent validation envelopes from an already readable socket before taking the collector lock. There is no intentional delay. The extra reads share a two-millisecond deadline and the existing session frame and byte budgets. A partial frame stays in the reader. Other messages end the group and are handled after its votes. Each signature and each master's current membership still require separate checks. The entire group fits the existing queue or waits locally for the collector, which drains earlier queued work first. Only the original guarded journal format is written. The writer and any active history acquisition continue reading one message at a time. Compare `xrplite_vote_writes_total`, `xrplite_vote_groups_total` and `xrplite_vote_write_us_total` across matching intervals.

## Measuring restart

At info level, Storage reports the time to authenticate the journal, replay decisions and rebuild indexes, along with the retained body count, logical bytes and number of bodies already checked during replay. It reports remaining scan progress about every 15 seconds and ends with remaining scan time, repair count and total recovery time. Publisher refresh and network catch-up follow recovery. Measure time to a fresh validated response separately.

Both journal passes use buffered reads and restore the logical cursor before discarding an unguarded suffix. At most two readers scan distinct segments in file offset order using bounded buffers and compare every decoded body with its guarded digest. A mismatch still requires full body and index verification or repair. Coverage stays unavailable during recovery. This scan works with both body storage versions.

Run `cargo test --release --offline --locked --bin xrplite startup_scan_cost -- --ignored --nocapture` to compare scan orders on identical synced 512 MiB synthetic files. This measures warm reads and digest checks. A cold restart also depends on storage throughput, journal length and accumulated signature work.

### Reading the replay profile

The first Storage detail line reports physical journal length, uncompressed length, authenticated block count, event count, time to authenticate the complete guarded prefix and time for the second pass. The second pass includes event processing. Its overhead is the time left after measured event handlers, including rereading, unpacking, frame parsing, block integrity checks and coordinating the scan worker.

The next line separates validation parsing and signature checks from collector processing, manifests, publisher updates (including refresh markers), ledger decisions, historical entries and retirements. Index insertion includes locator checksums, table updates and segment sorts. It is already included in decision and history times. Locator count is the retained count after pruning. Timings round down to whole milliseconds.

Run `cargo test --release --offline --locked --bin xrplite startup_vote_cost -- --ignored --nocapture` to measure 8,192 signature checks on a disposable journal. The fixture repeats one public validation with no trusted membership. Write time is reported separately. Use the actual node profile to assess the mix of signature, trust and ledger work on a particular store.

### Overlapping recovery work

After authentication of the full guarded prefix, one background reader can check complete 256-ledger segments as their entries are replayed from rechecked blocks. Replay continues in the original event order. The queue holds at most one waiting segment alongside the one in progress. The reader checks all guarded digests. A successful result is usable only during this open. Retirement invalidates it, and any file identity, length or timestamp change detected at the final check requires another scan. No success marker survives a restart.

The worker joins before the remaining scan and on replay errors. Incomplete segments, missed jobs, failed checks and unavailable workers use the normal verification path, including full verification of alternate repaired body orderings. Startup still waits for all checks. Use total recovery time when comparing versions because replay and body verification now overlap.

For a local comparison run `cargo test --offline --locked --release --bin xrplite startup_overlap_cost -- --ignored --nocapture`. It alternates the two schedules on the same synced files. The separate `startup_retention_cost` test exercises 360,227 synthetic entries, 100 locators per ledger and one public validation per two entries. It hashes 38.5 GiB of logical data per schedule using repeated links to a disposable warm file. This is a CPU scaling check. It excludes cold storage, full evidence replay and network startup. The synthetic layouts never become a usable database.
