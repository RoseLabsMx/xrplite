# Backfill implementation and qualification

**Release decision — experimental, disabled by default.** The [three-phase plan](backfill-implementation-plan.md) has local implementations and test tools. The 10/s live target and peer safety remain unqualified. No external bulk provider was provisioned. No public load trial, host deployment or push took place.

## A. Autonomous peer history

BF1–BF6 add source accounting, an exact-child staging window, a bounded type 42 decoder, complete transaction-tree reconstruction and one ordinary missing-branch supplement. The ordinary scheduler and inline behavior remain available. The worker checks provider availability for the target, uses only warm peers advertising the target and child for pack work, and shares existing overlay pacing. It rechecks the target after I/O and the child under the commit locks.

The controlled experiment permits at most one pack per minute across the history worker and one per IP per five minutes. A pack can stage at most three bodies. Even three complete bodies every minute contribute only 0.05/s from packs at this limit. The limit is deliberately conservative until sender cost can be measured. The existing 750 ms ordinary batch delay still applies to ordinary work. No improvement to public network throughput has been demonstrated.

The synthetic pack tests used real ledger bodies with 83 and 189 transactions. Both matched the pinned roots and exact transaction and metadata pairs. Removing a leaf from each required exactly one supplemental branch lookup. A malformed response, duplicate object or wrong expected parent failed verification. Pending candidates survive a brief live interruption and expire after ten seconds. A real xrpld sender is still needed to measure CPU, physical reads, egress, timeouts, repeated refusals and concentration at matching load.

## B. Optional provider

BF7–BF11 introduced a single-flight provider. BF14–BF19 replaced operator budgets with automatic pacing and bounded overlap in archive mode. No endpoint is enabled by default. Choose binary HTTPS or WSS RPC, or signed Mainnet XRPP v1 containers carrying XRPH v2 segments. See [operator settings](configuration.md#optional-xrpla-provider).

* The node requests the exact missing RPC sequence directly. It uses reply errors for availability and performs no additional discovery polling. Local fixture tests cover both response envelopes. A short serial mock at 200 ms simulated response time verified about 4.9 bodies/s before storage.
* The archive reader checks Ed25519 signatures, generation continuity across restarts, piece and fragment directories, bounded HTTP ranges, compressed frames and canonical record digests. It decodes one bounded segment into volatile memory. Only the current predecessor enters the commit path. Live demand interrupts decoding at checkpoints. Archive transport workers return bounded results to the history lane. RPC requests remain synchronous.
* Both paths preserve the existing trust and durability policy. No transaction execution, state import, inferred historical votes or direct database writes from a provider were added.

The pinned XRPLA Python encoder produced temporary segments from two public transaction fixtures. Both passed the Rust byte comparisons. Catalog, rollover and HTTP framing tests used synthetic inputs. The earlier public RPC checks did not exercise this new persistent client. An initial catalog request returned HTTP 403. A later metadata-only check retrieved generation 5092 and verified the digest and signature. Provider retention, sustained delivery, failure behavior and permitted limits remain unqualified.

## C. Local qualification

The following measurements used the macOS development host, release mode and disposable stores. The [differential driver](../tools/check_xrph.py) created a synthetic 101-ledger segment in seven pages. Each run decoded the complete segment, seeded one child and filled a descending prefix through the durable storage path. Each iteration slept for the remainder of its requested interval. The paced column includes scheduler oversleep. The final column includes initial decode and store seeding.

| Requested fills/s | Durable fills | Decode | Fill p95 | Paced fills/s | Including setup |
|---:|---:|---:|---:|---:|---:|
| 2 | 20 | 64.5 ms | 21.85 ms | 1.984 | 1.970 |
| 5 | 50 | 102.9 ms | 59.97 ms | 4.903 | 4.852 |
| 10 | 100 | 63.4 ms | 20.62 ms | 9.622 | 9.559 |

The 10/s run fell short. These brief paced trials do not measure maximum capacity. A separate unpaced local storage test yielded 59.01 durable fills/s and 3,379.68 verified readbacks/s. Repeated bodies compress unusually well and readback may hit the filesystem cache. Neither test measures source throughput, live contention or production filesystem behavior.

The release test suite, additional storage and interruption checks, retained-index test, signature checks, fixture checksums, reference catalog comparison, independent quorum comparison, Python tests, formatting and Clippy passed. The local configuration passed. The Linux deployment sample passed with its database path redirected to a private test directory. macOS rejects the original /var symlink under the existing path policy. The Docker image was not built.

### BF21 automatic archive trial

Three local runs of the [signed fixture trial](testing.md#automatic-archive-qualification) on macOS committed 100 ledger bodies each. All three issued six requests, received 578,899 bytes and prefetched the older segment. The first took 6.144 seconds (16.28/s) with 21.36 ms p95 fill time. The second took 6.068 seconds (16.48/s) with 18.87 ms p95. The final build took 6.044 seconds (16.55/s) with 19.05 ms p95. The older fixed-spacing 10/s test again missed its target, reaching 9.62/s in the final run.

The local mock uses repeated transaction sets, about 5.7 KiB per ledger, simulated delay and a seeded synthetic child. The rate measures a short run through the provider and durable fill path without live competition. The overlap trial separately confirmed ordered handling of a faster second reply and rejection of invalid segment data. Actual deployment throughput, congestion behavior and tip parity remain open.

### Remaining qualification

1. Use a controlled xrpld sender before increasing pack use. Measure matched sender work and verify whether deep coverage is available. Keep all current public budgets.
2. Use a permitted provider for an end-to-end test. Exercise partial replies, outages, retirement, restart and the newest uncovered tail with the production client. Check the two-core, 5 GiB envelope including decompression and index growth. Record physical reads and writes independently on the target volume.
3. Run three paired one-hour windows per mode with backlog, comparable RPC traffic and the independent observer. Apply [live and speed gates](testing.md#paired-speed-gate-and-timeline). A live graph requires paired observations of this binary. No earlier host observations were substituted.
4. Measure cold startup through both retention floors. Record zero-progress intervals and whether the autonomous path completes in 24 hours. Only consider the 15/s trial after 10/s passes and the provider confirms capacity.

To roll back, disable fetch packs, omit the provider section and restart. Existing guarded history remains readable. Setting `optional_history=false` suppresses optional work while preserving mandatory joins and repairs.
