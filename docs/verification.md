# Ledger verification

1. Resolve configured public seeds and establish signed, outbound XRPL sessions. DNS and peer advertisements supply candidates only. A signed session authenticates its holder, without granting validator authority.
2. Check signed publisher updates and manifests. Collect current full validations by sequence, ledger hash and eligible master. Require at least two recently active public subnets for live progress.
3. Start with consecutive supported rounds. For each selected ledger recompute the header digest and check the sequence, parent digest, parent time and increasing close time. A direct successor can reuse its authenticated local parent.
4. Verify proofs against the parent state root for the Negative UNL and Amendments objects. Check the network fingerprint when anchoring. Recheck enabled votes, conflicts and rule continuity at commit. An enabled amendment must not disappear. Unsupported rules block affected checks.
5. Acquire the complete transaction and metadata set. Recompute transaction identifiers, reject duplicates and compare the canonical SHAMap root with the header. A missing response cannot establish an empty ledger.
6. Commit durably. If the new anchor leaves a gap, stage it until verified parent links connect it to retained coverage. Never publish the gap as complete.

## Amendment diagnostics

The existing pinned field table maps the parent Amendments entry, Majorities array, Majority object, CloseTime and Amendment. [Rules](../src/protocol/mod.rs) records a separate advisory summary after decoding. The active set and monotonicity check still use only enabled IDs. The node publishes the summary of the most recent guarded direct parent. See [release checks and escalation](amendments.md).

## Network scheduling

The writer uses one active acquisition route. See [M27 scheduling](m27.md) for rolling live budgets and optional, untrusted candidate preparation. On the first socket timeout it can try a different eligible IP after 200 ms if trust and diversity remain sufficient. A failed alternate returns to normal backoff. Peer cooldowns remain in force. Storage, clock, proof and signature failures do not qualify for prompt failover.

History uses up to three speculative lanes with ordered checks and commits. Requests are spaced by at least 125 ms on a session and 85 ms across history sessions. Supported live work stops new optional history batches. Required joins and repairs take priority. HTTP and WebSocket fallback can supply matching bodies only. A fallback cannot supply trust.

History ranks eligible routes by recent range hints. It reuses a signed session with more than ten seconds left if its peer is eligible and no candidate in its route has a better range rank. The existing 60-second session and byte limits still apply. A range claim never validates a body.

The background worker consumes results in descending sequence order. A slow later lane cannot delay an earlier ready commit, though all jobs finish before another batch starts. The worker holds at most three bodies including any speculative suffix retained across a hole or live interruption. Every commit, including reuse, requires the current target and hash, healthy trust, disk eligibility, no repair and an unchanged join mode. New supported live work defers optional commits too.

A failed batch with no commits doubles the background retry base from 750 ms to at most 25 s, with up to 20% jitter and a 30 s ceiling. One durable commit restores normal 750 ms spacing. A partial failure reduces the concurrency score by four commits, one lane at full width. Four further commits regain that lane. Zero progress on failure restarts with one lane. A join can interrupt optional retry sleep at one-second checkpoints. Small peer sets sharing the writer route keep a separate optional retry deadline with a two-second minimum and the existing one-second minimum between normal starts. Delaying optional work leaves live selection, repairs and joins available.

See [testing](testing.md) for the independent signature, protocol and quorum comparisons.

Each live connection learns separate response windows for headers, transaction nodes and state nodes. The first eight successful replies per kind retain the five-second deadline. Subsequent deadlines use four times the maximum of the last sixteen replies plus 250 ms, clamped to 1.5–5 s for headers and state or 3–5 s for transactions. Each new requested branch has its own budget within the operation limit. Other overlay traffic cannot extend it. History, joins, repairs, connection setup, retry limits and pacing are unchanged.

With the full low-latency profile, the first direct successor attempt also limits how long a peer can stay silent when a different reserved IP is eligible. Allow three times the largest recent reply for the request kind plus 100 ms, clamped to 500–1,500 ms for headers and state or 750–1,500 ms for transactions. An in-progress ledger frame with a complete six-byte envelope can finish within the original absolute transfer deadline. Pings, validations and incomplete envelopes cannot extend the silence limit. The alternate, a sole route, parent-only probes and bootstrap retain their normal budgets. The writer still checks trust, diversity and route availability before a single prompt retry.

When no dedicated history route advertises the next optional target, one scheduled primary fetch may run on an existing observer session advertising that range. A 175 ms unclaimed offer expires before normal selection resumes. A claim replaces the entire batch, with no concurrent retry, and the history worker alone rechecks eligibility and commits. After two unsuccessful batches, at most once per minute, a lane can add a previously unused public IP corroborated by two different advertising subnets. Discovery draws from the existing 512-address advertisement limit and reserves IPs across all roles. No extra session slots or request credits are granted. Operators can supply additional public seeds in `[ips]` if nobody retains the target. Discovery cannot guarantee historical availability.

Accelerated history has a separate in-memory window for up to three linked candidates and 32 MiB of retained bodies. Each expires after ten seconds. The history worker rechecks the exact child and replans after each durable fill. A mode change or stale child invalidates pending candidates. Ordinary batches keep their existing pacing.

### Fetch-pack references

The wire subset follows [xrpld 3.5.0](https://github.com/XRPLF/xrpld/tree/fc46e966d221aea0b78d9d3088c5c0be4151b79f) under [ISC](xrpld-LICENSE.md). The query vector uses protoc with the upstream schema, type otFETCH_PACK, query true and ASCII child 0123456789abcdef repeated twice. No generated sources are linked. Verify the following SHA-256 pins from the reference root.

~~~
8850f69859d02cebac9037abcb287aeefae93ef3d50a8934d6db55d41ec1bbf8  include/xrpl/proto/xrpl.proto
d43eecad05fc5a8af1eb2cc4dcb443c458d8249f06addb8661a343348ee8c8a3  include/xrpl/protocol/HashPrefix.h
e5534e0efa2e70744bb04e9c66a9b944d920e417ec6d5b3fd4169e6605bcba03  include/xrpl/shamap/SHAMapTxPlusMetaLeafNode.h
4a6cf403b62c181d84e32a2245ce98f62865b11c8bedab555d5db112f089ea3e  src/libxrpl/shamap/SHAMapInnerNode.cpp
5126da33b706dc7d2fe1e54cb88013e610edf3d5e484f99bb8a91bfbc605c58f  src/xrpld/app/ledger/detail/LedgerMaster.cpp
3ed406cb1f104b65b171535830fc14fd2e90d34797ff57cfac08b81ab4e0487a  src/xrpld/overlay/detail/PeerImp.cpp
~~~

The public-tree regression generates synthetic packs from both pinned transaction fixtures. It encodes VL transaction and metadata pairs, derives TXN identifiers, constructs a 16-way tree by hexadecimal prefix and checks the pinned header roots. Sparse full-width inner objects must be converted to canonical sparse overlay nodes before traversal. Treating these as dense nodes caused InvalidProof on the first fixture.

### Archive references

The optional reader targets the [XRPLA publication layout](https://github.com/first-ledger/xrpla/blob/e87e975f4ddbde89012d7f7f26d72d3c275c5ad6/docs/PUBLICATION.md) and XRPH v2 only. The upstream README identifies MIT. The inspected source subset did not include a license file. No upstream implementation or catalog data is bundled. Independently verify redistribution rights before importing third-party fixtures. The implementation follows the binary fields, signed bytes and checksums of these files at that revision.

~~~
592df40d165bc7e8bf63e607be4f81f8ba41584b0f30a122329e7eab00012a29  tools/piece_publisher.py
6467b436a3ac826cef9913759d38dd5bce2c5b770a1cdeac272c078fde0ee0f8  tools/xrpp.py
cd82a9665dd45ea9642b8f161f0a79bad279170cf04c51248ef0f5203eb55791  tools/history_codec.py
a344f658367b7119f9b15d7665a394b63e3b8d14b041c41e098e6eadd7e51bfb  tools/field_codec.py
e28daa0f593e1b0079767c240ed5b6439f77edc23552d261d7217e06326b7c71  tools/fast_archive.py
~~~

### Large XRPH v2 segment regression

The pinned publisher uses a [480 MiB grouping budget](https://github.com/first-ledger/xrpla/blob/e87e975f4ddbde89012d7f7f26d72d3c275c5ad6/tools/piece_publisher.py#L55-L60). The [reference codec](https://github.com/first-ledger/xrpla/blob/e87e975f4ddbde89012d7f7f26d72d3c275c5ad6/tools/history_codec.py#L16-L24) bounds the canonical stream at 512 MiB and dictionary counts at four million. XRPLite uses compact offsets for atom references. Other dictionary tables and the per-page cache retain their existing limits.

The signed Mainnet generation 5094 directory identified a 73,571,201-byte segment from ledger 109057141 through 109059399. Its SHA-256 is `421a7f929bfb7246b90c0bcd371ac4dd837dbc1eee947638db11febe74df3f5e`. The prior reader rejected 2,083,596 atoms, then rejected 503,197,883 canonical bytes including the index. Retained transaction and metadata bytes totaled 316,684,718. The regression checks all 2,259 headers and 323,844 transaction pairs using the normal decoder. For ledger 109058086 the independent Python reference verified the page digest. SHA-256 over its little-endian sequence, length-prefixed header, transaction count and length-prefixed transaction and metadata pairs through the last metadata byte is `ba6a78b3f3389ca4abe55087a0646e6dfe79b47aca471fab9986c5bf8145c808`. The patch count and patches are excluded from this secondary comparison. The input is not distributed.

To repeat with an authorized local copy, set `XRPLA_SEGMENT` to the segment file and run `cargo test --offline --locked --release --bin xrplite public_archive_segment_109058086 -- --ignored --nocapture`. This test makes no network requests and never imports the ledger into a node. Successful decoding confers no authority to fill a ledger.

A large segment can take longer than the idle time between two ledger closes. At a decoder checkpoint, pending live work alone can suspend the decoder in memory for up to 200 waits of 50 ms each. No collector or storage lock is held during the wait. The same guarded child and optional history mode must still be selected before decoding continues. A changed target, repair, required join, failed eligibility check, shutdown or prolonged wait cancels that attempt. The worker still checks admission again before committing.

### Interpreting route failures

The Network summary splits cumulative route failures by live acquisition (including parent probes), observation, body acquisition (including joins and repairs), early preparation, idle processing and other work. Busy replies are a subset across roles. A failure counts an operation and can recur on the same endpoint. Live socket timeouts are a subset of live failures. The InboundLedger warning identifies the phase.

After normal cooldown a live timeout lowers preference among otherwise usable replacement routes for up to 60 seconds or until live success. An eligible sole route remains usable. Both HTTP 429 and 503 impose at least 30 seconds of cooldown. Normal deadlines, limits and the single sequential alternate rule still apply.

### Overlapping archive work

After compressed segment and section digests pass, an eligible decoder checkpoint may start the first request for the immediate predecessor while local verification continues. It uses the same retention floor, byte debt, concurrency limit and provider cooldown as ordinary prefetch. The history worker accepts replies in order. Cancellation preserves the compressed input for another eligibility check. Memory pressure discards both buffers. Temporary refusal of an older range leaves current cached work available under the usual verification and commit rules.

### Adaptive observer connections

All observer workers share a start interval when opening new connections. Established observers renew their windows on the existing socket. The scheduler counts distinct IPv4 /24 networks active in the last 20 seconds. For two minutes after an observer receives HTTP 429 or 503, the following longer intervals apply.

| Recent subnets | Normal minimum | After busy response |
|---|---:|---:|
| Below 8 | 500 ms | 500 ms |
| 8 through 11 | 2 s | 15 s |
| 12 or more | 5 s | 30 s |

The policy grants no accumulated credits. Lower diversity releases the extra spacing while retaining each endpoint's cooldown. Repeated busy observer responses on one endpoint impose delays starting at 30 seconds, doubling with up to 10% additional jitter and capped at five minutes. A successful observer window resets that streak. Live, repair and history workers keep their own budgets and retries. The scheduler never changes quorum or the minimum diversity for trusted admission.

The Network log counts observer dial reservations and separates observer HTTP 429 and 503 responses. These responses also count toward the all-role busy total. Local pacing deferrals do not count as failures. A reservation can precede a handshake by a reporting boundary.

### Paired parent proof requests

At the existing parent probe gate the writer advances both Negative UNL and Amendments paths through cached nodes before requesting data. Each round sends at most two distinct missing node IDs in the same depth-zero request for the exact parent. A shared prefix costs one ID. A partial reply must supply at least the first expected hash to make progress. Both completed paths still undergo independent checks. This uses the repeated node IDs in TMGetLedger and the sender's per-ID traversal in the [pinned xrpld schema and PeerImp](#fetch-pack-references). No additional request credits or connections are granted.

On a transport timeout, discard unrelated reply nodes and retain only rehashed prefixes on the two required paths. A prefix cannot establish absence. The [recovery rules](architecture.md) leave the normal vote threshold, proof comparison, registry checks, cooldowns and single sequential alternate unchanged. Invalid replies still clear the ordinary proof walk.

### Live transaction reply depth

An ordinary direct successor with `deep_live=true` requests depth three from transaction root children in place of depth two. This requests only descendants already needed for the full set. Base requests, state paths, speculative requests, bootstrap, repairs and history retain their original depth. Frame, round, pacing, memory and verification limits still apply. The peer can return fewer nodes, so the reader still walks every missing branch and verifies the complete canonical commitment. `xrplite_live_tx_replies_total` counts successful live transaction replies including speculative ones.

See the [xrpld 3.5.0 schema, sender and license](#fetch-pack-references). SHA-256 of `src/xrpld/overlay/detail/Tuning.h` is `58537be1c04c0bd54d23139c6598d321c765a79c45126816aed202bbd22f38cd` (maximum depth three). SHA-256 of `src/libxrpl/shamap/SHAMapSync.cpp` is `dcfabfd057fc4436fdf2583cf3fb0b1170bcac7dd49e28e80750bfb1dc6778cb`. The offline `public_trees` test groups fixture transaction IDs by hexadecimal prefixes and models getNodeFat with fat leaves and no depth charge on single-child branches. Ignoring sender truncation, both depths cover all 83 leaves on ledger 109037289. Depth two covers 185 of 189 on ledger 109053423 and depth three covers all 189.

### Requesting a selected header by hash

In the `direct_wait` experiment, early and ordinary direct successor base requests carry the selected hash as well as the sequence. The normal sequence-only request remains in use for bootstrap, unknown parents, history, joins and repairs. A hash here selects a candidate at the peer. Require the reply to echo both identifiers, decode its header, recompute its hash, check the parent and run every ordinary verification and admission step. There is no indirect query, relay request, second request or additional connection.

The [pinned xrpld 3.5.0 sources and ISC license](#fetch-pack-references) define TMGetLedger fields 1 (liBASE), 3 (ledgerHash) and 4 (ledgerSeq). PeerImp::getLedger uses the hash lookup when supplied and checks the sequence. [RCLConsensus](m27.md#peer-announcement-timing) stores a built ledger before notifying peers and switching the closed ledger. LedgerMaster::storeLedger passes the validated flag to [LedgerHistory.cpp](https://github.com/XRPLF/xrpld/blob/fc46e966d221aea0b78d9d3088c5c0be4151b79f/src/xrpld/app/ledger/LedgerHistory.cpp) (SHA-256 `2e14f0b35985092396f283d68ad95bc5634ecf663b2cd316aa3fe8f57bac1082`). Its insert path caches by hash immediately and adds the sequence mapping when validated. A hash lookup can therefore succeed earlier. Missing ledgers and busy senders can both produce silence.

The two request vectors in `named_base_matches_protoc_and_rejects_wrong_identity` came from `protoc --encode=protocol.TMGetLedger xrpl.proto` using liBASE, sequence 109037289 and, in the second vector, the 32 decoded hash bytes from the [public fixture](../tests/fixtures/README.md). Both vectors omit query type, cookie, depth and node IDs.
