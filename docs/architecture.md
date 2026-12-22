# Architecture

One executable owns the node. The library exposes reusable header, transaction, signature, quorum, proof and protocol checks without starting services. The executable also provides bounded inspection commands. Run `xrplite --help` for the command list.

```text
Signed lists ───┐
Peer votes ─────┴─→ evidence collector ─→ eligible ledger candidates
                                                 ↓
Peer headers, proofs and transaction sets ─→ verification
                                                 ↓
                                     guarded storage ─→ read-only RPC
```

| Source | Responsibility |
|---|---|
| `src/evidence`, `src/quorum` | Signatures, delegation history, vote policy and state witnesses |
| `src/protocol`, `src/header.rs`, `src/transaction.rs` | Wire structures, amendments, ledger hashing and transaction trees |
| `src/ingest`, `src/body.rs` | Untrusted JSON comparisons and bounded binary bodies |
| `src/node/network` | Outbound overlay, signed TLS sessions and optional fallback transport |
| `src/node/sync` | Vote collection, acquisition, history scheduling and the single writer |
| `src/node/storage` | Evidence replay, body segments, lookup indexes and repair |
| `src/node/rpc`, `src/node/telemetry` | Read-only requests, subscriptions, logs and metrics |
| `src/node/upstream.rs` | Independent [xrpld release warnings](amendments.md). No path to admission or automatic update. |
| `src/node/config.rs`, `policy.rs`, `publisher.rs` | Configuration, policy binding and list refresh |

The collector continues to observe votes during network acquisition. The writer rechecks support under the current policy before committing. The server reads only complete ranges. Telemetry never supplies evidence. The [storage guide](storage.md) describes recovery and the [verification guide](verification.md) describes scheduling.

Offline quorum comparisons can use separately supplied checkpoints and dated history. Their results cannot be imported as autonomous service state.

When new unique votes reach the parent-only threshold or preliminary support, the collector signals the single writer through a capacity-one nonblocking channel. Only the idle maintenance wait (up to 100 ms) is interruptible by this hint. The writer drains pending signals under the collector lock before selecting work. It re-evaluates all existing trust, priority, expiry and acquisition rules. No signal shortens a retry or carries authority.

If a pending idle proof or eligible candidate request is waiting for the session's pacing interval, the writer limits its maintenance sleep to the remaining interval. The next selection checks eligibility again. The transport still enforces 125 ms between requests on the session. If there is no pending opportunity the normal sleep applies, even on an idle socket with an expired pacing deadline.

The live writer owns the verified parent-path node cache across socket changes. By default it retains only the nodes used by the last successful pair of Negative UNL and Amendments paths (at most 65 nodes per path) and one authenticated base state root. Immediately after a direct publication, a local-only walk tries to prepare the next parent registry. Missing branches wait for the existing network probe gate. Each lookup starts from the requested state root and follows authenticated child hashes. Invalid walks clear the cache. After an ordinary network timeout the writer rehashes and retains only the two path prefixes reachable from the exact parent root, up to 65 nodes per path. The next eligible attempt starts at the root and must complete and compare both paths. The writer drops this cache before gap acquisition, repair or a suspended admission cycle. Repeated proof checks and final admission still use the exact parent, current membership and amendment policy.

With `low_latency=true` or the legacy `idle_proofs=true`, a directly published tip can also start up to four paced state requests within 1.5 seconds after unlocking on the existing live session. Each has the 750 ms speculative deadline. Only hashes on the two paths from that committed root can enter the cache, at most eight additional nodes. A failed speculative reply contributes nothing. A failed round retires the socket and pauses idle proof requests on that endpoint for 30 seconds. Previously checked nodes remain available for the ordinary walk. The pause does not trigger a retry or block required work. After normal cooldown, cold live selection prefers a healthy route over a recovering one with comparable coverage. The writer rechecks current coverage, trust, pending work and route pacing between rounds. A live selection, join, repair, suspension or failed round cancels preparation. Preparing proofs has no authority to select or publish a successor. The normal vote, clock, proof, amendment and commitment checks still run.
