# Testing

Run from the repository root with the pinned Rust toolchain. Install Python 3.12 or newer and OpenSSL 3 or newer. Fetching dependencies requires network access. The following tests run offline. RPC tests briefly bind loopback and all IPv4 interfaces on ephemeral ports with synthetic state. Test clients connect over loopback.

```sh
cargo fetch --locked
python3 -m venv .venv
. .venv/bin/activate
python -m pip install -r tools/requirements.txt
cargo fmt --check
cargo clippy --offline --locked --all-targets -- -D warnings
cargo test --offline --locked --release
python -B -m unittest discover -s tools
python -B tools/check_signatures.py
cargo build --offline --locked --release
python -B tools/check_docs.py
(cd tests/fixtures && shasum -a 256 -c SHA256SUMS)
```

The Rust suite includes malformed wire data, conflict and revocation handling, public transaction sets, RPC examples, interrupted publication, journal packing and corrupt body repair. Run the larger index test separately with `cargo test --release --locked retention_index_window -- --ignored`. See [fixture provenance](../tests/fixtures/README.md).

### Recovery and space checks

Run the offline CLI test, the storage interruption matrix and the two local cost measurements separately.

```sh
cargo test --release --offline --locked --test maintenance
cargo test --release --offline --locked --bin xrplite storage::
cargo test --release --offline --locked --bin xrplite compaction_cost -- --ignored --nocapture
cargo test --release --offline --locked --bin xrplite history_pipeline_cost -- --ignored --nocapture
```

The CLI test constructs a guarded prefix independently, adds a torn suffix and checks exclusive locks, a durable trust halt, corruption, byte preservation and repeated maintenance. Storage tests exit child processes around journal writes, guard replacement, segment retirement, cleanup, packing and repair. Synthetic in-memory entries isolate the retirement and repair paths. They cannot authorize coverage on restart. A separate test injects the available space at the reserve boundary. Process exits do not simulate device power loss or filesystem faults.

The [returned error tests](../src/node/storage/chain/maintenance/tests/failures.rs) exercise the writer while it is still alive. The test build can inject one error on the calling thread. Short writes put a real prefix on disk and then continue successfully or return `ENOSPC`. Other cases simulate zero progress, disk exhaustion and `EIO` before a filesystem operation. The release binary has no fault controls. Repeat all storage tests on fresh stores with the following loop.

```sh
for pass in 1 2 3
do
  cargo test --offline --locked --release --bin xrplite storage:: -- --test-threads=1 || exit 1
done
```

* Direct writes, history fills and retirement must leave coverage closed on a persistence failure. The direct segment directory sync regression previously left the writer active. A failed repair must remain unavailable through repeated failures and verify before resuming.
* A failed observation write quarantines the collector. Check all prior guarded records byte for byte. A failed grouped append before head replacement must leave the entire group outside the guard. A directory sync failure after replacement can leave a visible new head. In that case a guarded trust halt must still stop normal startup.
* Retry interrupted packing and segment cleanup under both locks. Check the same guard, the complete ordered event stream and all retained bodies. Simulated errors do not model controller caches, partially persisted renames, kernel writeback failures or a genuinely exhausted volume.

The compaction test syncs 128 copies of one public text fixture as opaque frames in a disposable journal. It measures writes, verified readback, first packing and repeat packing separately, checking guard equality and replayed bytes. In one macOS release comparison the 23,812,804-byte file packed to 10,721,875 bytes in both versions. The repeated pass took 72.1 ms before and 12.5 ms after skipping the redundant rewrite. The separate packed reads took 32.4 and 26.9 ms. These are warm samples with unusually repetitive input. File sizes measure logical file lengths. Measure actual read and write traffic separately on the deployment volume.

See the [body storage comparison](body-storage.md) for independent durable write, random read and warm restart measurements with raw bodies, LZ4 and Zstandard.

### Body migration and rollback

The offline storage suite includes [format tests](../src/node/storage/chain/segment.rs), [interrupted conversions](../src/node/storage/chain/replace/tests.rs), multi-body loss, reordered repair, malformed frames, link refusal and a torn slot after a guarded append. The CLI fixture checks old journal framing, both locks, corruption and durable trust halts. The conversion tests supply an in-memory index derived from independent raw files. No synthetic anchor is admitted.

For an opt-in comparison, build a previous raw-format binary supporting `verify-store` in a separate checkout. Use only a trusted local build. This trial starts the previous binary on a disposable directory, forces an exit, compacts, migrates, checks that the old binary refuses version 1, starts the new binary and rolls the final database back to raw. It verifies the result with both readers and compares the guard and logical totals across each conversion.

```sh
cargo build --offline --locked --release
.venv/bin/python -B tools/observer_soak.py --online --restart --abrupt --compact --legacy-binary "$PREVIOUS_XRPLITE" --seconds 180
```

On 2026-12-22 a trial using `a17a028` as the previous binary migrated 96 Mainnet bodies, reducing segment length from 10,952,693 to 4,585,691 bytes. The new node resumed tracking. After clean shutdown and rollback, the previous reader verified 217 retained bodies occupying 21,398,445 raw bytes. Both conversions kept the guard and journal totals unchanged. This covers process interruption and interoperability on macOS. Device power loss and a full retention migration require separate testing.

## Independent references

Use a clean copy of [xrpld 3.5.0](https://github.com/XRPLF/xrpld/tree/fc46e966d221aea0b78d9d3088c5c0be4151b79f) and set `XRPLD_SRC` to its root. The generator checks the inputs in `tools/protocol.sha256`. The quorum comparison compiles a bounded C++20 reference harness outside the node.

```sh
tmp=$(mktemp -d)
python3 -B tools/protocol.py "$XRPLD_SRC" > "$tmp/catalog.rs"
rustfmt --edition 2024 "$tmp/catalog.rs"
cmp src/protocol/catalog.rs "$tmp/catalog.rs"
python3 -B tools/check_quorum.py "$XRPLD_SRC"
python3 -B tools/audit_manifest.py > "$tmp/manifest.json"
python3 -B tools/audit_manifest.py --verify "$tmp/manifest.json"
```

For an independent audit compare a second checkout against a separately supplied manifest. The manifest covers committed files only.

### Expanded ledger comparison

On 2026-12-18 the authorized Mainnet nodes reported `3.5.0` (xrpld) and `XRPLite/0.1.0` via `server_info`. Local XRPLite 0.1.0 at `a054ba3` reproduced the live differences. The last column uses the patched local RPC projection on the same binary inputs. Neither deployment changed.

| Ledger | Transaction hash prefix | Before, in array order | Differences after |
|---|---|---|---:|
| 108852937 | 4EECAAD5F8FB | Transaction and created new fields each had 26, 11 instead of NFTokenMint, TicketCreate | 0 |
| 108897923 | 658CC05A9043 | Transaction and modified final fields had 26, 62, 11 instead of NFTokenMint, NFTokenModify, TicketCreate. Previous fields had 26, 11 instead of NFTokenMint, TicketCreate | 0 |
| 108912294 | B6A45EA07823 | Two deleted final field sets each had 38, 1, 39, 21 instead of AMMWithdraw, Payment, AMMVote, TrustSet | 0 |
| 109077763 | 1670E976F5EC | Transaction and created new fields each had 28 instead of NFTokenCreateOffer | 0 |
| 108839016 | F83C366B45C0 | Missing string `metaData.offer_id` beginning `9D9F6887D264` | 0 |
| 109078636 | 8CAB5CBCCEAC | Missing string `metaData.offer_id` beginning `6ECE8138E107` | 0 |

Use the [expanded and pairs requests](rpc-api.md#ledger-reads) for each sequence and its immediate predecessor. Require validated replies for the requested sequence. Both nodes agreed on ledger hashes, transaction roots, unique transaction membership and all 1,270 binary transaction and metadata pairs. The comparison recomputed header hashes, transaction IDs and transaction roots, then compared expanded rows by full transaction hash, including JSON types and array order. All six preceding ledgers matched before and after. No other expanded transaction differences remained in this sample.

The shared decoder emitted numbers for all 22 affected permission values. xrpld returns strings for known permissions. Transaction permission codes equal the transaction type plus one. The generator takes granular names and codes from `permissions.macro`. Unknown codes remain numeric. Both missing IDs came from successful `NFTokenMint` transactions with `Amount`. Each reference ID equaled the full `LedgerIndex` of the created `NFTokenOffer`. The old projection only considered explicit offer creation.

Run `cargo test --offline --locked --release --bin xrplite rpc::expand` for synthetic wire regressions. The [source pins](../tools/protocol.sha256) cover the xrpld mappings and offer selection rules.

## Live checks

These commands are optional and contact public Mainnet services. Run one at a time. The restart test uses a disposable database and a random loopback port. The other probes expect an existing local Mainnet node with metrics enabled. Never use production data for interruption tests.

```sh
cargo build --release --locked
python -B tools/observer_soak.py --online --restart --compact --compare --seconds 180
python -B tools/check_node.py --online --port 5005 --samples 1
umask 077
trial=$(mktemp -d)
python -B tools/tip_probe.py --online --seconds 180 > "$trial/tip.jsonl"
python -B tools/tip_report.py "$trial/tip.jsonl"
```

For an isolated recovery run use `python -B tools/observer_soak.py --online --restart --abrupt --compact --seconds 180`. This kills only the first disposable child. The runner uses [offline verification](storage.md#maintenance) before and after compaction, compares the guard, logical journal length, retained count and bytes and pending join status, checks for leftover tails and requires fresh progress after restart.

On 2026-12-22 one such run stopped at 101 retained bodies and 982 events. The guarded journal shrank from 561,290 to 276,185 bytes with the same guard and 9,447,655 retained body bytes. Both offline scans found zero repairs. The last observed tip advanced from 109156940 before restart to 109156964. This short trial did not exercise power loss, sustained retention or disk exhaustion.

The separate strict `--compare` trial stopped at ledger 109156914 on binary API v2 field `2.0.ctid`. The public s1 response omitted the field on all 97 rows. An independent read reproduced the reference projection digest, header, transaction IDs and root. Each metadata blob began with field 201C and a unique big-endian TransactionIndex. Adding only the [documented Mainnet CTID](rpc-api.md#ledger-reads) for each position reproduced the original XRPLite projection digest. Keep the strict comparison failure visible. Do not count that trial as a successful restart or RPC parity result.

The tip probe pairs one-second loopback polls with public ledger notifications. Reported age uses local UTC minus the complete ledger's close time. A negative value signals a future timestamp. Positive sequence lag means the local node trails the last notification. Notifications older than 12 seconds are excluded. An optional `--rpc-samples FILE` accepts sanitized JSON lines with receipt time `utc`, validated index `seq` and uppercase `hash` from an authorized reference. The report pairs observations within 750 ms and rejects conflicting hashes.

For longer evaluations, `monitor_node.py` samples local readiness and `qualification_report.py` checks continuity of monitoring and comparison logs. Review gaps, unavailable reads, hash agreement, CPU, resident memory, disk growth and overlay traffic before drawing conclusions. A short trial does not qualify a release.

## Candidate monitoring and recovery

See the [release register](release.md) for observed results, historical limitations and hold criteria. The following offline checks use a locally built image and promtool. The smoke test uses a unique Compose project with no external network or published ports. It removes only its own disposable volume. Use the ordinary volume for persistence and the second run for a capped Linux filesystem.

```sh
promtool check rules deploy/alerts.yml
promtool test rules deploy/alerts.test.yml
docker compose -f deploy/compose.yaml config --quiet
python3 -B tools/container_smoke.py --image xrplite:local
python3 -B tools/container_smoke.py --image xrplite:local --tmpfs
```

For the public short rehearsal, build the previous reader from `a17a028` separately and set `PREVIOUS_XRPLITE` to its executable. Run only on disposable storage. The test deliberately kills the first process, compacts, migrates, resumes with the current binary, runs a local workload and short monitor, stops, rolls back, verifies with the previous binary and restores into a second directory.

```sh
python3 -B tools/observer_soak.py --online --seconds 180 --restart --abrupt --compact --restore --load --legacy-binary "$PREVIOUS_XRPLITE"
```

For sustained monitoring use a release build from the specified clean revision. Keep logs private. Run each schedule separately and preserve interrupted logs. The sampler contacts only HTTP loopback. Substitute the actual node port and revision when the monitor runs outside the build checkout.

```sh
umask 077
trial=$(mktemp -d)
revision=$(git rev-parse HEAD)
python3 -B tools/monitor_node.py --seconds 2592000 --port 5005 --profile release --revision "$revision" > "$trial/monitor.jsonl"
python3 -B tools/qualification_report.py --monitor "$trial/monitor.jsonl"
```

Schema 2 records one slot every 30 seconds. It separates the stored high end from the visible tip, validates provenance and permits one deferred direct parent. A mismatch triggers one resample with the original pair retained. Readiness, clocks, identities, coverage, schedules, process starts, uptime and counter changes are checked independently. An outage, restart or unresolved skew prevents a clean continuity verdict. Short schedules and interrupted logs remain diagnostic. Older logs lack reliable deferral and restart data. A 14 KiB scrape cap and 20 KiB line cap accommodate a measured worst case of 13,770 bytes including the resource allowance. The separate paired client already bounds all replies at 64 KiB.

The diagnostic summary counts observed restart boundaries as a lower bound and lists at most 100 timestamp intervals. Free-space projections use the last 121 uninterrupted tracking observations over at least 3,590 seconds. For each volume divide headroom above the history or guard threshold by net consumption per second. Suppress estimates on increases in free space, nonpositive consumption, resets and short windows. Treat both as independent warnings even on shared storage. Start new logs after maintenance or policy changes. Record CPU limits, memory, filesystem and durable traffic separately. For retention, track `retention_complete` and repeated changes in `first_retained` alongside the strict floors, then verify retired lookup boundaries and protected history.

## Differential campaigns and load

Run only against a separately authorized independent Mainnet xrpld 3.5.0 on a distinct loopback port. Set `FIRST` and `END` inside the **shared retained range**. Keep the same first sequence, revision and private checkpoint when extending the end. Every invocation rechecks the last complete pair, which must still be retained. The online mode never falls back to public RPC. The export mode is offline.

```sh
python3 -B tools/compare_campaign.py "$trial/pairs.db" --online --port 5005 --reference "$REFERENCE_PORT" --revision "$revision" --first "$FIRST" --end "$END"
python3 -B tools/compare_campaign.py "$trial/pairs.db" --export --first "$FIRST" > "$trial/pairs.txt"
python3 -B tools/qualification_report.py --comparisons "$trial/pairs.txt"
python3 -B tools/indexer_load.py --online --port 5005 --seconds 3600
```

The baseline is binary v2 plus expanded v1. The campaign also compares binary v1 and expanded v2 before committing the pair to SQLite. It waits 250 ms between ledgers and stops on the first failure. Review the saved error counts and retry only after investigation. A match covers the checked projections, commitments and order. The offline stream checker only establishes the shape and continuity of a million pairs. It cannot prove the provenance of reported results.

The load tool uses two clients staggered by 500 ms, each scheduled once per second with a five-second HTTP timeout and no catch-up burst. The fixed request list starts with service and latest-close reads. It checks retained endpoints, a segment boundary and midpoint, using validated binary bodies, provenance, full ID, CTID and transaction entry reads when rows exist. Stop on incorrect content. The report includes per-method p50/p95/p99, reserialized result bytes, failures, and before/after resource and publication counters. Use one-hour matched [paired windows](#sustained-history-comparison) and prove a real history backlog for comparisons. Keep a separate saturation test outside these measurement windows.

## Backfill qualification

Reproduce the scheduler comparison offline with `cargo test --offline --locked --release --bin xrplite sync::worker::history`. The recovery test starts at 750 ms, injects six consecutive failures, then models uninterrupted successes. From the maximum delay the following totals include the pending sleep before the first successful batch and exclude fetch time, disk work and live priority.

| Recovery rule | Successful batches to minimum | Scheduled sleep |
|---|---:|---:|
| Subtract 100 ms (d228e27) | 293 | 4,512.200 s |
| Halve | 6 | 59.062 s |
| Reset on committed progress | 1 | At most 30 s |

A live throughput result requires measurement. The target is 10 optional history commits/s, preferably 15, only when safe for peers. A 750 ms gap and three lanes alone cap ideal sustained background fetches at four bodies/s. The shared 85 ms interval permits about 11.76 GetLedger starts/s. Each nonempty body on this path needs at least two requests, often more. Even eliminating batch gaps would leave less than 5.89 nonempty bodies/s before retries. Do not raise limits, multiply nodes, rotate identities or shift the load to public RPC to chase the target. A candidate for future trials is an operator-approved bulk source with explicit capacity and the same complete, ordered, authenticated body checks.

To isolate local persistence cost, run `cargo test --offline --locked --release --bin xrplite durable_body_cost -- --ignored --nocapture` on a disposable test filesystem. Set TMPDIR to a private scratch directory on the volume of interest. The test verifies and writes the same 83-transaction fixture at 128 synthetic sequences with body, directory, journal and guard syncs. It uses a smaller clock event in place of a decision and leaves coverage empty. It omits peer and live work. Keep it separate from throughput trials.

### Existing Linux host

Run from the matching source tree on a host already tracking with the updated binary, HTTP and metrics reachable on loopback. For Compose, substitute port 5105 for 5005 in the host commands. Both example configurations enable metrics. Use a period with optional work outstanding. The following reads local health, provenance and metrics roughly every 30 seconds for an hour. It starts no node and creates no public traffic. Keep raw output private.

```sh
umask 077
trial=$(mktemp -d)
curl -fsS http://127.0.0.1:5005/metrics | grep '^xrplite_history_'
python3 -B tools/monitor_node.py --port 5005 --seconds 3600 > "$trial/monitor.jsonl" &&
  python3 -B tools/backfill_report.py "$trial/monitor.jsonl"
```

The report uses first-to-last sample deltas. It requires continuous healthy tracking. Investigate missing samples, counter resets, joins, repairs or pauses separately. An omitted or null measurement is unknown. Check sampled memory below 6 GiB, CPU around one to two cores, median live age below 10 seconds (preferably seven), and recovery within 60 seconds (preferably 15) using the recovery threshold counters and final stalled time. Investigate long episodes with timestamped INFO retry lines. Thirty-second polling alone cannot resolve short recoveries. Compare read and write bytes separately at equivalent durability, retention, workload and host contention. Record colocated reference load separately. Check the rate, peer failures, overlay bytes and live waits together. Stop the trial on degradation. Local measurements cannot prove spare remote capacity or absence of congestion. A short run cannot qualify production.

## Paired Mainnet measurements (M26.6)

Use an authorized colocated XRPLite and independent xrpld. Run the observer on a host with a synchronized clock. The default target is loopback. Set `--host` to an authorized private IPv4 address for remote monitoring. The probe connects directly over plaintext HTTP, does not follow redirects and never falls back to public infrastructure.

```sh
python -B tools/paired_tip.py --online --lite 5105 --reference 51234 --seconds 120
```

Each side gets one concurrent `server_info` poll per second and a header lookup on a changed validated identity. XRPLite metrics are sampled at the endpoints and every 15 seconds. Use 60–3600 seconds. Output contains aggregates only. Compare the reported ages with ages derived from validated header close times at a common UTC instant. Negative first-seen delay means XRPLite was observed earlier. HTTP first sightings have one-second sampling uncertainty. They exclude initial snapshots and retain delayed arrivals. Sequence and age comparisons exclude pairs with start or receipt skew above 100 ms and require fresh, ready nodes. Inspect unavailable counts, unmatched reference tips and capture boundaries before interpreting percentiles. A missing history summary means insufficient metrics. Counter resets, conflicting identities and clock steps invalidate the comparison. This diagnostic cannot replace full qualification.

Add `--ws LITE_WS_PORT REFERENCE_WS_PORT` for concurrent unencrypted ledger subscriptions to the same authorized host, using the pinned WebSocket environment. Give each node capacity for one subscription alongside polling. This mode never queries the public reference. Socket receipt is timestamped before JSON processing. The first response after each subscription is a snapshot. Only subsequent ledger-close messages enter `streams.delay_s`, matched by sequence, hash and close time. Positive delay means XRPLite was later. Check errors, duplicates, skipped sequences and unmatched events on both sides, including either end of the observation. A missing distribution indicates insufficient evidence. Each stream is limited to 8192 observations per run. Reconnect delays grow from 5 to 60 seconds. Compare independent runs and report gaps, never infer missing event times from polling.

## Ordered history capacity (M26.9)

```sh
cargo test --offline --locked --release --bin xrplite history_pipeline_cost -- --ignored --nocapture
```

Choose a private temporary directory on the target volume via `TMPDIR`. The test uses the two [pinned transaction sets](../tests/fixtures/README.md) alternately, rewriting only the synthetic headers' sequences, parent hashes and close times to form one segment of 256 predecessors. A disposable in-memory child supplies the initial target. Each sample includes bounded binary body decoding, parent and transaction checks, index work, segment and directory sync, the history journal and guard update through `Chain::fill`. A separate pass reads and verifies every stored body, supporting sequence and ledger hash lookup. Byte counts are logical payload sizes. Readback can use filesystem cache. The test requires rejection on restart because the synthetic child has no signed admission record.

This measures local service capacity with repeated transaction IDs. It excludes network, live writer competition, RPC load, the full index and representative Mainnet size variation. Do not infer a production rate from this result. Collect process read and write counters independently on Linux before making storage changes.

For paired live-only windows set `optional_history=false` in `[node]` on the test node and restart it. Confirm `xrplite_optional_history_enabled 0` and zero optional commits across the window. Join and repair counters may advance. Restore `optional_history=true` for the matching history window and confirm backlog. Alternate three one-hour windows of each type with comparable read traffic, resuming the same guarded store after each clean shutdown. Do not include startup in a steady-state window. Keep an independent count of failed windows, gaps, restarts and reconnects.

The paired observer reports sample counts and distributions for the available process and cgroup gauges, counter differences for storage reads, writes and throttling, and optional-history peer requests per durable commit. Metrics are sampled less often than HTTP tips. Treat missing scrapes and missing resource fields as unknown. The final direct publication window on an instrumented binary may span time before the comparison. Check its sample count and allow it to fill before comparing changes.

`diagnostics` gives fresh and at-most-one-behind percentages over all reference-healthy scheduled polls. Missing local responses count against both. High-skew pairs cannot establish proximity. Stream matching uses observed reference closes as the denominator and reports interruptions separately. `regained_parity_s` measures from the first paired deficit to the first subsequent paired observation at parity or ahead. A reference outage interrupts the measurement. Unfinished deficits and diagnostic limitations remain visible. No single report establishes qualification.

## M27 tip qualification

Use the pinned Python environment, an authorized independent xrpld and a release binary built from the revision under test. The trial runs a disposable autonomous Mainnet node with the sample peer limit and loopback-only ephemeral RPC ports. It requires normal outbound public overlay and publisher access. It contacts the supplied reference only for low-rate read-only comparisons. It never uses an existing store or changes a running deployment.

```sh
cargo build --offline --locked --release
python -B tools/qualify_tip.py --online --reference-host "$REFERENCE_HOST" \
  --reference "$REFERENCE_HTTP" --reference-ws "$REFERENCE_WS" --seconds 600
```

First confirm the node tracks after warmup, with matching identities and no stream interruptions. Record any failures. A 60 s diagnostic and a 600 s smoke test are always marked short. Use 3600 seconds for a sustained window. Empty samples, skew above 100 ms, missing headers, counter resets, unknown configuration, incomplete metrics, interrupted streams and gaps in reference health prevent qualification. A hash or close-time conflict aborts the observation.

The `qualification` object applies the M27 thresholds. Require the same tip on at least 95% of scheduled polls. Require 99.9% fresh availability, 99.9% at most one ledger behind and 99.9% matching stream events. Signed WebSocket receipt delay on matching closes must have median at most 200 ms, p95 at most 750 ms and p99 at most 2 s. The comparison includes transport from the reference to the observer. An independent process on another host is useful for diagnosis but cannot establish a colocated production result. Exact age agreement is not a gate.

### Five-minute low-latency diagnostics

Use the server sample with 20 peer slots, disposable storage and loopback listeners. Add `--history` for normal backfill. Use `--seconds 300` for one window or `--seconds 900` for three consecutive windows on one warmed process. To compare outbound limits repeat with `--peers-max 40`. Check actual sessions in `history.gauges.peer_sessions` as well as the configured limit. The extra slots can take time to fill. Keep acquisition limits and observation load fixed.

```sh
python -B tools/qualify_tip.py --online --reference-host "$REFERENCE_HOST" \
  --reference "$REFERENCE_HTTP" --reference-ws "$REFERENCE_WS" \
  --low-latency --history --seconds 900 --relative-timings
```

The observer includes five seconds before the windows and ten seconds afterwards in the overall report. Each `streams.five_minutes` row groups first reference receipts in a half-open 300-second interval and matches across boundaries. Inspect both streams for single subscriptions, gaps and errors. Require complete matches in each window. For a strict sub-750 ms p95, fewer than or equal to 5% of arrivals may take 750 ms or longer. Check `at_least_750ms` before rounding. The clock columns compare against a strict UTC close boundary and never change `raw_ms`. For the low-latency profile, `clock_floor_ms` describes the wait under the default strict rule. A negative `after_eligible_ms` can mean the verified tip was already visible under the bounded signing-time rule. These short diagnostics keep the existing qualification failures for short and experimental runs.

### Sustained history comparison

To repeat the same comparison load with optional history active, add `--history`. Use one instance at a time. The two disposable runs use separate stores and can select different peers. Keep the binary and observer environment fixed. Save only aggregate output.

```sh
umask 077
trial=$(mktemp -d)
python -B tools/qualify_tip.py --online --reference-host "$REFERENCE_HOST" \
  --reference "$REFERENCE_HTTP" --reference-ws "$REFERENCE_WS" --seconds 3600 > "$trial/live.json"
python -B tools/qualify_tip.py --online --reference-host "$REFERENCE_HOST" \
  --reference "$REFERENCE_HTTP" --reference-ws "$REFERENCE_WS" --seconds 3600 --history > "$trial/loaded.json"
python -B tools/compare_tip_windows.py "$trial/live.json" "$trial/loaded.json"
```

For a synchronization graph, `--relative-timings` on either paired observer includes `streams.relative_ms`. Each row contains elapsed milliseconds from the first reference close and signed XRPLite delay in milliseconds. An unmatched reference close has null delay. Preserve these gaps. The corresponding `streams.close_lead_ms` entries estimate ledger close time minus reference receipt time on the observer's UTC clock, using the wall and monotonic clock offset sampled as each reference notification arrives. `streams.clock_offset_range_ms` gives the spread of those offsets across first receipts. A changing offset affects the estimated clock lead. The arrival delay uses only monotonic time. Positive values indicate a future timestamp on that clock. They remain part of the measured lag. The default output remains aggregate only.

The offline comparison exits nonzero on a failed gate. It recomputes both verdicts, checks that optional history committed only in the loaded run and limits the increase in p95 arrival delay to 250 ms. Review the actual history rate and pauses separately. A single optional commit shows activity but cannot establish sustained history load. Inspect unavailable-state counters and resource pressure alongside the timing report. Qualifying this comparison workload does not establish performance under a production indexer.

Measure the local WebSocket path alone with `cargo test --release --locked --bin xrplite published_tip_reaches_idle_websocket -- --nocapture`. This test advances synthetic coverage on an already written fixture, times wake-to-receipt over loopback and checks the delivered sequence. It excludes disk synchronization, peer timing and subscriber backpressure.

### Backfill source accounting

The paired and offline reports include a source breakdown when all BF1 counters are present. Ordinary fills include legacy fallback. Mixed fills use a pack and supplemental peer requests. Useful bytes count the 118-byte header and transaction and metadata payloads once after durable optional admission. Peer bytes count ledger and object reply frames during optional work, including rejected replies. Request starts and completed exchanges can straddle sampling boundaries. Independent counters can produce an inconsistent short sample. Repeat over a longer interval before interpreting ratios.

### Fetch-pack trial status

BF2 measured 59.03 durable synthetic fills/s for 256 bodies, p50 16.83 ms, p95 19.79 ms and a separate 3,687.41 verified reads/s on local macOS. BF6 reconstructed both public trees and recovered each after removing one leaf using one missing-node request. This is offline evidence only. No controlled xrpld sender was available for CPU, read amplification, egress, refusal or latency measurements. Keep public use disabled. The experimental worker allows one pack per minute globally and one per five minutes per IP, reserves a full 8 MiB reply, and permits at most one paced supplement for the first missing ledger. Repeat on controlled peers at matched offered load before drawing throughput conclusions.

### BF9 RPC capacity

Run `cargo test --release --offline --locked --bin xrplite mock_rpc_capacity -- --ignored --nocapture`. The local clocked mock replays the same 189,251-byte binary JSON response 20 times per latency, using the limiter with a test-only budget and the full response verifier. A macOS sample at a 15 requests/s cap measured 14.11 checked/s with zero delay, 14.50 at 50 ms and 4.86 at 200 ms. Scheduling noise affects these short runs. No TLS, network, durability or live traffic is included. This does not qualify 10 durable fills/s or authorize remote testing. Keep one request in flight.

### XRPLA differential check

Install the zstd CLI. Run `python3 -IB tools/check_xrph.py "$XRPLA_SRC"` from the project root with the [pinned source checkout](verification.md#archive-references). The driver checks all three Python module hashes before loading them. It wraps the two public body fixtures separately in upstream XRPH v2, adds a synthetic deletion to each, checks the upstream restoration and compares every reconstructed Rust header, transaction and metadata pair. Generated samples stay in a temporary directory. The local cross-check does not establish interoperability with deployed range responses or permission for bulk reads.

The same driver generates a 101-ledger, seven-page XRPH v2 segment, alternating the two public transaction sets while rewriting sequence, parent hash and close times for a synthetic chain. The local capacity test decodes that segment, seeds its top body in temporary storage and drives the existing synchronous fill at requested spacings of 500, 200 and 100 ms. It verifies readback, ledger hash lookup, inherited support and rejection of the unsigned seed on restart. This is a storage and decoding test. It has no network source, live collector load or concurrent RPC traffic. Repetition makes the compression ratio unrepresentative.

### Automatic archive qualification

The same driver runs two additional tests with a test-only source that cannot connect to a network.

* The automatic trial seeds ledger 356 from the synthetic chain. A locally signed catalog points to two independently encoded segments covering 256–285 and 286–355. The transport simulates 50 ms per response. The real scheduler, byte clock, signature checks, decoder and storage fill path run without a ledger-rate target. The test verifies 100 fills, six requests, readback and rejection of the unsigned seed on restart. The measured interval excludes fixture construction, seeding and final readback.
* The overlap trial primes the estimator with four five-second samples. Two adjacent 4 MiB reads finish in reverse order. The test checks four-second spacing, byte debt, ordered reassembly and quarantine of deliberately invalid XRPH data before staging.

Run `cargo test --offline --locked --release --bin xrplite xrpla` for failure, cooldown, preemption, framing and recovery tests. The `pressure` filter covers the CPU, memory and recent publication checks. The local source bypasses DNS, TLS and socket I/O. Live gates require separate authorized comparisons.

### Paired speed gate and timeline

For each live-only and loaded pair, collect the same one-hour comparison with `--relative-timings` and a confirmed backlog. Supply the loaded report to the plotter. It writes a new SVG and prints sampled minute and five-minute rates. The x axis starts at the first metrics sample. Delays are signed. A red vertical mark indicates a missing stream match. Retained coverage includes growth at the live end. The durable rate excludes live growth. Gaps in polling remain part of the existing availability checks.

```sh
python3 -B tools/compare_tip_windows.py live.json loaded.json --minimum-rate 10
python3 -B tools/backfill_plot.py loaded.json backfill.svg
```

The optional speed gate checks the actual durable count over the measured interval, requires a complete metrics window and retains all live gates. Repeat for three pairs. Results still require review of source permissions, sender cost, resource pressure and a cold fill. A short sample cannot substitute for an hour.

### Completing a retention run

At info level the first five-second sample with both retention floors met, no pending join and healthy coverage writes a one-time Backfill summary. It measures time and optional commits from the first available coverage sample in this process. A restart with full coverage reports that fact separately. Record the first sample count to distinguish resumed history from an empty start. Timing excludes initial bootstrap and cannot reconstruct earlier runs.

RSS values are initial, peak and final samples from the status thread. The journal and segment total sums logical lengths of observations and ledger files outside the writer lock. It can race a new append and excludes guard, identity, publisher files and filesystem overhead. Use the existing continuous monitor to check availability and live lag throughout the interval.

### Three-minute live latency diagnostics

Use the M27 environment and an authorized independent reference. Build the release under test, wait for each invocation to exit and run one node at a time. The example uses a disposable loopback node with optional history disabled. Omit `--experiment` for the checkout's default live-only behavior.

| Experiment | Settings enabled |
| --- | --- |
| `header` | Early headers |
| `body` | `header` plus early transaction replies |
| `cache` | `body` plus passive transaction cache |
| `proofs` | Idle proof preparation |
| `proofs-header` | `proofs` plus early headers with peer announcements |
| `proofs-body` | `proofs-header` plus early transaction replies |
| `votes` | `proofs-body` plus observer batching |
| `depth` | `proofs-body` plus deeper direct transaction replies |
| `wait` | `low_latency=true`, equivalent to `depth` plus a passive wait before unstaged direct headers and [hash selection](verification.md#requesting-a-selected-header-by-hash) |

Proof batching and route scoring depend on the revision. Short runs always fail the sustained qualification gate.

```sh
python -B tools/qualify_tip.py --online --reference-host "$REFERENCE_HOST" \
  --reference "$REFERENCE_HTTP" --reference-ws "$REFERENCE_WS" --seconds 180 --experiment wait --relative-timings
```

For a 180-second run with `--relative-timings`, the disposable runner counts `InboundLedger` peer timeout warnings by acquisition phase. `warmup_timeouts` counts warnings received before observation. `timeout_phases` covers local receipts during observation. Only a fixed set of phases is accepted and log text is discarded. Check the sum against the live timeout counter delta. Warning receipts and metrics endpoints can straddle a window boundary. Failed early preparation uses separate counters and does not trigger the live retry.

Two additional diagnostics use matched notifications only. For each matched sequence, `clock_floor_ms` uses the positive part of the reference's clock lead at receipt. `after_eligible_ms` measures local receipt relative to the later of the reference receipt and the ledger timestamp on the observer clock. Compute the distribution after pairing, since the slowest arrivals and largest clock leads can be on different ledgers. Negative values can reflect earlier local receipt or clock measurement error. Clock error, network delay and rounding limit interpretation, especially with a remote candidate. Qualification always uses the full signed receipt delay in `delay_s`.
