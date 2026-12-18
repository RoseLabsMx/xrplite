# Faster verified backfill for XRPLite

Research against XRPLite `f2a4e36` and the repository's [xrpld 3.5.0 reference](https://github.com/XRPLF/xrpld/tree/fc46e966d221aea0b78d9d3088c5c0be4151b79f). Proposals below leave the running system unchanged.

## Decision

**Optimize the first installation for one operator using ordinary XRPL peers.** No other XRPLite instance is assumed. First test an authenticated rolling window and measure whether public peers can supply a full day’s target responsibly. Keep the 10/s goal and conditional 15/s stretch goal. A second XRPLite installation or an operator-run publishing service is unnecessary for this design.

For optional acceleration, investigate a bounded reader for an existing XRPL archive before designing a new distribution network. First Ledger's XRPLA is a concrete lead. Challenger already contains a reader that reconstructs binary ledger records from this format. The direct catalog request here returned HTTP 403, so availability, recent coverage, permitted rates and compatibility remain unverified. No bulk source has been authorized for testing. XLHB remains useful as a local fixture or portable export format. The comparison server stays outside the data path.

### XRPLA public test service check

On 18 December 2026 UTC, the HTTPS and secure WebSocket test services both reported XRPLA 0.5.1, Mainnet, state `full` and range 32,570–109,062,456. A ledger subscription started at 109,062,467 and delivered consecutive closes 109,062,468 and 109,062,469. These are service observations. The range has not been independently verified in full.

* Binary expanded API v2 returned ledger 108,702,456, exactly 360,000 below the initial reported tip. XRPLite’s release `compare` command accepted the response over both transports with the same header hash and 97 transactions. The independent Python checker also recomputed the header hash, transaction IDs and transaction root.
* For 109,037,289 over HTTPS and 109,053,423 over secure WebSocket, the Python checks passed and the headers and all 83 and 189 raw transaction/metadata pairs matched the pinned fixtures byte for byte.
* Both transports reach the same provider. The deep result remains unanchored until verified against a locally guarded child. No data was imported. A working ledger API does not resolve the separate catalog HTTP 403, establish a bulk allowance or demonstrate sustained delivery at 10/s.

### What the measurements actually say

| Observation | Result | Interpretation |
|---|---:|---|
| [Earlier Linux diagnostics](m26-results.md) | 521 optional commits in 475.914 s | About 1.095/s across four windows |
| [M27 local run with history](m27.md#concurrent-history-qualification) | 1.247/s, 29 failed batches, 27 busy errors | Failures and time spent yielding matter |
| Earlier deep-target diagnostic | 0 commits in 600 s, 0 advertised sources, 18 failed batches | Test availability at depth separately from speed near the tip |
| M28 local smoke test | 55 commits in about 59 s, 130 completed peer exchanges, 0 failed batches | 0.933/s and 2.36 exchanges per commit over this short interval |
| New offline fill test on arm64 macOS | 57.07 writes/s, median 17.04 ms, p95 19.04 ms, max 24.72 ms | Includes ordered admission, body sync, index, journal and guard on disposable storage |
| Separate verified read pass | 3,384.64 bodies/s | May be cache-assisted. No inference about physical reads on Linux |

These runs differ in machine, history depth, peer population, workload and version. They do not measure a causal gain from any particular change. The offline test uses 256 synthetic linked headers, alternating two real body fixtures, with 34,165,632 logical body bytes. The initial child has no signed admission. The test explicitly checks that reopening rejects that synthetic history. It excludes competing RPC, network, vote and live work. Reproduce with the [ordered fill test](testing.md#ordered-history-capacity-m269) on the intended filesystem.

## Why adding threads or peers cannot deliver the target

[The worker](../src/node/sync/worker/history.rs) warms from one to three slots, joins results in order and sleeps at least 750 ms after a normal batch. A successful prefix can commit before a slow suffix, but the next batch waits for that suffix. An observer offer can reduce the batch to one and wait up to 175 ms for a claim. An unclaimed offer still sends only one job on that round. Provider counts include recent advertisements, potentially from unavailable routes. See [route ranking](../src/node/network/peer.rs) and [width selection](../src/node/sync/worker.rs).

[Session pacing](../src/node/network/wire.rs) spaces historical starts by 85 ms across the process and 125 ms on a socket. [Ordinary acquisition](../src/node/sync/acquire.rs) obtains a base and then requests missing transaction nodes. A zero root needs no tree request. Large trees can take several. Calculations below assume backlogged, nonempty typical bodies and no bulk input.

| Model | Optimistic ceiling |
|---|---:|
| Three bodies, only the 750 ms sleep counted | 4.00/s |
| Three bodies, six starts, five 85 ms gaps, zero final response and commit time, then sleep | 2.55/s |
| Same example with 130 ms last reply and 17 ms last commit | 2.27/s |
| Continuous scheduling, two starts per body, no other work | 5.88/s |
| Continuous scheduling, 130/55 starts per body, no other work | 4.98/s |
| Continuous scheduling, same mix, 25% of dispatch time unavailable | 3.73/s |

The six-start examples assume every round fetches three fresh bodies with no cache carryover. They illustrate the barrier cost. The last three rows are hypothetical upper bounds after redesign. A 130 ms reply is illustrative. Delays and commit times overlap in production. The observed exchange ratio includes interval boundaries and is not a protocol constant.

For a continuously fed pipeline, let `a` be the fraction of time allowed to issue work and `q` total historical request starts per durable optional commit, including failures, proof fetches and waste. The request limit alone gives `rate ≤ a / (0.085 × q)`. Joins and repairs also consume the shared budget. Ten needs `q ≤ 1.176 × a`. Fifteen needs `q ≤ 0.784 × a`, impossible with a one-ledger-per-request design. The spacing is a safety ceiling. Filling every available slot would increase actual load substantially over the observed 2.2 exchanges/s.

## Can one node fill the window in a day?

Starting with a fresh tip and negligible existing history, 360,000 historical downloads alone require 4.167/s for 24 hours. Live arrivals add about 24,000 ledgers per day at a 3.6-second mean interval. This reduces the required historical rate to roughly **3.89/s**. Aim for at least 4/s with margin and verify actual age. XRPLite also requires more than 15 days of elapsed history and protects two successors. At 3 seconds per ledger, 15 days spans about 432,000 ledgers and the one-day requirement rises to about **4.67/s**. A configured 360,000 count alone does not establish equivalent coverage.

Using the short sample's 130/55 exchange ratio, 4/s would consume about 9.45 starts/s. That uses 80% of the entire 85 ms budget, over four times the short trial's actual average. At 25% unavailable time even ideal continuous issuance at that mix falls short. A rate within the limiter can still be impolite. Compare useful bytes, peak load, per-peer concentration, refusals and timeouts at equal offered load before contemplating any increase.

Measure both servers from cold, or label a restart separately. Sample `server_info.complete_ledgers` at low frequency. Parse all ranges and take the contiguous interval ending at the current validated sequence. Track its lower endpoint moving down and its upper endpoint moving up separately, and check elapsed close-time span. Record startup-to-tip, tip-to-first-360,000 and time to both retention floors. A fresh validated ledger can precede completion of history by many hours. An interrupted or pre-existing store can recover coverage from disk. No source review establishes the duration of a previous installation.

## What other implementations actually do

### xrpld 3.5.0

The [default history setting](https://github.com/XRPLF/xrpld/blob/fc46e966d221aea0b78d9d3088c5c0be4151b79f/cfg/xrpld-example.cfg#L743-L756) is 256. A 360,000-ledger installation has customized retention. When enabled, [online deletion](https://xrpl.org/docs/infrastructure/configuration/data-retention/configure-online-deletion) must allow the chosen history. It is distinct from the acquisition policy.

1. [LedgerMaster::doAdvance and fetchForHistory](https://github.com/XRPLF/xrpld/blob/fc46e966d221aea0b78d9d3088c5c0be4151b79f/src/xrpld/app/ledger/detail/LedgerMaster.cpp#L1875-L2058) prioritize publishing. When current and under load limits they select the closest missing predecessor, resolve its expected hash and check local storage. On a miss they start inbound acquisition, conditionally request a fetch pack and prefetch older hashes. The [configured window](https://github.com/XRPLF/xrpld/blob/fc46e966d221aea0b78d9d3088c5c0be4151b79f/src/xrpld/core/detail/Config.cpp#L113-L132) spans 2, 3, 4, 5 or 8 sequences by node size. This includes the missing ledger. [Acquisitions are deduplicated by hash](https://github.com/XRPLF/xrpld/blob/fc46e966d221aea0b78d9d3088c5c0be4151b79f/src/xrpld/app/ledger/detail/InboundLedgers.cpp#L73-L123).
2. [Peer selection](https://github.com/XRPLF/xrpld/blob/fc46e966d221aea0b78d9d3088c5c0be4151b79f/src/xrpld/app/ledger/detail/LedgerMaster.cpp#L756-L802) favors a low-latency peer advertising both the missing ledger and its child. [Historical acquisition](https://github.com/XRPLF/xrpld/blob/fc46e966d221aea0b78d9d3088c5c0be4151b79f/src/xrpld/app/ledger/detail/InboundLedger.cpp#L443-L477) holds off immediate ordinary requests on peer addition because a pack may arrive. The receiver uses cached nodes and fetches missing data as needed.
3. The sender can provide the parent header, state differences relative to the child and transaction tree nodes. Shared unchanged state is reused. The pack can continue into earlier ledgers. This is a major part of the default historical path, distinct from the optional replay feature. It deserves a controlled comparison. XRPLite can use the header and transaction nodes, but the standard pack also makes the sender prepare state data XRPLite would discard.
4. The [save path](https://github.com/XRPLF/xrpld/blob/fc46e966d221aea0b78d9d3088c5c0be4151b79f/src/xrpld/app/ledger/detail/LedgerPersistence.cpp#L51-L93) can queue a historical SQL save. [setFullLedger](https://github.com/XRPLF/xrpld/blob/fc46e966d221aea0b78d9d3088c5c0be4151b79f/src/xrpld/app/ledger/detail/LedgerMaster.cpp#L858-L891) records coverage after scheduling persistence. [tryFill](https://github.com/XRPLF/xrpld/blob/fc46e966d221aea0b78d9d3088c5c0be4151b79f/src/xrpld/app/ledger/detail/LedgerMaster.cpp#L682-L751) can recover already-stored ranges. Compare externally visible coverage and XRPLite durable commits as separate measures.

**Execution decision.** [Transaction execution](https://xrpl.org/docs/concepts/ledgers/ledger-structure) builds a successor from the previous state and an ordered set. A newer header cannot supply the older state or its missing transaction set. The [optional replay path](https://github.com/XRPLF/xrpld/blob/fc46e966d221aea0b78d9d3088c5c0be4151b79f/src/xrpld/app/ledger/detail/LedgerMaster.cpp#L1348-L1410) addresses forward publication gaps. Replaying a historical range would first require an earlier state or equivalent witnesses, transactions and the correct historical rules. Reproducing metadata byte for byte adds a major compatibility and verification burden. Execution could help prepare a future live tip if transaction-set acquisition and state were also implemented. It does not solve descending backfill. Retain XRPLite’s read-only design.

**Fetch-pack sizing check.** Reconstructing the two fixture transaction roots and counting nonempty nodes gave 83 leaves plus 26 inner nodes and 189 leaves plus 72 inner nodes. Both trees fit the reference 512-transaction-node allowance. Count the root, then one inner node per nonempty hex prefix shared by at least two transaction IDs. The 512-object pack target is checked after each ledger. Actual state differences may dominate the response. An offline test must compare useful bytes, sender traversal work, additional requests for incomplete packs and oversized replies against ordinary traversal. Never assume one pack contains several complete ledgers or send heavy requests at the ordinary request ceiling.

### Halcyon

The [source selector](https://github.com/ilubxrp589/xrpl-validator/blob/8a37cf08bc085c92825d9d882d5fbfe12db18ebc/crates/xrpl-node/src/ledger_source.rs#L1-L35) defaults to RPC and provides a peer-only mode. Its [peer fetcher](https://github.com/ilubxrp589/xrpl-validator/blob/8a37cf08bc085c92825d9d882d5fbfe12db18ebc/crates/xrpl-node/src/peer_fetch.rs#L1-L14) gets a base and missing transaction branches. [Fast resume](https://github.com/ilubxrp589/xrpl-validator/blob/8a37cf08bc085c92825d9d882d5fbfe12db18ebc/crates/xrpl-node/src/fast_resume.rs#L1-L33) optionally uses authenticated recent hashes and bounded prefetch. Its authors report roughly 20 requests across two skip lists for a 294-ledger restart gap, compared with one header per step in a 289-ledger comparison. That speeds hash discovery. Every transaction body still needs a source. The [driver](https://github.com/ilubxrp589/xrpl-validator/blob/8a37cf08bc085c92825d9d882d5fbfe12db18ebc/crates/xrpl-node/src/peer_fetch.rs#L289-L306) uses conservative per-peer pacing. These are state catch-up and warm restart results. XRPLite already speculates by sequence, so this cannot save a header per body on its current tree-fetch path. It would help reject bad candidates earlier and enable hash-only requests.

### Challenger and XRPLA

Challenger’s [validator sync](https://github.com/LJ-XRPL/challenger/blob/582075ef61c444d25abfeba0f28df6d7351f5cbc/crates/xrpl-validator/src/sync.rs#L1109-L1161) walks to the nearest missing ancestor, pauses if behind the peer tip and limits this walk to 256 predecessors in Bonneville-only state mode. Other modes use a different lower bound. [Its peer model](https://github.com/LJ-XRPL/challenger/blob/582075ef61c444d25abfeba0f28df6d7351f5cbc/crates/xrpl-validator/src/sync/peer_model.rs#L1-L55) tracks useful responses for history separately from latency and errors. Adopt the measurements before adding a learned model.

Challenger’s separate [Lakehouse importer](https://github.com/LJ-XRPL/challenger/blob/582075ef61c444d25abfeba0f28df6d7351f5cbc/crates/challenger-archive/src/main.rs#L799-L896) reads First Ledger’s existing XRPLA publication newest ranges first. The [decoder](https://github.com/LJ-XRPL/challenger/blob/582075ef61c444d25abfeba0f28df6d7351f5cbc/crates/challenger-archive/src/xrpla.rs#L918-L983) reconstructs a header and raw transaction/metadata pairs while skipping state patches. This is direct evidence that a transaction-only adapter is technically plausible without operating a full archival server, running an execution engine or finding another XRPLite user.

[XRPLA's publication format](https://github.com/first-ledger/xrpla/blob/e87e975f4ddbde89012d7f7f26d72d3c275c5ad6/docs/PUBLICATION.md#L9-L62) permits directory and segment range reads. A proof of concept should verify a separately pinned publisher key, signed catalog and segment digests, bound decompression and allocations, support both sealed ranges and optional recent fragments, and recheck the entire transaction root and child links locally. Challenger’s inspected [catalog reader](https://github.com/LJ-XRPL/challenger/blob/582075ef61c444d25abfeba0f28df6d7351f5cbc/crates/challenger-archive/src/xrpla.rs#L21-L36) models the main ranges. Verify tail handling separately. Only request permitted data, bridge any recent gap with normal peer pacing and tolerate the source disappearing. No archive signature can authorize a ledger.

All three additional projects were inspected as source only at the linked revisions. No third-party code was run, copied into the node or used to contact a peer. No comparison of cold-fill rates among the four implementations is available.

## Options ranked by use case

| Path | Useful when | Main constraint | Recommendation |
|---|---|---|---|
| Current overlay, better selection and scheduling | First cold start, autonomous recovery | Available history and peer work | First experiment without an archive |
| Negotiated replay delta plus authenticated recent hashes | A cooperating overlay peer supports it at the target depth | Disabled by default, single-ledger service, peer traversal cost | Build an offline compatibility prototype |
| XRPLA archive segments | First cold start if accessible | Access, freshness and decoder validation | First archive feasibility test |
| Local XLHB files from an independently synced XRPLite | Reinstalls or migrations | Accumulate the first window | Optional personal cache |
| XLHB from an authorized offline xrpld archive | Faster first cold start | Snapshot coverage and export rights | Most direct source to qualify |
| Immutable XLHB over consented HTTPS | Many consumers or repeat installs | Egress agreement, availability, overlap | Reuse the local importer after qualification |
| Provisioned binary ledger API or Clio ETL export | No suitable snapshot, explicit bulk allocation | Per-ledger service load and possible missing data | Produce files offline if practical |
| Standard fetch packs | Existing xrpld peers | State traffic and heavy burden | Measure offline first |
| Generic object pulls, shared public RPC fan-out | Poor fit for transaction-only history | Unnecessary work or uncontrolled load | Exclude from the speed plan |

### 1. Improve yield without raising public limits

* Measure time in planning, waiting for live priority, observer offer, pacing, connect, base, tree rounds, ordered waits, commit, healthy sleep and error backoff. Distinguish elapsed wall time from summed concurrent times. Record requests, useful bytes, discarded bytes, session reuse, busy responses, stalls and the deepest verified success by coarse depth bucket. Keep metrics aggregate.
* Separate advertised coverage, currently eligible routes, and routes that recently returned a valid body for a similar depth. Rank the actual sequence assigned to each lane. Today a route ranked for the first ledger can receive a sequence just outside its range. Avoid optional speculative work on a known range miss. Unknown coverage warrants sparse exploration inside existing budgets. With no providers, wait for fresh evidence or a paced discovery opportunity. Never skip the missing predecessor.
* Offer a borrowed job only when a currently eligible observer can take it. Record claim, expiry and cancellation separately. On expiry re-plan once before shrinking the window. Preserve one owner per sequence and stop issuing when live work, a join or a repair becomes due.
* Test a rolling window of at most three bodies offline. A freed lane may claim the next missing sequence while another finishes. Commit in exact descending order and retain only the bounded verified suffix. Start by replacing unconditional **post-completion** sleep with a **start-to-start** budget in simulation. Preserve failure backoff, peer cooldowns and shared request spacing. Bound starts, bytes and per-peer work over longer windows using the baseline. Do not turn idle time into a burst. Compare at equal offered load before considering a live trial.
* First evaluate 1.5/s and 2/s on covered ranges. Treat 3/s as a research target subject to measured request and byte costs. A scheduling change alone cannot deliver 10/s. A high success rate at the tip says little about depth 360,000.

The [XRPL history guide](https://xrpl.org/docs/concepts/networks-and-servers/ledger-history) explains direct peer availability. The reference [fetch depth configuration](https://github.com/XRPLF/xrpld/blob/fc46e966d221aea0b78d9d3088c5c0be4151b79f/cfg/xrpld-example.cfg#L758-L770) lets operators restrict historical service separately from retention. Honor those restrictions across transports.

### 2. A native one-exchange alternative

The reference [protocol](https://github.com/XRPLF/xrpld/blob/fc46e966d221aea0b78d9d3088c5c0be4151b79f/include/xrpl/proto/xrpl.proto#L305-L341) has a proof request and a replay-delta request. The [handler](https://github.com/XRPLF/xrpld/blob/fc46e966d221aea0b78d9d3088c5c0be4151b79f/src/xrpld/app/ledger/detail/LedgerReplayMsgHandler.cpp#L208-L342) accepts one ledger hash and can return its raw header and every transaction leaf. Each leaf carries variable-length transaction and metadata bytes. Recompute the transaction ID from the transaction. This wire representation differs from the tagged nodes handled by the current SHAMap traversal.

**Use only the data retrieval part.** XRPLite must never execute the transactions. Check the exact requested hash and sequence, parse both lengths with no trailing data, reject duplicates, reconstruct the full canonical tree, and recheck the child link and local target through normal admission. Exercise empty, incomplete, oversized, wrong-network, conflicting and corrupt replies. The existing overlay parser caps frames at 8 MiB and repeated fields at 4,096. Keep fail-closed limits and a paced ordinary path for unsupported sizes. A single replay reply cannot cover every legal XRPLite body.

There are two practical barriers.

1. [Negotiation](https://github.com/XRPLF/xrpld/blob/fc46e966d221aea0b78d9d3088c5c0be4151b79f/src/xrpld/overlay/detail/Handshake.cpp#L80-L116) is bilateral and the [feature defaults off](https://github.com/XRPLF/xrpld/blob/fc46e966d221aea0b78d9d3088c5c0be4151b79f/src/xrpld/core/Config.h#L285). The [peer handler](https://github.com/XRPLF/xrpld/blob/fc46e966d221aea0b78d9d3088c5c0be4151b79f/src/xrpld/overlay/detail/PeerImp.cpp#L2216-L2258) treats disabled requests as malformed, can decline work under load and queues a transaction-map traversal. Silence in an existing handshake that never offered the feature cannot estimate adoption. Before enabling, establish reciprocal service expectations with an opt-in test peer. A capability flag is no bulk allowance.
2. The current child supplies exactly one trusted parent hash. Serial requests therefore cost at least a full round trip per ledger. At a hypothetical 150 ms per response this caps a dependent chain at 6.67/s before verification or pauses. To overlap independent work, verify a proof of the **recent** [LedgerHashes object](https://xrpl.org/docs/references/protocol/ledger-data/ledger-entry-types/ledgerhashes) against the guarded child's state root. This can identify up to 256 predecessor hashes. The [reference implementation](https://github.com/XRPLF/xrpld/blob/fc46e966d221aea0b78d9d3088c5c0be4151b79f/src/libxrpl/ledger/Ledger.cpp#L899-L970) maintains it separately from the sparse every-256th hash object used by [XRPLite's network fingerprint](../src/node/sync/anchor.rs). Check key, entry type, final sequence, contiguous indexing, length, order and equality of the newest hash with the known parent. These hashes schedule work only. If the historical state proof is missing, fall back to the single parent or normal acquisition. Never publish across a hole.

Even an ideal one proof per 256 deliveries gives `q = 257/256` and an 11.72/s request ceiling after replacing batch sleeps. Losing 15% of issuance time drops that to 9.96/s. A single socket is capped at 8 starts/s. Proving useful work per byte is essential because a replay request still makes the peer traverse every leaf. The experiment is attractive for reducing redundant requests at existing load. Ten is marginal even with universal support, and actual support at depth is unknown.

### 3. Use an archive without importing trust

Current [XLHB v1](history-bundles.md) has an [offline packer](../tools/history_bundle.py) and a [Rust comparison checker](../src/node/cli/bundle.rs). Neither ingests history into a running node. Preserve the format and extract a shared, bounded decoder. The importer must handle a start mid-file, where a newer portion overlaps already guarded data. Check the complete file structure and checksums, locate the exact next sequence and hash, verify from the locally held child, and hand off one body at a time to the existing [worker commit gate](../src/node/sync/worker/history.rs) and [Chain::fill](../src/node/storage/chain.rs). Recheck identity, priority, cancellation and disk pressure after every wait. No direct writes to segments, indexes or the guard. Resume from the guarded target after restart. Any damage or gap ends work on that source until resolved.

**Source A — XRPLite.** A future operator-controlled exporter could read a stable covered slice through the owning process, validate bodies, and produce immutable files. Another path is packing authorized historical binary responses offline. Never attach a second writer, export votes or copy guard state. Once an initial independently populated window exists, produce each new file once as coverage advances. At 3.6 seconds per ledger, a 32-ledger file closes roughly every 115 seconds. Consumers bridge the uncovered tail at normal rates.

**Source B — offline xrpld snapshots.** The [relational writer](https://github.com/XRPLF/xrpld/blob/fc46e966d221aea0b78d9d3088c5c0be4151b79f/src/xrpld/app/rdb/backend/detail/Node.cpp#L315-L422) and [transaction SQL](https://github.com/XRPLF/xrpld/blob/fc46e966d221aea0b78d9d3088c5c0be4151b79f/src/libxrpl/protocol/STTx.cpp#L394-L402) suggest a narrow export from authorized, consistent copies of the ledger and transaction databases. This is a source-code finding awaiting a real snapshot test. It could avoid transporting the full account-state node store.

* Inspect actual schema, version, transaction-table availability and overlapping coverage. Use an operator-produced consistent snapshot. Never copy a live database piecemeal. The [full-history guide](https://xrpl.org/docs/infrastructure/configuration/data-retention/configure-full-history) describes the operational constraints of whole-store copies.
* Rebuild the [118-byte header](https://github.com/XRPLF/xrpld/blob/fc46e966d221aea0b78d9d3088c5c0be4151b79f/src/libxrpl/protocol/LedgerHeader.cpp#L14-L33) in canonical order from sequence, drops, previous hash, transaction root, account root, previous close time, close time, resolution and flags. Parse typed integers with range checks. Verify the computed ledger hash and links.
* Group every Transactions row by ledger sequence, including pseudo-transactions. Read RawTxn and TxnMeta and verify TransID. An account-oriented index can repeat or omit rows. Reject partial coverage, null blobs and root mismatches. A genuinely empty ledger requires a matching empty root. Publish only complete files, and independently revalidate all bytes at the consumer.
* An operator with an authorized ETL service could instead use [expanded gRPC GetLedger](https://github.com/XRPLF/xrpld/blob/fc46e966d221aea0b78d9d3088c5c0be4151b79f/src/xrpld/rpc/handlers/ledger/Ledger.cpp#L149-L185). Its header includes a trailing hash, and an exception in the transaction loop can leave a partial list. Verify the suffix and complete set. [gRPC is Clio-specific and may change](https://xrpl.org/docs/infrastructure/configuration/configure-grpc). Keep any adapter off the critical path and outside the node.

**Source C — public or commercial data.** The [binary ledger method](https://xrpl.org/docs/references/http-websocket-apis/public-api-methods/ledger-methods/ledger) is worth testing only on a provisioned service with explicit capacity. No standing permission exists for the reference host. The [Bitquery export schema](https://docs.bitquery.io/docs/cloud/ripple/) and [community BigQuery project](https://github.com/WietseWind/fetch-xrpl-transactions) did not establish complete, byte-exact coverage of headers, transactions and metadata. Require an independently checked contiguous sample, including empty ledgers, before spending effort on an adapter. No suitable freely available turnkey XLHB archive was verified in this review.

### 4. Why other shortcuts rank lower

* [Fetch packs](https://github.com/XRPLF/xrpld/blob/fc46e966d221aea0b78d9d3088c5c0be4151b79f/src/xrpld/app/ledger/detail/LedgerMaster.cpp#L2202-L2320) can span multiple predecessors, but include state differences and a [bounded number of transaction nodes](https://github.com/XRPLF/xrpld/blob/fc46e966d221aea0b78d9d3088c5c0be4151b79f/src/xrpld/app/ledger/LedgerMaster.h#L706-L735). A pack may still require additional requests to complete a single body. The [peer handler](https://github.com/XRPLF/xrpld/blob/fc46e966d221aea0b78d9d3088c5c0be4151b79f/src/xrpld/overlay/detail/PeerImp.cpp#L3924-L3964) classifies it as heavy work and suppresses it under local load. Fewer messages can be worse for peers.
* Generic object-by-hash batching needs the relevant content hashes first. Tree traversal still discovers child hashes incrementally. More speculative requests risk fetching nodes later discarded. Avoid extra proof or state work unless it improves useful bytes per commit.
* [Clio](https://xrpl.org/docs/concepts/networks-and-servers/the-clio-server) moves serving load away from the P2P layer. A shared Clio endpoint still incurs database and egress costs. Honor [load warnings and rate limits](https://xrpl.org/docs/references/http-websocket-apis/api-conventions/rate-limiting). Never rotate identities, split a bulk load across shared endpoints, or redirect backlog to public RPC.
* Larger caches, relaxed durability, more outbound peers or a database rewrite cannot address an absent history source. The current storage gate holds the state and collector locks during a fill. Measure live lock contention under load before considering a storage redesign.

## Size and time budget

I projected each [public fixture](../tests/fixtures/README.md) independently to compact JSON as in [the packer test](../tools/test_history_bundle.py). I computed missing ledger and transaction IDs with the local SHA-512Half helpers, packed one file per ledger, and checked Zstandard 1.5.7 level 3 round trips, compressing each file separately. The protobuf estimate sums length-delimited hash, header and transaction fields using the [reference schema](https://github.com/XRPLF/xrpld/blob/fc46e966d221aea0b78d9d3088c5c0be4151b79f/include/xrpl/proto/xrpl.proto#L332-L341) and two XRPL variable-length fields per leaf. It excludes overlay framing and TLS. No compression support is implied in XLHB v1.

| Ledger | Rows | Compact hex JSON bytes | Replay payload estimate | XLHB bytes | XLHB after compression |
|---|---:|---:|---:|---:|---:|
| 109037289 | 83 | 189,234 | 90,799 | 90,927 | 38,558 |
| 109053423 | 189 | 369,388 | 175,995 | 176,340 | 66,614 |

A second experiment alternated these fixtures, changed sequence, parent hash and close times following the synthetic fill test, and packed sequences 287 down to 256. The independent child at 288 was synthetic. The release checker matched the 4,275,652-byte file in 8.68 ms median over 12 warm local invocations including process startup, maximum 14.95 ms. This checks decoding, links and transaction sets without storage, concurrency or a trust decision. The capacity evidence comes from the separate durable fill test. Compression of repeated synthetic data would exaggerate savings.

* At the two single-frame sizes, 10/s needs about 0.87–1.68 MiB/s and 15/s needs 1.30–2.52 MiB/s of payload. The uncompressed transfer for 360,000 frames would be about 30.5–59.1 GiB. These are illustrations from two bodies, not statistical bounds or a storage reservation. Measure the full distribution including high-volume hours, retries and file splits before agreeing bandwidth.
* A full 32-body file every 3.2 seconds delivers 10/s. At 15/s it must arrive every 2.13 seconds. The 8 MiB multi-frame limit forces smaller files on heavy ranges. Real provider requests per second equal the goal divided by measured usable bodies per file, plus catalog, retry and overlap costs. At 25% lost issuance time, size active capacity for 13.33/s or 20/s respectively. Do not accumulate burst credits while paused.
* At 10/s the illustrative 17 ms service time implies about 170 ms each second in the serial commit path, rising to 255 ms at 15/s. The actual duration under the collector lock needs a dedicated measurement. A faster decoder cannot fix a live writer stalled behind a sync call.
* At a constant 3.6-second close interval, a fresh install would take roughly 65.6 h at 1.247/s, 43.9 h at 2/s, 30.5 h at 3/s, 9.73 h at 10/s and 6.55 h at 15/s including new live closes. The actual [retention test](../src/node/storage/chain.rs) requires both the count and a strictly greater elapsed span with two successors protected. Report time to close the initial supply gap separately. A catalog one day behind at that cadence leaves about 24,000 ordinary predecessors, adding about 6 h 40 min at 1/s before bulk work can begin.
* A rolling supplier must keep the requested **absolute** sequences until consumers can reach them. Pin a snapshot through completion or include overlap for the bridge, transfer, outages and retries. Check the local 1.1 million ledger and 167,772,160 locator limits with real transaction counts and headroom for live growth and segment pruning.

## Proposed experiments in order

| Experiment | Evidence required before advancing |
|---|---|
| A. Explain stalls | Separate advertised, eligible and demonstrated suppliers. Compare near-tip, 1-day, 7-day and 15-day distances using normal progress or offline replay. Do not probe arbitrary old ledgers on public peers. Quantify lost time, bytes and work per commit. |
| B. Test scheduling offline | Replay identical latency and failure sequences against today’s barrier and a bounded rolling window. Include a single capable observer, missing coverage, a slow last lane, alternating faults, 503s, target changes and cancellation. Require equal aggregate and per-peer budgets, no duplicated target, exact ordered commits and no extra live tail latency. |
| C. Prove archive supply | First test a small permitted XRPLA segment or a contiguous export from a consenting source. Compare every header, transaction, metadata byte, root and parent against an independent input. Confirm precise overlap, update cadence, retention, license, bandwidth and request ceilings before any bulk network trial. Without a source, continue with synthetic offline fixtures. |
| D. Qualify a local importer | Begin disabled. Use a single bounded reader, a single verifier and the existing ordered writer. Start with at most 32 queued bodies or 256 MiB total optional memory including scratch and encoded plus decoded data. Exercise mid-file entry, split files, wrong networks, duplicate IDs, missing metadata, corruption, disk full, shutdown and interruption at every persistence boundary. Verify restart against a genuinely guarded chain. |
| E. Evaluate replay delta separately | Use a controlled compatible peer and recorded fixtures with provenance. Check proof formats and root binding. Compare bytes, peer work and complete verified bodies per request at the same load. Stop if service is unavailable or heavier than normal traversal. Do not enable general replay advertising as a discovery experiment. |
| F. Run qualified trials | On the target volume alternate live-only and loaded one-hour windows with equivalent RPC traffic and backlog. Step through 2, 5 and 10/s only on local or explicitly provisioned input. Then test a full cold fill. Reserve 15/s for a separate run after a successful 10/s fill and confirmed capacity. |

Count only durable optional commits divided by the entire elapsed interval including stalls. Exclude bootstrap, joins, repairs, live commits and queued bodies. Report the worst minute, five-minute rates, time with zero coverage, retries, useful bytes, bytes discarded, lock wait, CPU, cgroup memory and physical reads and writes separately. Preserve the [M27 gates](m27.md) of median ≤200 ms, p95 ≤750 ms, p99 ≤2 s, ≥95% same tip and ≥99.9% matched stream coverage. Also require ≥99.9% fresh availability, no conflicting identities and at most 250 ms additional p95 delay over matched live-only trials. The existing live baseline misses several gates. An offline throughput pass cannot qualify concurrent operation.

Keep all current trust and recovery controls. Pause optional issuance for live support or retry, mandatory joins or repairs, trust loss, disk or memory pressure, sustained throttling, peer load signals or latency regressions. Respect provider limits and Retry-After. Back off with jitter, quarantine bad data, and resume from the last guarded target. Use the [existing resource plan](sync-performance-plan.md) for the 5 GiB, two-core envelope. Compression is a later transport experiment with explicit compressed and expanded limits. No client-side measurement can certify zero congestion at another operator's server.

## Source reproducibility

The reference code was examined locally using the source tree associated with the repository's [pinned comparison](m27.md) under [ISC](xrpld-LICENSE.md). LedgerMaster.cpp and PeerImp.cpp matched their existing pins. Other relevant local SHA-256 values follow. No upstream code or protocol definitions were imported.

| Path | SHA-256 |
|---|---|
| include/xrpl/proto/xrpl.proto | `8850f69859d02cebac9037abcb287aeefae93ef3d50a8934d6db55d41ec1bbf8` |
| src/xrpld/app/ledger/detail/LedgerReplayMsgHandler.cpp | `456803461741fbb0116ef4eb4aac6a578c18fe06c3501f1099d8acf570193607` |
| src/xrpld/overlay/detail/Handshake.cpp | `225fcd028d327f56d85ba7869a3787d0211abd77be37c209563acd42fcb818a1` |
| src/xrpld/core/Config.h | `6eac80025db1cd7667e9c25c7729f0b0a9b2605182e37f57255a2f9ad520c269` |
| src/libxrpl/ledger/Ledger.cpp | `2726965275bcb0aa56804dccabf6432717eb5725dcd8b76fa34ec2d447e0af16` |
| src/xrpld/app/ledger/LedgerMaster.h | `63e97567d88bcfda8dfd62fd3f6cafa1759e31021c523f03a52d8a4deacf7c72` |
| src/xrpld/app/rdb/backend/detail/Node.cpp | `f61ac562ea43eb03e76a02c898414a4a2892388f52b4fc6047d1047123ef9acd` |
| src/libxrpl/protocol/STTx.cpp | `08a3ef2d0bfd12bd4a507cbf4691f43766cf194ccc8e1e18002bb35b10feecaa` |
| src/libxrpl/protocol/LedgerHeader.cpp | `b90409089f5ecea143a085e924cb8f2353f8ee1214b7ec39c705481a67a110d0` |
| src/xrpld/rpc/handlers/ledger/Ledger.cpp | `f5fa11f7b4ab596eac986fdde91cbb4514731a03c8a79e6185c8508c1d240a87` |
