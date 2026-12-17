# M26 implementation plan for live latency and historical throughput

**Initial proposal for XRPLite at `f82a142`**

See the [M26 results](m26-results.md) for implemented changes, baseline data and remaining dependencies.

Keep the autonomous overlay responsible for live evidence, bootstrap, joins, repairs and ordinary history. Use spare local capacity to reduce time spent waiting for proofs and the writer. For sustained 10 historical ledgers/s, add an optional, rate-limited source of complete, untrusted historical bodies. Qualify 15/s separately. No source of bodies can authorize a ledger.

The first work is a paired tip measurement and a local replay benchmark. In parallel, establish whether a provider permits bulk distribution of the necessary bytes. Without that source, deliver the live improvements and publish the measured overlay rate. Leave the higher throughput goal open.

## 1. What is limiting us?

| Evidence | Consequence |
|---|---|
| Healthy operator samples often showed 4–5 seconds of close age. A pair of live transaction timeouts preceded a multi-minute list wait, followed by a successful gap join. | Measure both normal publication delay and the frequency and duration of stalls. The incident predates the independent clock checks. Repeat the baseline with those checks enabled. |
| The oldest retained sequence moved back 293 ledgers in a 330-second tracking interval, about 0.89/s. | This short interval gives an order of magnitude. Use durable optional commits for the next comparison. A join can raise the aggregate fetch rate while the oldest sequence stays fixed. |
| The background [scheduler](../src/node/sync/worker/history.rs) allows three bodies per batch with a 750 ms delay after success. [Request pacing](../src/node/network/wire.rs) enforces 125 ms per session and 85 ms across history sessions. | Even an instantaneous batch tops out at 4 bodies/s. Three nonempty overlay bodies need at least six request starts. Five intervals plus the delay give an optimistic ceiling of 3 / (0.750 + 5 × 0.085) = **2.55/s** for that workload. |
| The [overlay reader](../src/node/sync/acquire.rs) asks for a header and then traverses a nonempty transaction tree in one or more rounds. | Even eliminating batch delays leaves at most 11.76 request starts/s, or 5.88 nonempty bodies/s at two requests each. Ten would require at least 20 starts/s and fifteen at least 30 on this path. Adding peers cannot change the shared budget. |
| A small-window container sample showed about 49 MiB and 3.3% CPU. The sampled host had a 5 GiB limit. The [current Compose example](../deploy/compose.yaml) allows two CPUs and 8 GiB. | There is room to overlap local work. Measure peaks, throttling, disk sync latency and index growth before sizing for 360,000 ledgers. Use application counters to verify network traffic independently of the container sample. |

The public overlay limits apply to the existing protocol and scheduler. Keep them intact. Never redirect overflow to shared public RPC, open parallel live races or multiply identities. Network capacity and provider consent must be established independently of spare local CPU.

### Live acquisition baseline from the 50-peer trial

The operator reported these timings after excluding bootstrap. The build, sample counts, concurrent history load, handling of retries and exact timestamp boundaries still need recording for a repeatable comparison. Keep this trial separate from the earlier list-wait incident.

| Reported interval | Median | p95 |
|---|---:|---:|
| Reference HTTP RPC round trip | 15 ms | 23 ms |
| Header fetch | 130 ms | 209 ms |
| Parent proofs | 0 ms | 502 ms |
| Transactions | 168 ms | 343 ms |
| Commit | 17 ms | 20 ms |
| Observed support to verified publication | 759 ms | 2,601 ms |

The first engineering target is the slowest 5% of publications. Check for cold proof paths, reconnects, retries and writer waits on those **same ledgers**. A zero-millisecond observation can be a local cache hit below timer resolution. The 502 ms proof p95 alone cannot establish how often proof work delayed the slowest publications. Keep the storage engine and durability unchanged. Reassess storage under concurrent history load, including vote persistence.

In the current [direct-successor attempt](../src/node/sync/anchor.rs), header, proof and body phases run in sequence. Vote collection can overlap them. The [writer](../src/node/sync/worker.rs) starts its timer after selecting work. An earlier parent probe or a failed attempt has its own timeline. The commit phase includes lock acquisition and pruning. Adding or subtracting marginal percentiles cannot recover the unmeasured time.

Treat the reference's possible head start from prior transaction and state availability as a hypothesis to measure. A 15 ms HTTP round trip measures transport and RPC service time. It says nothing about when that ledger became available. Fifty observation peers also do not provide fifty acquisition routes. Keep XRPLite read-only. No transaction execution, consensus participation, pre-close transaction feed or full state replica is required for these experiments. Pre-close transaction bytes alone cannot supply the final canonical set with metadata.

## 2. Define success before tuning

These are proposed engineering criteria for a healthy, colocated, independently synchronized Mainnet reference. Record reference build, configuration class, host load and clock quality. Keep its data out of admission decisions.

| Measure | Initial acceptance criterion |
|---|---|
| Same-ledger arrival | For each matching sequence and hash, subtract the reference's first WebSocket receipt time from XRPLite's on one monotonic clock. Median signed delay ≤ 1 s, p95 ≤ 2 s, p99 ≤ 5 s. Report early arrivals as signed values. |
| Consumer-visible freshness | At paired one-second polls, XRPLite median validated age at most 1 s above the reference median and p95 at most 2 s above its p95. Also report the distribution of paired age differences and sequence lag. Target at most one ledger behind in 99% of healthy reference samples. |
| Availability and correctness | At least 99.9% of reference-healthy scheduled polls return a fresh XRPLite tip after warmup. Missing, stale, joining and failed local polls count against it. Require ≥99.9% matching stream coverage, with gaps explained, and zero conflicting identities. Treat reference outages and observer overload as separate gaps requiring remeasurement. |
| Sustained history | At least **10 durable optional commits/s** over an hour with backlog, then across a full initial fill. Include retries, live priority and stalls in elapsed time. Report five-minute rates, worst minute and longest stall. Repeat at 15/s only after the 10/s pass. |
| Concurrent operation | Meet the live criteria with backfill and representative read-only RPC load. Limit additional p95 live arrival delay versus matched live-only windows to 250 ms. Keep current trust, durability, disk reserves and peer budgets. |

Close age for the same ledger at the same instant is identical by construction. Arrival delay reveals when a consumer could first use it. Report the first successful validated read separately from the first notification. A stale retained endpoint can help diagnose an outage but cannot count as a fresh tip.

For scale, 360,000 historical commits alone take 10 h at 10/s or 6 h 40 min at 15/s. Both [retention floors](storage.md) must hold. With constant mean close spacing `d` seconds and historical rate `r`, a rough empty-start estimate in seconds is `max(360000, 15 × 86400 / d) / (r + 1 / d)`. At 3.6 s per close this gives about 9 h 44 min or 6 h 33 min. Actual completion uses the strict time cutoff, predecessor, two successors and measured close times. Report bootstrap time separately.

## 3. Implementation sequence

### PR 1 — Measure two local nodes fairly

Extend [tip_probe.py](../tools/tip_probe.py), [tip_report.py](../tools/tip_report.py) and their tests. The current probe compares a public stream with one-second local polling. Its optional RPC pairs allow 750 ms skew. That resolution cannot establish a subsecond improvement.

1. Add an explicit opt-in dual-loopback mode that opens independent [ledger subscriptions](https://xrpl.org/docs/references/http-websocket-apis/public-api-methods/subscription-methods/subscribe) to XRPLite and the authorized reference. Disable public reference access in this mode. Timestamp receipt before parsing. Match sequence, hash and close time. Separate subscription snapshots, reconnects and replayed events from first arrivals.
2. Poll both [server_info](https://xrpl.org/docs/references/http-websocket-apis/public-api-methods/server-info-methods/server_info) endpoints concurrently. Keep request start, receipt, round-trip time and validated identity. Flag pairs over 100 ms apart and report missing pairs. Compute age from a common UTC instant and matched header close times. Record each server's reported age too.
3. Count every reference ledger, including ones never seen locally. Detect skipped sequences, mismatches, duplicate events, clock steps and reference regressions. Never replace missed notifications with inferred arrival times. Add p99, longest outage and time to regain parity. Use bounded rolling files and reconcile across the one-hour session boundary. Retain only sanitized fields.
4. Add a diagnostic report over all states alongside the strict [backfill report](../tools/backfill_report.py). Count successful optional commits separately from live anchors, joins and repairs. Reject counter resets or split at restarts. Invalidate incomplete trials rather than dropping slow intervals. Reserve monitoring slots within the existing RPC client limit.

**Exit** — Synthetic delays, missing messages, reconnection, stale tips, gaps and conflicting hashes produce the expected report. Establish three alternating one-hour windows per mode on the same host, with optional work paused and with normal overlay history. Add a test-only pause for optional history if needed, keeping joins and repairs active. Never run two XRPLite instances against a store.

### PR 2 — Locate time spent on each live ledger

Instrument [live.rs](../src/node/sync/live.rs), [worker.rs](../src/node/sync/worker.rs), [anchor.rs](../src/node/sync/anchor.rs), storage and RPC. Use monotonic timestamps in a fixed-size ring and low-cardinality histograms. Keep sequences and hashes out of metric labels.

- Track one sequence and candidate hash across attempts in the bounded ring. Record first eligible vote, first eligibility for a parent-only probe, preliminary support, selection with the available parent information and final admission. The current `Parent checks pending` message uses the preliminary tally. It cannot certify final quorum. Time signature work, vote journal sync and time waiting for the collector separately.
- Record writer wake and selection, route setup or reuse, request pacing waits, header, parent paths, transaction rounds, verification, lock waits, body and journal sync, guard replacement, pruning, first contiguous fresh visibility and WebSocket delivery. Associate a separate probe with its guarded parent and eventual successor. Preserve failed attempts and retry waits. A pending gap can leave the visible tip unchanged after a successful commit.
- Count actual requests, bytes, reconnects, expired sessions, 503s, failed replies, timeouts and useful commits by work type. Split today's `other` category into bounded causes where the code can identify them. Track physical reads and writes independently, alongside guard and body sync latency.
- For each matched ledger let `R` be reference receipt, `S` first preliminary support, `V` first guarded visibility and `L` local stream receipt. On a common timebase, compute `L − R = (S − R) + (V − S) + (L − V)`. Use the observer clock for both receipts. Calibrate node events to it with bounded uncertainty on the same host. Never subtract unrelated process-relative timestamps. Keep the signed first term, even when negative. Report missing milestones separately, including admission with a different enabled tally. Never use a reference notification to trigger work.
- For the slowest 5% and 1% by paired delay and separately by support-to-visibility time, report counts, phase durations and request totals per ledger. Compare warm and replaced sockets, local and remote proofs, single and multiple transaction rounds, retries and history load. Include the same breakdown for ordinary ledgers to identify which conditions are disproportionately common in the tail.

**Exit** — Account for slow ledgers and quantify how much improvement each next change could produce. If signed support already arrives later than the target, prioritize observation quality and collector contention. Never compensate by lowering quorum.

### PR 3 — Shorten live publication and reduce timeout stalls

Make each optimization independently reversible. Choose the first experiment from PR 2. If the reference is already ahead at preliminary support, investigate validation receipt, deduplication and journal contention. If the delay follows support, prioritize the writer and acquisition experiments below. If visibility is timely but subscribers lag, start with delivery.

1. **Wake the writer on eligible work.** Replace the idle 100 ms polling delay with a coalescing wakeup and bounded timeout for maintenance. Recompute eligibility after waking. Preserve the independent clock checks, stop signal, retry deadlines and repair priority. Test missed wakeups and duplicate vote storms.
2. **Preserve useful proof work across socket changes.** Test the one-parent cache and early wakeup below separately. Count both saved requests and blocked live work.
3. **Keep healthy acquisition sessions warm.** Measure the cost of the current 60 s window and 10 s reuse cutoff. Trial renewal only between completed requests, with hard lifetime, byte, idle and per-request bounds, fresh budgets per real elapsed window and unchanged request spacing. Preserve cooldowns and session caps. Rank eligible routes by recent verified delivery, latency and rejection history. Keep one active live route and just one sequential eligible alternate after a qualifying socket timeout and 200 ms delay.
4. **Shorten writer lock holds.** Prepare immutable verified body bytes, digest and locator prefixes outside the store lock. Recheck target, current trust, conflicts, parent proofs, amendments and storage policy under the existing writer before durable publication. Bound stale results. Do not move guard ownership or publish ahead of sync.
5. **Measure WebSocket delivery separately.** [server.rs](../src/node/rpc/server.rs) can wait on a 300 ms socket read before checking notifications. If material, wake subscribers on durable coverage changes using bounded signals and cursor reconciliation. Preserve message order, freshness checks, slow-client limits and disconnect behavior. Avoid busy polling.

**Exit** — Repeat paired windows for each accepted change. Reject any change that increases unexplained gaps, public request pressure or trust failures. Test both timeouts, HTTP rejection, expired lists, rotations, revocations, conflicts, clock pauses, stale paths and slow subscribers.

#### What can safely happen before full support?

1. **Measure the existing opportunity without sending anything.** For the next direct successor, [`successor(..., None)`](../src/node/sync/live.rs) already permits a parent-only probe at the greater of the configured floor and the protocol minimum. The writer may run it while additional votes arrive. Record the elapsed time from that eligibility to candidate selection, whether the existing probe already ran and whether the single route was idle. Replay the schedule offline including the 125 ms request spacing. Count cases where moving work earlier would delay the header or body.
2. **Keep verified bytes across a route change.** The writer retains a disabled set after a probe. [`acquire::paths`](../src/node/sync/acquire.rs) already reuses hash-addressed nodes on the same session. Retain at most one byte-bounded pair of checked Negative UNL and Amendments paths in the writer. Reuse a whole pair only for the exact guarded parent hash and state root. For adjacent roots, reuse only nodes reached by authenticated child hashes and verify both paths anew. Discard stale evidence on trust changes, quarantine, gaps, repair or a mismatched parent. Test ordinary rotation and a timeout between probe and acquisition.
3. **Wake for existing eligible work only if replay shows a benefit.** Coalesce duplicate signals for the same parent. If a supported candidate is ready, prioritize it. Otherwise allow the existing eligible proof probe on the idle route, with unchanged pacing, deadlines, retry and cooldown rules. Never open a second route for this work. Recheck support after probing. Leave header and body acquisition behind the existing candidate selection checks. Do not add a request on every close.
4. **Validate at publication.** Recheck the parent link, proofs, amendments, current membership, exclusions, clock and enabled quorum, then require the complete canonical body and guarded continuity. Test vote expiry, conflicting votes, a changed parent, failed probes and a candidate that never qualifies. Keep the change only if it reduces paired delay without increasing requests, bytes, reconnect pressure or missed live work over comparable workloads.

### PR 4 — Establish a safe bulk source and local capacity

Run this feasibility work alongside PRs 1–3. The supply of complete historical bodies is the main external dependency.

| Source | Intended use | Condition |
|---|---|---|
| Existing overlay | Autonomous default and recovery | Keep all request limits. Improve useful work per request and measure the achieved rate. |
| Versioned static history bundles on a consenting public HTTPS origin | Preferred high-throughput path | Confirm redistribution rights, range coverage, update cadence, bandwidth, request and concurrency limits. Demonstrate a continuous bridge from the current oldest ledger. |
| Explicitly provisioned binary ledger API | Secondary experiment if bundles are unavailable | Obtain an explicit bulk allowance. Test [expanded binary ledger responses](https://xrpl.org/docs/references/http-websocket-apis/public-api-methods/ledger-methods/ledger) for exact raw transaction and metadata completeness, size limits, costs and errors. No automatic use of the comparison node. |

Build a disposable local corpus from reviewed fixtures and authorized exports. Pin upstream versions, licenses, transformations and checksums before accepting more data. Keep raw operational material outside the repository. Benchmark decoding, canonical verification, ordered `Chain::fill`, index construction, journal sync and guard replacement on the target Linux volume while replaying live load. Include variable transaction counts, near-limit bodies and segment boundaries. The existing repeated-body clock-event test measures only part of this cost.

At 10/s the pipeline must finish a historical commit every 100 ms on average, falling to 66.7 ms at 15/s. The trial's 17 ms live commit median does not predict sustained historical throughput. Measure the full pipeline and queue growth. With one CPU core available for background work, budget at most 100 or 66.7 CPU-ms per ledger respectively, including decoding, hashing and indexing. I/O can overlap CPU work. If live priority removes 25% of the time, the active pipeline must achieve at least 13.33/s or 20/s respectively. Measure the actual fraction. Require local capacity above the adjusted target before adding network load.

For an illustrative binary frame, the two [ledger fixtures](../tests/fixtures/README.md) give 90,871 and 176,284 bytes each when counting 118 header bytes, four count bytes and eight length bytes per transaction pair plus raw data. Repeating those sizes at 10/s would consume 0.87–1.68 MiB/s before transport overhead. Size the actual allowance from representative mean, p95 and maximum sizes, retries and live traffic. Validate free space for both retention floors, the journal, indexes and compaction.

#### Getting a continuous supply of bundles

1. Establish the first full window from an existing authorized archive or a consenting operator with sufficient history. If none is available, let one independently syncing node accumulate the window over time. This delays first availability. Never have an exporter scrape shared peers on demand.
2. Build an offline packing tool under `tools/` against authorized binary exports. Keep it separate from the node lifecycle and from the instance measuring reference latency. Require canonical headers, complete transaction and metadata pairs, consecutive links and reproducible checksums. Reject expanded JSON that cannot reproduce the raw bytes. Test the same vectors against the Rust decoder. Never open a running node's journal from the exporter.
3. Use fixed sequence boundaries every 32 ledgers, with a bounded index for byte-limited splits. Publish immutable objects first, then atomically replace a small versioned range catalog. Generate the next bundle once the producer has complete coverage. Retain enough overlap for both floors plus the measured duration of a slow initial fill. Exclude addresses, credentials and observer evidence from artifacts. Publication requires separate authorization.
4. If the newest object ends 64 ledgers below the local target, fetch those 64 exact predecessors using normal pacing first. At 1/s this costs about 64 seconds. Use a bundle only when it contains the next required sequence. Measure bridge duration, catalog age and missing objects. A stale catalog can delay progress and has no influence on accepted history.
5. With full 32-ledger objects, 10/s needs about one object every 3.2 seconds per consumer and 15/s one every 2.13 seconds. Include split objects, retries and simultaneous consumers in the provider budget. Static hosting can serve repeated downloads without recurring peer requests. Test actual capacity and HTTP refusal behavior before enabling any client.

### PR 5 — Feed untrusted bodies into the existing history writer

1. Add an optional history transport inside the same Rust package. Leave it disabled by default. Configure only a specifically authorized public origin and explicit ceilings for bytes/s, requests/s and in-flight work. Reuse public address validation, pinned resolution, TLS authentication, redirect rejection and bounded timeouts. Keep identities, credentials and endpoints out of diagnostic labels.
2. Prototype descending bundles of up to 32 headers and complete [transaction and metadata sets](https://xrpl.org/docs/concepts/ledgers/ledger-structure). Use a versioned network and range envelope, explicit lengths and per-frame checksums. Start uncompressed. Target 8 MiB ordinary chunks, allowing one larger legal frame within [Body::MAX_BYTES](../src/body.rs) plus bounded framing. Reject malformed counts, duplicate or missing sequences, trailing bytes and unsupported formats before allocation. A checksum protects transport integrity only.
3. Request the bundle covering the exact current target. Allow bounded slicing at the start. Recompute header hashes, sequence and close-time links from the guarded child downward. Rebuild all transaction IDs and the complete canonical SHAMap with metadata, including explicit empty-set checks. Verify again through the existing admission path. No imported votes, guards, checkpoints, journal records or database files.
4. Use one bounded download stream and one background verification worker initially. Replace the overlay-specific batch sleep **only on the authorized bulk path** with provider pacing and local backpressure. Keep one ordered history commit path, rechecking readiness before every body. Stop at the first hole or mismatch. Invalidate stale queued work on target changes. A staged body cannot satisfy RPC, advance coverage or prove absence.
5. On 429, 503, timeouts, integrity errors or overload, pause the origin and respect retry instructions with bounded jitter. Quarantine bad source data and record a sanitized reason. Permit only the original paced overlay schedule for missing predecessors. Never race sources or transfer the bulk target to public peers. Resume from the guarded target after restart.

**Exit** — Compare the same range through independent inputs, including every header, transaction, metadata byte, index lookup and provenance result. Inject substitutions, omissions, corruption, wrong-network data, out-of-order delivery, live arrivals, repairs, shutdown and interruption at each persistence boundary. With the origin absent, demonstrate autonomous operation.

### PR 6 — Use the container headroom without starving live work

Implement the limits before enabling PR 5 online. Keep the existing, stricter three-body bound on overlay speculation. The larger byte-limited queue applies to bulk input only.

| Resource | Proposed initial control |
|---|---|
| CPU | One background verifier with a bounded queue. Aim for ≤1.5 cores total sustained on the two-CPU host. Reduce optional issuance on sustained saturation, cgroup throttling or increased live latency. Profile before adding workers. |
| Memory | Start with 32 pending bodies or 256 MiB total optional working memory, whichever binds first. Reserve bytes before allocating, including input, decoded rows, tree scratch, indexes under construction and queued output. Admit a large legal body alone if needed. Bound all other caches separately. |
| Retention | At 100 transactions per ledger, 360,000 ledgers require about 309 MiB for [nine-byte locator rows](../src/node/storage/locator.rs) alone. Budget headers, maps, allocator slack, RPC, peer buffers, replay and filesystem cache separately. Check the locator and ledger caps against real volumes. |
| Pressure | Track RSS, cgroup current/peak, memory events, CPU throttling and process storage counters outside critical locks. Target RSS under 4 GiB. Initially pause optional work at 4 GiB charged usage on the 5 GiB host and resume below 3.5 GiB after stable samples. Inspect reclaimable cache separately. Keep existing disk hysteresis and required recovery paths. |
| Live priority | Stop issuing optional work when live support is waiting, a live retry is pending, trust is unavailable, a join or repair is due, or storage is under pressure. Yield between commits and bound in-flight bytes. Increase only the authorized bulk rate gradually after stable windows. |

Use a local controller that starts at 2/s. Sample pressure every five seconds and lower the rate immediately on sustained contention. Pause on hard thresholds or a missed live health check. After recovery require a stable minute before increasing by one ledger/s up to the current trial ceiling. Apply a separate token budget to inbound bytes and HTTP starts, with no accumulated burst after a pause. Limit commits to one at a time and return to the priority check between them. These proposed starting values are tunable in offline replay. No local signal can raise a provider's ceiling.

Begin with unchanged durability. If Linux measurements identify sync latency as the bottleneck, open a separate storage review for bounded group commits. Require a fully verified contiguous prefix, body sync before journal sync and atomic guard publication before any visibility. Compare reads and writes independently at equivalent durability. Keep the current path until crash, replay, disk-full, rollback and concurrent-read tests demonstrate equivalence.

### PR 7 — Combined qualification and rollback

1. Run [offline checks](testing.md), deterministic scheduling simulations, protocol regeneration, signature and quorum comparisons, and interruption tests. Check test vectors and the audit manifest against pinned inputs.
2. On an authorized host compare live-only, ordinary history and bulk at 2, 5 and 10/s. Use identical resource limits and equivalent durability. Repeat with representative concurrent RPC traffic and a reference under comparable load. Reserve separate runs for induced faults on disposable data.
3. Hold each step for at least an hour with backlog. Stop increases on worsening live tails, provider pressure, queue growth or resource alarms. Repeat 10/s from a fresh guarded store through both retention floors. Attempt 15/s in a separate authorized fill only if every gate passes and capacity is explicitly available.
4. Exercise restart mid-bundle, offline source, long peer delays, publisher interruption, actual clock discontinuity, guard mismatch, damaged body repair and disk pressure. Stop on any identity mismatch or impossible coverage. Keep evidence and investigate before resuming.
5. Roll back by disabling optional bulk input and dropping uncommitted buffers. Resume from the guarded target with normal pacing. Keep runtime changes independently switchable during qualification. Publish sanitized before/after results with denominators, omissions and failed trials.

### Delivery order and decision points

| Review | Deliverable | Decision |
|---|---|---|
| First | PRs 1–2 and the PR 4 source survey | Confirm where delay originates, quantify live-only headroom and establish whether bulk access is available. |
| Second | Individual PR 3 experiments and the PR 4 local capacity test | Keep only measured improvements. If full durable commits miss the adjusted rate, resolve the measured bottleneck before network trials. |
| Third | PR 5 tested offline, PR 6 resource controls and a review of the provider agreement | Require independent verification, resource safety and explicit service capacity before an authorized trial. |
| Fourth | PR 7 simultaneous full-window qualification | Report the highest sustained rate that meets live and safety criteria. Leave 15/s disabled if it consumes the live margin. |

The full production criteria remain separate, including sustained 30-day operation, independent comparison of one million consecutive ledgers, retention and recovery qualification, and external review.
