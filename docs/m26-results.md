# M26 engineering results, 17 December 2026

## Baseline on the existing host

The operator authorized read-only comparisons against an existing XRPLite 0.1.0 and xrpld 3.5.0. The remote XRPLite had none of the new direct publication metrics. No software or settings were deployed. These are four separate short diagnostics, all **before** the changes could be evaluated on the host. No raw captures or endpoint identifiers are needed to reproduce the procedure.

| 120 s window | Healthy paired polls | Sequence lag 0 / 1 / 2 | Optional commits | Durable history/s | Matched WebSocket events | Arrival delay median / p95 |
|---|---:|---:|---:|---:|---:|---:|
| HTTP only | 119 | 83 / 33 / 3 | 131 | 1.101 | Not sampled | — |
| Reference WebSocket unreachable | 119 | 80 / 32 / 7 | 114 | 0.958 | No reference events | — |
| Both streams | 118 | 86 / 30 / 2 | 131 | 1.101 | 27 / 31 | 858 / 4,860 ms |
| Both streams plus resources | 119 | 93 / 24 / 2 | 145 | 1.219 | 26 / 30 | 895 / 4,892 ms |

Each window included 120 scheduled one-second HTTP polls. All 480 reference polls were healthy. Four local polls were unavailable and one additional pair exceeded 100 ms skew. There were 461 comparable observations at most one ledger behind out of 480 scheduled opportunities. The two successful dual-stream runs each had two local stream interruptions. Four reference closes in each run lacked a matching local notification, so the delay distributions are conditional on successful matches. Both p95 and coverage missed the [proposed criteria](sync-performance-plan.md#2-define-success-before-tuning). A future header timestamp is one possible cause of a transient wait. The measurements cannot establish which events triggered disconnections.

In the final window the nodes reported ages of 5 s and 3 s at the median. Using header close times on the same observer clock gave 5.330 s and 4.332 s. The median paired difference was zero. Compare matched arrivals and coverage alongside age. Do not use the HTTP round trip as the time at which the reference reached consensus.

The four metrics intervals covered 475.914 seconds in total, with 521 durable optional commits, 22 failed batches and no join or repair commits. The resulting rate was about 1.095/s. The final interval used 329 observed history exchanges for 145 commits, including speculative work and boundary effects. Nine samples showed a peak RSS of 80.1 MiB and peak sampled CPU of 99 millicores. The visible limits were 8 GiB and 2,000 millicores. Process I/O counters increased by 1,748,992 bytes read and 32,149,504 bytes written.

## Local changes and limits

* The [paired observer](testing.md#paired-mainnet-measurements-m266) and [direct publication metrics](rpc-api.md#live-publication-timing) separate RPC delay, stream delivery, support, retries, acquisition and persistence. Correlated per-ledger phase attribution on a running instrumented node is still outstanding.
* The idle writer now receives a coalesced signal on preliminary support. An offline regression reused checked parent nodes across a route change without requesting them again. A changed root and corrupted cache failed verification. Network budgets and single sequential failover remain unchanged.
* A verified tip up to five seconds ahead of the clock now defers existing notifications without advancing the cursor. New subscriptions and latest reads still require a fresh tip. Recheck stream coverage on a rebuilt node.
* Strict differential comparison found a missing top-level compact transaction ID on expanded ledger rows. A 190-row sample matched in binary and expanded form after isolating this one discrepancy. An independent 192-row reference sample matched the metadata-derived calculation. Local tests cover all four binary/JSON and API version combinations using 83 rows in hash order. The live comparison against the updated executable remains outstanding. The comparison tool still checks the full response projection.
* Two local macOS [ordered fill experiments](testing.md#ordered-history-capacity-m269) measured 58.50 and 54.52 writes/s, with p95 service times of 19.89 and 21.06 ms. Each wrote 256 synthetic bodies with 34,165,632 logical payload bytes. Separate verified reads measured 4,125 and 3,595 bodies/s and could use filesystem cache. No deployment-volume performance or peer throughput is implied.
* The [offline bundle experiment](history-bundles.md) checks independent Python and Rust agreement. There is no authorized bulk source. Online ingestion, provider pacing, a bulk memory controller and full-window qualification remain open. The current overlay needs at least two requests per nonempty ledger and has an 85 ms shared history spacing. Even ignoring batch sleeps this caps that workload at 5.88/s. Keep the public limits in place. Neither 10/s nor 15/s has been demonstrated.

## Next qualification

After an authorized rebuild and rollout, verify both versions and the optional-history flag. Use the existing guarded store with a single owner. Run the paired procedure for alternating one-hour live-only and normal windows with comparable RPC traffic. Confirm the strict transaction comparison, p95, missed notifications, recovery time, host pressure and request costs before changing route lifetimes or scheduling more work. Verify the ordered fill benchmark on disposable storage on the target Linux volume. Any high-rate trial requires a separate approved history supply, provider limits and the staged controls in the [implementation plan](sync-performance-plan.md). The comparison node has no role in publication or bulk delivery.
