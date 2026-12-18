# Backfill implementation plan

This document records the original plan after M28. See [implementation and qualification results](backfill-results.md) for what shipped locally, the conservatively limited experiments and the outstanding gates. The [configuration reference](configuration.md) defines the actual settings.

## Decision and success criteria

Build **xrpld fetch packs first** so one XRPLite node can use ordinary Mainnet peers without a separate distribution network. Then add **optional XRPLA** for operators with a permitted source. Use its binary RPC for compatibility and selective gaps, and its published segments for sustained bulk delivery if accessible. Neither path needs a second XRPLite node, transaction execution, state replication or a new storage engine.

| Question | Evidence needed |
|---|---|
| Does the peer path improve autonomous sync? | More durable predecessors per second at equal or lower sender cost, including incomplete packs. Measure whether a cold node reaches both retention floors within 24 hours. |
| Can an accelerated node sustain 10/s? | At least 10 durable optional commits/s over a backlogged hour and the full backlogged fill, including pauses, retries and source transitions. Report each mode separately. |
| Is 15/s appropriate? | A separate trial only after a passing 10/s fill, measured capacity and explicit headroom at a controlled source. Never raise public limits to chase a target. |
| Can either mode ship? | Correctness, interruption, peer cost, resource and live gates below all pass. Keep experimental modes off by default pending evidence. |

The [measurements](backfill-research.md#what-the-measurements-actually-say) show 55 historical commits in about 59 seconds in one short run. A synthetic local fill reached 57/s with durable writes. Neither predicts sustained throughput on the deployment volume. The [current worker](../src/node/sync/worker/history.rs) waits at least 750 ms after normal batches of up to three. Even instantaneous delivery would cap that pattern at 4/s. Removing the batch barrier alone leaves a ceiling of 5.88/s at two ordinary requests per body and 85 ms between starts. **Both scheduling and useful data per request must improve.**

At 10/s, 360,000 historical bodies alone take 10 hours. At 15/s they take 6 h 40 min. Actual completion depends on live growth and close times. Use [Chain::enough](../src/node/storage/chain.rs) with both the count floor and strictly more than 15 days by default, reserving two successors. At a 3.6 s average close interval, roughly 3.89 historical commits/s plus live growth could finish in a day. At 3 s it takes about 4.67/s because the time floor dominates. Measure from startup and separately from first validated tip.

## Common acquisition contract

For the oldest continuous guarded child at sequence N+1, derive two distinct hashes locally.

| Value | Purpose |
|---|---|
| Hash of child N+1 | Key of the fetch-pack request and reply |
| Parent hash inside child N+1 | Only acceptable header hash for the next fill at N, from any source |

1. Plan under the existing chain and collector locks. Capture work kind, network, N, both hashes, cancellation generation, deadline and budget. Deduplicate across dedicated workers, borrowed observer offers and inline work. A live advance alone need not invalidate an unchanged oldest child.
2. Do I/O, decompression and expensive preparation outside both locks. Return bounded, untrusted candidates. One owner per target. Out-of-order candidates wait in memory until linked to the exact next child. No progress through a hole.
3. Feed complete candidates individually through [history::commit](../src/node/sync/worker/history.rs) and [Chain::fill](../src/node/storage/chain.rs). Recheck the current target and child, trust, clock, priority, optional switch, pressure and cancellation at admission. Preserve parent hash, sequence, close-time, amendment and full canonical transaction/metadata checks. Keep existing body, directory, journal and guard durability and single writer ownership.
4. Preserve [direct quorum support and inherited history](trust-model.md). A catalog signature, source validation flag, peer hint or recomputed root grants no voting authority. No source can anchor a tip, clear a conflict, prove absence from missing data or publish live events. Keep [verification](verification.md), quarantine, revocation and replay rules unchanged.
5. Stop optional dispatch on live demand or retry, pending joins, repairs, lost trust, shutdown or pressure. Bound waits and recheck after each wait. Finish any in-progress durable transaction safely. Keep one live writer and its single sequential alternate after a qualifying timeout. Joins and repairs retain their own paths.

### Routing and rollback

| Proposed operator choice | Optional history order after an exact staged hit |
|---|---|
| Existing configuration | Existing acquisition and configured fallback behavior |
| `[node]` with `history_fetch_packs=true` | Eligible fetch pack, missing-node completion or ordinary acquisition |
| Explicit `[xrpla]` with one enabled mode | Covered target from that source, then eligible packs if enabled, then ordinary acquisition |
| `[node]` with `optional_history=false` | No optional dispatch, regardless of other settings |

XRPLA modes are `rpc` or `archive`, mutually exclusive initially. Require an operator-supplied URL, request and byte ceilings and an in-flight cap within compiled bounds. Require a pinned publisher key for archive mode. Reject ambiguous settings, unbounded rates and duplicate routing via `[fallback]`. Never ship a provider URL or automatically discover one. Keep existing fallback semantics for ordinary work. On small configurations with no dedicated history lane, retain inline ordinary acquisition and report why acceleration is inactive.

Never race sources for the same work. On ordinary unavailability, release ownership and replan at the next permitted opportunity. Preserve global pacing, per-source cooldowns and live priority across transitions. Distinguish provider unavailability from a verification failure or chain conflict. Quarantine invalid sources and preserve existing stop conditions. Disable either option and restart to return to the prior path. Discard volatile staging on restart and resume from the guarded target. No ledger format migration or second progress cursor.

## Phase A — xrpld-compatible fetch packs

### BF1. Establish the comparison harness and work accounting

Extend [backfill reporting](../tools/backfill_report.py) and [paired measurements](../tools/paired_tip.py). Use the existing [fixture provenance](../tests/fixtures/README.md), a deterministic clock and scripted latency, empty ledgers, partial trees, slow siblings, busy peers and coverage loss. Record per-mode request starts, wire bytes, useful bytes, state overhead, discarded work, completions, fallback requests, queue peaks, time yielding and time without eligible coverage. Attribute each durable commit once, including mixed pack plus ordinary completion.

**Exit** — Reproduce ordinary behavior with both options absent. Reconcile totals against `xrplite_history_committed_total`. No live, bootstrap, join, repair, queued or rejected body counts as optional throughput. Keep labels bounded and omit addresses, identities and captures.

### BF2. Introduce shared bounded scheduling

Refactor [worker selection](../src/node/sync/worker.rs) and the history batch owner around the common contract. Give accelerated modes a rolling window of at most three candidate bodies, starting at one. Refill a freed position when its predecessor is known and budgets permit. Retain useful suffixes briefly without blocking the ready prefix. Remove the fixed post-success sleep only in these modes. Preserve adaptive failure backoff, shutdown responsiveness and ordinary dispatch limits. Keep the baseline scheduler selectable for comparison.

Start with a proposed 32 MiB aggregate staging budget including decoded candidates and indexes. Account separately for transport buffers, decoder workspace and thread stacks under the process limit. Reserve before allocating, cap object counts and expiry, and decline work that cannot fit. An archive segment may require its own measured bounded workspace in BF10.

**Exit** — Deterministic tests prove no duplicate ownership, no reorder across gaps, bounded stale work, prompt preemption and no catch-up burst after idle. Run a local continuously fed synthetic source through the real commit gate to isolate the scheduler ceiling.

### BF3. Pin and decode the fetch-pack wire format offline

Pin the [xrpld 3.5.0 schema](https://github.com/XRPLF/xrpld/blob/fc46e966d221aea0b78d9d3088c5c0be4151b79f/include/xrpl/proto/xrpl.proto#L208-L236), [sender](https://github.com/XRPLF/xrpld/blob/fc46e966d221aea0b78d9d3088c5c0be4151b79f/src/xrpld/app/ledger/detail/LedgerMaster.cpp#L2202-L2320), prefix and SHAMap serializers, licenses, file hashes and fixture transformations. Generate independent test vectors with the reference implementation from public or synthetic inputs. Keep raw network traffic out of the repository.

Encode `mtGET_OBJECTS` (42), `TMGetObjectByHash`, `otFETCH_PACK` (6), `query=true`, child hash. Accept only a matching `query=false` reply on the requesting session before expiry. Parse indexed objects with bounded borrowed slices. Preserve the [wire](../src/node/network/wire.rs) 8 MiB frame and session limits. The upstream 512-object target is checked after a ledger. State differences can push a pack beyond the generic 4,096-repeat limit. Use a dedicated bounded reader without relaxing shared parsing. Reject oversized replies safely.

**Exit** — Reference vectors round-trip. Negative cases cover malformed lengths and varints, duplicate singleton fields, inconsistent object hashes or sequence claims, unknown types, truncation, unsolicited and late replies, wrong child and excess work. No network dispatch yet.

### BF4. Verify complete pack bodies

Decode prefixed node-store objects separately from ordinary wire nodes. Verify each used object's SHA-512Half against its key. Parse `LWR\0` plus the 118-byte header, `MIN\0` plus sixteen hashes, and `SND\0` plus length-prefixed transaction and metadata followed by the transaction ID. Discard account-state leaves and count their cost. Inner nodes can belong to either tree. Traverse only nodes reachable from a linked header's transaction root.

Reuse [transaction traversal and checking](../src/node/sync/acquire.rs) through a checked node adapter. Enforce depth, branch position, ID, canonical encoding, uniqueness, completeness and root equality. Only a zero root permits an empty set. A pack can supply multiple descending ledgers. Stop admission at the first missing or invalid link and bound all retained data.

**Exit** — Match every byte and independently expected root for fixtures 109037289 and 109053423, then pass empty, multi-ledger, reordered, state-heavy, missing-branch, forged-leaf, wrong-parent and conflicting-duplicate cases. This stage admits only complete bodies in local tests.

### BF5. Add paced session integration and ordinary fallback

Follow [xrpld peer selection](https://github.com/XRPLF/xrpld/blob/fc46e966d221aea0b78d9d3088c5c0be4151b79f/src/xrpld/app/ledger/detail/LedgerMaster.cpp#L756-L802). Pick one healthy warm history route with recent advertised coverage of both N and N+1, considering latency, cooldown and concentration. Skip packs when coverage is uncertain. Add the proposed opt-in switch to config validation, examples and diagnostics.

[Session::send](../src/node/network/wire.rs) currently paces type 31. Charge pack requests to the same process-wide 85 ms and socket 125 ms history pacing and counters. Add stricter heavy-request spacing, per-IP cooldown across reconnects and aggregate byte limits. Start with one outstanding pack per process and no burst credit. Calibrate the heavy limit on controlled senders before any public use. Keep pings and evidence processing responsive while waiting.

**Exit** — Simulate silent refusal, overload, socket rotation, expired requests and live arrival. Suppress duplicate ordinary work only for a bounded wait. On timeout, apply jittered cooldown and resume the ordinary path when permitted. No extra sessions, peer rotation to evade limits or immediate pack retries.

### BF6. Recover partial packs and measure sender cost

Use a verified header and exact reachable cached nodes to request only missing `liTX_NODE` branches via the ordinary path. Bound rounds and bytes, drop stale fragments and keep this cache separate from live acquisition. A missing header requires ordinary acquisition. Track complete packs, partial salvage, unused state bytes and actual requests per committed body.

Compare ordinary, complete-pack and partial-reuse modes over identical ranges on a controlled xrpld sender. Measure sender CPU, storage reads, egress, latency and refusals as well as client throughput, per-peer concentration and peak rates. [xrpld classifies pack construction as heavy work](https://github.com/XRPLF/xrpld/blob/fc46e966d221aea0b78d9d3088c5c0be4151b79f/src/xrpld/overlay/detail/PeerImp.cpp#L3924-L3964). Count every failed and supplemental request.

Use the measured fraction of time eligible to dispatch, `a`, and all historical request starts per durable optional commit, `q`, to bound peer throughput by `a / (0.085 × q)`. With 75% availability, 10/s needs at most 0.882 starts per commit even before stricter heavy-request limits. A pack averaging one complete ledger per request would already miss that target. Measure how often several complete predecessors arrive together before investing in a wider window.

**Exit** — Retain the peer optimization only where it improves useful rate at matched or lower sender load. If cost rises, coverage disappears at depth or sender evidence is unavailable, report the limitation and keep packs disabled for public use. Proceed independently with XRPLA.

## Phase B — optional XRPLA acceleration

### BF7. Add a source policy and failure controls

Add the proposed `[xrpla]` configuration, offline validation, operator guidance and a single provider budget shared across reconnects and transport changes. Follow [existing endpoint controls](../src/node/network/fallback.rs) for public-only resolution, pinned connection addresses, certificate and hostname checks, bounded responses and no redirects. Reject credentials in URLs. Never log endpoints or raw payloads. Apply explicit request, compressed and expanded byte, time and memory limits to discovery, retries and data reads alike.

Distinguish unsupported ranges, transient failures, HTTP 429/503, WebSocket overload, authentication or access denial, and corrupt data. Honor Retry-After, use bounded exponential backoff with jitter and stop repeated attempts on denied access. Disable an inconsistent provider pending investigation. Preserve independent peer budgets and avoid polling an uncovered target on every scheduling pass.

**Exit** — Mock DNS, TLS, timeouts, redirects, oversized responses, reconnect storms, denied access and source loss. Prove absence of configuration produces zero provider traffic. An unavailable provider cannot block live acquisition or mandatory recovery.

### BF8. Implement the persistent binary ledger API

The [low-rate compatibility checks](backfill-research.md#xrpla-public-test-service-check) found working HTTPS and WSS responses including one ledger 360,000 behind the reported tip. They established neither sustained capacity nor bulk permission.

Reuse one HTTPS agent initially, then one persistent WSS session as an alternative. Start with one request outstanding. Correlate IDs and deadlines strictly, reject unexpected stream messages as responses, and use limited freshness and coverage hints from `server_info`. Request an exact numeric sequence with API v2 `ledger`, `transactions=true`, `expand=true`, `binary=true`. Reuse [binary ingestion](../src/ingest/mod.rs) and its network and envelope checks, then require the locally expected hash and full child verification.

**Exit** — Compare HTTPS and WSS results against identical fixtures. Test wrong network, false validation, stale ranges, missing metadata, mismatched IDs, wrong sequence or hash, reconnect and overlapping peer recovery. Show an ordinary peer can bridge an uncovered recent tail and hand off to the archive at the exact next target.

### BF9. Establish the RPC capacity limit

On a local mock with representative response sizes and delays, measure connection reuse, decoding and commit overlap. Compute the required rate from observed availability. At 75% dispatch availability, 10/s requires at least 13.33 successful one-ledger replies per active second before retries. At 200 ms per reply, one outstanding request can deliver at most 5/s even continuously. Never multiply connections or switch between HTTPS and WSS to escape a provider ceiling.

**Exit** — Document the measured ceiling and provider allowance separately. Only consider bounded pipelining under an explicit allowance and within the shared window. If RPC cannot supply the rate, retain it for permitted selective recovery. Do not run bulk trials against the public test service.

### BF10. Build an offline XRPLA segment reader

Use the [pinned publication specification](https://github.com/first-ledger/xrpla/blob/e87e975f4ddbde89012d7f7f26d72d3c275c5ad6/docs/PUBLICATION.md#L9-L62) and [Challenger reader](https://github.com/LJ-XRPL/challenger/blob/582075ef61c444d25abfeba0f28df6d7351f5cbc/crates/challenger-archive/src/xrpla.rs#L918-L983) as independent references. Pin codec versions, hashes, fixture provenance and licenses before implementing in the existing Rust package. Review dependency and resource costs before adding decompression.

Verify signed catalog generations with an independently supplied Ed25519 key, enforce format, chain continuity and rollback protection, and check directory and segment digests before decompression. Bound compressed size, expanded size, decoder window, record count, offsets and CPU. Reject unsupported recipes and malformed or trailing records. Decode XRPP directories and XRPH segments to headers and binary transaction/metadata pairs, skipping state patches safely. No snapshot or full state import.

Decode a bounded segment once, index its records and serve them backwards from the exact guarded target, even if the target lies mid-segment. Keep at most one bounded segment workspace plus the common candidate window. Reject segments exceeding the measured cap. Revalidate all ledger links and transaction sets independently.

**Exit** — Cross-check synthetic and permitted real samples against an independent decoder. Include overlapping starts, tail fragments, piece boundaries, wrong signatures, rollback, hash mismatch, corrupt offsets, decompression bombs, missing records and shutdown mid-segment. If real samples are unavailable, mark interoperability unverified.

### BF11. Add selective archive reads when access is available

The earlier catalog request returned HTTP 403. The working RPC service does not establish archive access. Develop against a local fixture server. Require an authorized catalog location, key, usage terms and rate limits before external qualification.

Resolve a pinned generation, locate the covering bundle, piece or recent fragment and read only its directory and needed segments. Enforce approved origins and exact HTTP 206 ranges, Content-Range, lengths and object consistency. Abort unexpected full-file responses before buffering. Refresh a retired generation with bounded retries, never mix generations, and persist the verified generation high-water mark separately from ledger trust. Missing recent coverage falls back to normal paced acquisition until overlap.

**Exit** — Simulate rollover, stale pointers, fragment retirement, HTTP 200/403/416/429, interrupted reads and restart. Demonstrate identical guarded coverage with the provider removed midway. If access remains unavailable, leave external archive mode disabled and qualify the other paths separately.

## Phase C — BF12. Qualification and release decision

Run the [offline checks and independent comparisons](testing.md), including fixture hashes, parser regressions, simulated congestion, long index retention and interruption at each existing body, directory, journal and guard boundary. Test source switches and restart with a legitimately anchored disposable store. Verify replay, hash and sequence lookup, transaction lookup, continuous coverage and absence semantics against an ordinary fill. Repeat with unavailable sources and disabled acceleration.

| Trial | Workload and pass decision |
|---|---|
| Local capacity | Same linked bodies and storage durability at 2, 5 and 10/s on the target filesystem. Record CPU, memory, queue peaks, lock wait, sync latency and physical reads and writes separately. Stay within 5 GiB and two CPUs, including the growing index and decoder. |
| Controlled sender | Compare ordinary, pack-only acceleration, XRPLA RPC, segment reads and combined fallback. Repeat near tip and at depth. Stop acceleration on pressure, rising timeouts, refusals, overload or live regression. Report a blocked test separately from a pass. |
| Paired live | Alternate three live-only and three loaded one-hour windows per candidate with comparable RPC traffic, backlog and an independent colocated xrpld observer. Apply [M27 thresholds](testing.md#backfill-qualification) to both. Use the reference solely for comparison. |
| Full cold fill | Start fresh for each qualifying mode. Record startup to validated tip, to 360,000 count and to both retention floors. Check continuous progress, deepest coverage, outage recovery and sustained rate while backlogged. Report restarted runs separately. |
| Stretch | Only after all 10/s gates pass, repeat at 15/s on a provisioned source with sufficient capacity and no added public peer pressure. |

Measure durable optional commits divided by total elapsed backlogged wall time, including zero-progress intervals. Report the worst minute, five-minute rates, retries, source transitions, useful and discarded bytes, stalls and peak sender load. Plot durable rate and cumulative coverage against paired tip delay and availability on the same timeline.

Require matched close delay median ≤200 ms, p95 ≤750 ms, p99 ≤2 s, same tip ≥95%, fresh availability ≥99.9%, at most one ledger behind ≥99.9%, matched stream coverage ≥99.9%, zero conflicting identities and loaded p95 increase ≤250 ms. [Earlier live trials missed gates](m27.md). A small incremental delay cannot compensate for a failing baseline.

Publish separate verdicts for autonomy, pack efficiency, XRPLA compatibility, sustained speed and live safety. Keep unqualified paths opt-in or disabled. No deployment, private host traffic, public load test or increase in public limits is authorized by this plan.
