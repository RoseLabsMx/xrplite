# HTTP and WebSocket API

The [autonomous node](../README.md#quick-start) exposes both listeners in [the example configuration](../deploy/xrplite.cfg). The local `ledger_provenance` method accepts ledger selectors and returns `ledger_index`, `direct_quorum` and `supporting_sequence`. An ancestor is bound to its supporting descendant by verified parent links.

| Method | Transport | Data needed |
|---|---|---|
| `ping`, `version` | HTTP, WS | None |
| `server_info`, `server_state` | HTTP, WS | None. Coverage fields depend on the store |
| `ledger_provenance` | HTTP, WS | Retained selector or fresh complete tip. Returns the supporting sequence and direct status |
| `ledger_closed` | HTTP, WS | Fresh complete tip |
| `ledger`, `ledger_header` | HTTP, WS | Retained ledger or fresh complete tip |
| `tx`, `transaction_entry` | HTTP, WS | Retained transactions. Use `binary:true` for exact wire bytes |
| `account_info`, `ledger_entry` | HTTP, WS | Optional verified AccountRoot proofs |
| `subscribe`, `unsubscribe` | WS | Available coverage. Starting a subscription also requires a fresh tip |

Both API versions use the same method and transport matrix. Omit `api_version` for v1. Select a ledger by index **or** hash, or use a fresh default. Unknown parameters, conflicting selectors and unsupported shapes fail. See [errors](#errors) and the [CTID compatibility register](release.md#compatibility-and-discrepancies).

There are no fee, submission, signing, admin, SQL or attestation methods. Clients should check returned status and fields before advancing a cursor.

The `version` method reports the supported range using semantic strings in v1 and numeric bounds in v2. `ledger_header` accepts the ledger selectors and returns both `ledger_data` and the decoded `ledger`. Inside decoded headers `ledger_index` is a string in v1 and a number in v2. Nonzero close times include ISO and human-readable forms. The top-level index is numeric. V2 JSON transaction subscriptions use `tx_json`, `meta` and a separate hash. Known xrpld errors include `error_code` and `error_message` in addition to the error token.

For a fresh validated tip, `age` uses local network-epoch time minus the median eligible signing time at the guarded decision, clamped at zero. An unavailable matching decision falls back to header close time. Header-based freshness, internal lag and retention are unchanged. Clock offsets and observed signers can differ between nodes. See [reference inputs](m27.md).

## Connect

- **HTTP** uses one HTTP/1.1 POST to `http://127.0.0.1:5005/` per connection. Send Content-Length. No chunked uploads, compression, Expect, Upgrade or Origin. The body accepts `method`, optional `id`, and `params` omitted, null, empty or a one-element array of options. No batching.
- **WebSocket** uses `ws://127.0.0.1:6006/`. Send one JSON text object with `command`, optional `id` and options at the top level. Use a non-browser client without Origin. Match responses by `id` and process pushed events separately.
- Both transports require one Host header and reject Origin. A listener bound to `0.0.0.0` accepts remote IPv4 clients and a hostname or IP address with an optional port, including a Docker service name or remapped host port. A loopback or trusted-proxy listener requires `127.0.0.1`, `[::1]` or `localhost` with the configured port. There is no authentication or TLS. The request limit is 8 KiB. HTTP headers have a separate 8 KiB limit. The default concurrent connection limit shared by both transports is four. Set `clients` to 1–16. The deployment example reserves 12 slots for ten clients and two monitoring connections. Store operations still share the writer lock.

```sh
curl -sS http://127.0.0.1:5005/ -H 'Content-Type: application/json' -d '{"method":"ping","id":1}'
```

HTTP success puts `status` inside `result`. A valid HTTP exchange can return HTTP 200 with a method error. WebSocket replies put `status` and `type:"response"` at the top level. Non-null IDs are echoed after successful request parsing. Examples of replies follow.

```jsonl
{"id":1,"result":{"status":"success"}}
{"id":2,"result":{"status":"error","error":"noNetwork","error_code":17,"error_message":"Not synced to the network."}}
{"id":3,"type":"response","status":"success","result":{}}
{"id":4,"type":"response","status":"error","error":"notReady","error_code":13,"error_message":"Not ready to handle this request."}
```

## Health and coverage

Each line in a request block is a separate request. The examples with ledger 44 and its transaction use the [synthetic fixture](../tests/fixtures/rpc.json). Substitute a sequence and transaction ID that your own store retains.

```jsonl
{"id":"ping","method":"ping"}
{"id":"info","method":"server_info","params":null}
{"id":"state","command":"server_state"}
{"id":"closed","command":"ledger_closed"}
```

`ping` returns an empty result apart from HTTP status. The other health methods return `result.info` or `result.state` with `build_version`, `network_id`, `server_state`, `complete_ledgers`, `unanchored_peer_hint` and `peer_hints`. Use `validated_ledger` to monitor the verified tip.

`peer_hints` contains the latest observation per category across monitored sessions. Each entry contains the ledger sequence `seq`, anonymous connection `slot` and `age` in whole seconds since local observation. Entries expire after 60 seconds. An empty object means no recent observations.

| Category | Observation |
|---|---|
| `status` | A peer reported a sequence with a 32-byte ledger hash. |
| `validation` | A peer supplied a full validation with a valid signature and a signing time within the local clock window. |
| `below_fingerprint_status` | A status report below the Mainnet fingerprint at ledger 109037056. |
| `below_fingerprint_validation` | A validation below that fingerprint. The extra boolean `signer_resolved` indicates whether local evidence linked the signing key to a master listed by at least one active publisher at observation time. |

Below-fingerprint reports appear only in their separate categories. `unanchored_peer_hint` is the sequence of the most recent remaining status or validation, or null if neither is recent. No hint grants authority. A peer can relay validations from many signers. Resolving a signer alone does not establish vote eligibility or support. See [diagnosing low sequences](operations.md#diagnosing-low-peer-sequences).

| `server_state` | Meaning |
|---|---|
| `connecting`, `waiting_for_lists`, `halted` | Inspect peer diversity, list freshness, coverage, disk health and the journal before relying on a tip. |
| `syncing` | Awaiting first complete body, joining a gap, or lacking a current tip under local freshness checks. |
| `tracking` | Complete through the supported tip with a close age of 0 through `max_age` seconds inclusive, default 30. Includes `validated_ledger` with `seq`, `hash` and `age` in seconds. |

In `waiting_for_lists`, both health methods include [`list_wait_reason`](operations.md#diagnosing-a-list-wait), `list_refresh_age` (seconds since the last recorded complete refresh, or null if unknown or in the future) and `list_max_age` (seconds). A recent refresh alone cannot clear a clock fault.

By default, when a guarded close is ahead of the local clock, `complete_ledgers` ends at the last due body. If that prefix exists, `deferred_ledgers` reports the number of later bodies withheld. Latest reads can continue on the immediately preceding ledger for up to five seconds of clock lead only when both ledgers have direct support, their parent link matches, the predecessor is still fresh, and all normal readiness checks pass. Its age uses its own signing median. A gap, stale predecessor, two future closes or a longer lead prevents this fallback. Explicit selectors and transaction scans also exclude withheld closes.

With the [low-latency profile](configuration.md#live-acquisition), that same healthy, directly supported pair can expose the committed successor up to two seconds before its recorded close. The guarded decision must have a signing median for this exact sequence at or before local time and within five seconds of the close. Both this median and the due parent must remain within `max_age` through the recorded close. The clock must have reached the latest journal event. This applies to the shared RPC view, including `complete_ledgers`, explicit reads and subscriptions. Consumers can see a `ledger_time` up to two seconds ahead of local UTC. The timestamp and ledger bytes are unchanged.

Optional `missing_ledgers` identifies a staged join gap. `backfill_target` is the next wanted predecessor and `advertised_sources` counts recent peer claims covering it. Neither peer claims nor missing claims establish availability.

A range such as `"42-49"` is inclusive. `ledger_closed` returns `ledger_index`, `ledger_hash` and `ledger_time` in Ripple seconds. A recent close alone cannot prove network freshness. A local `validated:true` means the complete body matched and the header has direct local quorum support or verified ancestry from a supported descendant. XRPLite does not independently execute transactions. See [what the evidence establishes](trust-model.md#authorization).

## Ledger reads

```jsonl
{"id":"latest","method":"ledger","params":[{"ledger_index":"validated"}]}
{"id":"ids","command":"ledger","ledger_index":"44","transactions":true}
{"id":"pairs","method":"ledger","params":[{"api_version":2,"ledger_index":44,"transactions":true,"expand":true,"binary":true}]}
{"id":"expanded","method":"ledger","params":[{"ledger_index":"44","transactions":true,"expand":true,"owner_funds":false}]}
```

Use either `ledger_index` or `ledger_hash`. An omitted selector, `"closed"` or `"validated"` requires the fresh complete tip. A numeric index or decimal string selects retained history without the age check. A 64-digit hex hash searches all indexed retained bodies. There is no `"current"` open ledger. `api_version` accepts 1 (default) or 2. Boolean options default to false. `owner_funds:true` is unsupported.

Success includes `ledger_index`, `ledger_hash`, `validated` and `ledger`. With `binary:false`, the ledger contains `closed`, `ledger_index`, `ledger_hash`, `parent_hash`, `parent_close_time`, `close_time`, `total_coins` as a decimal string, `close_time_resolution`, `close_flags`, `account_hash` and `transaction_hash`. Binary responses instead contain `closed` and `ledger_data`, the unprefixed 118-byte header as hex. Transaction selection is independent of the header encoding.

| Options | `ledger.transactions` |
|---|---|
| `transactions:false` | Omitted. Requesting `expand:true` in this case is invalid |
| `transactions:true`, `expand:false` | Array of transaction IDs |
| `transactions:true`, `expand:true`, `binary:true` | Rows with `ctid`, `tx_blob` and either `meta` (v1) or `hash` and `meta_blob` (v2), all hex. Budget of 7 MiB counting raw transaction and metadata bytes plus 100 per row |
| `transactions:true`, `expand:true`, `binary:false` | Expanded rows in transaction hash order. Each includes a top-level `ctid` derived from the ledger sequence, committed metadata TransactionIndex and Mainnet ID. Use TransactionIndex for execution order. V1 uses `hash` and `metaData`. V2 uses `hash`, `tx_json`, `meta`, ledger identity and ISO close time |

Expanded replies use the structural protocol registry and exact amounts. The decoder handles STNumber decimal strings, XChainBridge doors and issues, and MPT issues. Successful MPTokenIssuanceCreate metadata includes `mpt_issuance_id` derived from the created issuance. Unsupported wire shapes fail the request. Complete JSON equivalence remains under differential review. The separate classic adapter remains offline.

## Transaction reads

```jsonl
{"id":"tx","method":"tx","params":[{"transaction":"FE0C544B49E0AEFDBD2B6132AD14E753F34B7A726ED25F750C189BF02AFD842F","min_ledger":42,"max_ledger":44,"binary":true,"api_version":2}]}
{"id":"entry","command":"transaction_entry","tx_hash":"FE0C544B49E0AEFDBD2B6132AD14E753F34B7A726ED25F750C189BF02AFD842F","ledger_index":44,"binary":true}
```

Alternatively, `tx` accepts `ctid` alone with optional `api_version` and `binary`. Use 16 uppercase hexadecimal characters. The encoded network must match the guarded policy. The encoded position must uniquely identify a committed metadata index within the exact selected body.

Supply a 64-digit hex ID in `transaction` for `tx` or `tx_hash` for `transaction_entry`. The latter always selects one ledger with the selector rules above. For `tx`, use a single selector or an inclusive `min_ledger` and `max_ledger` range. Without a selector the index searches retained coverage newest first, checking at most 16 candidate bodies and 64 MiB of pairs against the full ID. The upper bound defaults to the last complete body, even when stale. The lower bound defaults to the first retained ledger. A miss with an implicit lower bound returns `unavailable`.

Binary results include `hash`, `ledger_index`, `ledger_hash`, `validated` and either `tx` and `meta` (v1) or `tx_blob` and `meta_blob` (v2). For expanded JSON, v1 `tx` returns a flat transaction with `hash`, `meta`, `date`, `ledger_index` and `validated`. V1 `transaction_entry` wraps `tx_json` and `metadata`. V2 wraps `tx_json` and `meta` for both methods with the hash at result level.

## WebSocket subscriptions

```jsonl
{"id":"start","command":"subscribe","streams":["ledger","transactions"],"binary":true}
{"id":"stop","command":"unsubscribe","streams":["ledger","transactions"]}
```

Use a nonempty array containing `ledger`, `transactions` or both. The first subscription acknowledges the current tip with the same fields as `ledger_closed`. Notifications start at the next complete ledger. Unsubscribe returns an empty result. For transactions use `binary:true` or request expanded rows.

- `type:"transaction"` includes `ledger_index`, `ledger_hash`, `validated:true` and `status:"closed"`. Binary events are a local extension carrying `hash`, `tx_blob` and `meta_blob`. Classic events carry `transaction` and `meta`.
- `type:"ledgerClosed"` includes the three fields from `ledger_closed`. When both streams are active the transaction events for that ledger come first.

Pending evidence or incomplete backfill can pause delivery. For a close up to five seconds ahead, existing subscriptions can advance through the fresh, directly supported predecessor and wait there. A new subscriber starting at that predecessor receives the next ledger when visible under the same clock rules as HTTP. No events or latest reads are available for a withheld tip. A gap, stale tip, unsupported projection, more than 4,096 transaction notifications for a ledger or a slow write can close the session. Connections last at most one hour or 4,096 incoming text and ping/pong messages. Track the last complete sequence, resubscribe and reconcile missed ledgers with explicit historical reads. There is no durable subscription cursor.

## Errors

```jsonl
{"id":"unsupported","command":"submit"}
{"id":"bad","method":"ledger","params":[{"expand":true}]}
```

| Error | Meaning |
|---|---|
| `unknownCmd` (32) | Unknown method or an HTTP subscription attempt with available coverage |
| `invalidParams` (31) | Invalid JSON shape, unknown option, unsupported version or incompatible options |
| `noNetwork` (17) | No guarded store is configured |
| `notReady` (13) | No complete range, an outstanding trust record or failed latest-tip check |
| `lgrNotFound` (21) | Outside retained coverage or the bounded hash search |
| `txnNotFound` (29) | No match in the explicitly searched ledger or bounded interval |
| `notSupported` (75) | Requested expansion or stream encoding unavailable |
| `tooBusy` (9) | Response assembly or scan exceeded its budget |
| `unavailable` | Implicit search miss, projection, storage or other unclassified failure |

Checks run in order, so unavailable coverage can prevent later parameter checks. Transport errors and oversize requests may close the connection without any JSON reply. Never interpret a timeout, missing ledger or bounded search miss as global transaction absence.

The example requests are exercised by `cargo test --offline --locked --bin xrplite rpc::documented_requests`. The test uses local synthetic data and also checks behavior without a store.


## Optional account state

Set `account_proofs=true` in `[node]` and reserve one more outgoing peer, at least three distinct IPs overall. Requests reveal a state path to the selected peer. One lookup can be in flight. After a cache miss wait at least one second between successful requests, ten seconds from the start of a failed attempt. High load can return `tooBusy`. The cache holds up to 64 exact ledger-hash and key pairs. The worker rechecks guarded coverage after network I/O.

Use a classic address with the usual ledger selector. `account_info` supports `account` and returns `account_data`. `ledger_entry` supports `account_root` and returns `node` or `node_binary` with `binary:true`. No queue, signing lists or open ledger are supported. Only verified exclusion returns `actNotFound` (19) or `entryNotFound` (98). Missing witnesses return an availability error.

```json
{"method":"ledger_entry","params":[{"account_root":"rHb9CJAWyB4rj91VRWn96DkukG4bwdtyTh","ledger_index":109048300,"binary":true}]}
```

## Optional metrics

`server_info` and `server_state` also report [xrpld release and parent majority diagnostics](amendments.md) when available. Release metadata can be stale and is independent of trust. The [health probes](operations.md#probes-and-alerts) work with metrics disabled.

| Metric suffix after `xrplite_` | Interpretation |
|---|---|
| `ready`, `writer_failed` | Fresh RPC eligibility at scrape time and failed writer state |
| `process_start_ms`, `uptime_ms`, `startup_ms`, `first_ready_ms` | Approximate Unix start in ms, monotonic elapsed time, time through listener setup and first observed fresh eligibility. First readiness is sampled every five seconds or on a scrape. Absent until observed. |
| `join_pending_seconds`, `repair_pending_seconds`, `pressure_changes_total` | Current sampled episode durations and sampled disk pressure transitions. Brief episodes can be missed. |
| `journal_bytes`, `segment_bytes`, `guard_bytes` | File lengths sampled outside the writer lock every minute. Guard covers the head. Volumes may be shared. Never add the two free-space readings. |
| `retention_count`, `retention_span_seconds`, `retention_complete` | Protected coverage progress and strict time and count floors when a continuous point exists |
| `xrpld_check_enabled`, `xrpld_check_failed`, `xrpld_check_age_seconds`, `xrpld_newer` | Latest release monitor status. Age appears only after success. Check enablement, failure and age before interpreting a zero. |
| `amendment_review_seconds` | Estimated window remaining from the earliest unreviewed majority. Omitted when unavailable. |
| `unreviewed_majorities`, `majority_malformed` | Unreviewed majority count and incomplete entry indicator. Confirm that the parent observation exists and is current. |

`xrplite_low_latency_enabled` reports the effective [low-latency profile](configuration.md#live-acquisition). Compare changes in `xrplite_idle_proof_failures_total`, `xrplite_idle_proof_ready_total`, `xrplite_live_probes_total`, `xrplite_live_probe_ms_total` and `xrplite_live_errors_total{reason="timeout"}` over the same interval. `xrplite_live_switch_total` counts latency-based route selections, including selections that fail to connect. The Network log breaks out the number of slow route switches.

Set `prometheus=true` in `[node]` to enable `GET /metrics` on every HTTP listener. Metrics share the RPC bind address, Host checks, Origin rejection and client limits. Both example profiles enable metrics. Set `prometheus=false` to disable the endpoint. Use `xrplite_bodies_through`, `xrplite_first_retained`, `xrplite_pending_repairs`, `xrplite_join_pending` and `xrplite_available_bytes` to monitor progress. The gauges `xrplite_recent_peers` and `xrplite_peer_subnets` show recent activity. The counters `xrplite_peer_failures_total` and `xrplite_backfilled_total` count peer failures and successful historical commits since startup. `xrplite_optional_history_enabled` reports the configured optional history switch. Watch `xrplite_guard_available_bytes` for the guard volume and `xrplite_history_paused` for disk pauses. A priority gap join can continue when optional history has paused. Peer hints have no authority. Inspect `server_info` for a fresh validated tip.

`xrplite_lists_ready` reports current list eligibility independently of peer diversity and tip freshness. `xrplite_clock_resets_total` counts failed clock checks since startup. `xrplite_list_refresh_age_seconds` is omitted if no nonnegative age is available.

The node also exposes these process-local overlay metrics. They carry no endpoint labels.

| Name | Meaning |
|---|---|
| `xrplite_peer_sessions` | Signed overlay sessions currently held by the node, including idle acquisition connections. A connection can be held until the next use detects a disconnect. |
| `xrplite_overlay_received_bytes_total` | Bytes in fully read overlay frames, including six-byte frame headers. |
| `xrplite_overlay_sent_bytes_total` | Bytes in fully written overlay frames, including headers. |
| `xrplite_ledger_requests_total` | Outgoing GetLedger frames across all monitored routes, including history and state requests. |

Byte counts exclude TCP, TLS, handshakes, incomplete frames and RPC. Session count can differ from recent activity because an old connection can close while its peer still appears in the activity window.

### Acquisition and resources

For each of `history` (optional ancestors), `join` (required gap), `live` (including parent probes) and `repair`, use the prefix `xrplite_<work>_` with these suffixes. Values are process-local integers. The existing `xrplite_backfilled_total` includes both optional history and joins.

| Suffix | Meaning |
|---|---|
| `committed_total` | Durable ledger bodies, including staged live anchors or completed repairs as applicable. Use coverage for publication. |
| `attempts_total`, `active` | Fetches started and currently in flight. Each background lane is one attempt. The shared writer counts one operation per batch or probe. |
| `batches_total`, `failed_batches_total`, `batch_ms_total` | Completed batches, batches stopped by an acquisition error (including partial success), and cumulative elapsed milliseconds through the last lane and ordered processing. Divide time delta by batch delta for mean latency. Live deferral alone is no failure. |
| `peer_success_total`, `peer_failure_total` | GetLedger exchanges with a matching parsed reply or a send/reply error. These exclude connection setup and fallback RPC. Body checks follow reply parsing. |
| `errors_total{reason="…"}` | Failed attempts or late hash mismatches. Reasons are `timeout`, `cooldown`, `hash`, `transactions`, `io`, `busy` (HTTP 429/503 during peer upgrade), `handshake` (TLS or upgrade limit), `reply` (unexpected or missing ledger reply) and `other`. A successful fallback can mask an attempt error. |
| `retry_ms`, `backoff_ms_total` | Scheduled failure delay while waiting, zero otherwise, and cumulative completed retry waits in ms. The shared writer counts its optional deferral deadline even while doing other work. |

`xrplite_history_live_wait_ms_total` measures time spent yielding optional work to live priority at scheduler checks. `xrplite_history_reused_total` counts commits from retained speculation. Approximately every five seconds the node samples both ends of confirmed coverage. After warmup, `xrplite_history_milliledgers_per_second_60s` and `_300s` measure optional commits/s multiplied by 1,000. `xrplite_history_growth_60s` and `_300s` give net count changes including live growth. The windows use actual elapsed time and can extend by one sample interval.

`xrplite_history_stalled_ms` times an optional history failure episode from the end of the first failed batch with zero commits through the next durable optional commit. This includes intervening retries, priority waits and pauses. `xrplite_history_recoveries_total` counts completed episodes. `xrplite_history_recoveries_ge_15s_total` and `xrplite_history_recoveries_ge_60s_total` count those lasting at least 15 and 60 seconds respectively.

`xrplite_history_eta_seconds` uses up to 15 minutes of continuous samples after a minute of warmup. It takes the longer forecast for the count and strict close-time floors, protecting two successors. It reports zero immediately when both floors are met. Missing coverage, a pending join or a sampling gap over 15 seconds resets the window. A positive forecast requires actual optional commits and growth toward each unmet floor. It is suppressed after five minutes without commits or net archive progress.

Only the estimated rate uses work in progress. Decoded rows remaining at the target count at 75% weight and the downloaded fraction of the next compressed segment at 50%. These are heuristic weights. The change in weighted work adjusts the estimated slope by at most half the smaller of net count growth and optional commits. Samples expire after 15 seconds or a target change. Pending data cannot reduce the actual remaining distance, increase reported commit rates or establish coverage.

| Process gauge or counter | Meaning |
|---|---|
| `xrplite_process_resident_bytes`, `xrplite_process_cpu_millicores` | RSS and CPU, with 1,000 millicores equal to one full core. Linux uses process ticks over a sampling interval. macOS uses ps. |
| `xrplite_process_read_bytes_total`, `xrplite_process_write_bytes_total` | Linux process storage I/O from /proc/self/io. These are kernel accounting counters. Device traffic, writeback and canceled writes can differ. |
| `xrplite_cgroup_memory_limit_bytes`, `xrplite_cgroup_cpu_limit_millicores` | Tightest numeric memory.max and cpu.max among up to 16 visible levels at the standard cgroup v2 mount. Hidden ancestors, v1 and cpuset limits are outside this measurement. |

The process's own [Linux cgroup v2](https://docs.kernel.org/admin-guide/cgroup-v2.html) also supplies `xrplite_cgroup_memory_current_bytes`, `xrplite_cgroup_memory_peak_bytes` and `xrplite_cgroup_inactive_file_bytes`. Compare these with process RSS. The values include other tasks in that cgroup and its descendants. Inactive file pages are a diagnostic, with no guaranteed amount reclaimable. Inspect changes in `xrplite_cgroup_memory_high_total`, `xrplite_cgroup_oom_kill_total` and `xrplite_cgroup_cpu_throttled_us_total` for pressure. These counters follow cgroup lifetime and may span restarts. A limit on an ancestor can also affect other tasks outside this group.

Unavailable values are omitted. Process and capacity sampling runs outside the store lock. None of these metrics includes peer addresses or identities.

### Live publication timing

`xrplite_live_probes_total` and `xrplite_live_probe_ms_total` count completed parent-only attempts and their elapsed milliseconds, including failures. They are a subset of live batches. `xrplite_live_pacing_us_total` includes time inside the live request limiter. `xrplite_vote_write_us_total` and `xrplite_vote_writes_total` measure total elapsed persistence time and individual durable vote records after admission filtering. Divide the record count by `xrplite_vote_groups_total` for mean votes per guard update. Use counter differences within one process. These intervals can overlap.

For current full validation deliveries, `xrplite_vote_frames_total` includes duplicates and `xrplite_vote_cache_hits_total` counts exact byte matches against at most 256 previously verified messages. Divide changes in `xrplite_vote_{verify,lock,collect}_ns_total` by delivered frames to measure signature processing, collector lock wait and work under that lock. Collection includes durable writes for new eligible votes. Membership, time, rotations and conflict processing run on every delivery.

The last 256 contiguous single-successor commits form a process-local window. `xrplite_direct_samples` counts entries. `xrplite_direct_support_samples` counts ones with the matching preliminary support timestamp before selection. Bootstrap, multi-ledger anchors, history and pending joins do not populate the window.

Read `xrplite_direct_<phase>_ms_p50`, `_p95` and `_p99` as nearest-rank milliseconds. Empty distributions are omitted. The support subset measures `support_to_unlock` from preliminary vote support to release of the store lock after durable commit and pruning. It includes earlier attempts and waits after support. `before_attempt` ends just after selecting the successful attempt. Neither measures WebSocket delivery. All samples contribute to `connect`, `header`, `proofs`, `body`, `locks`, `commit` and `prune`. These describe the successful attempt, including request pacing in fetch phases and both state and collector waits in locks. Commit excludes lock waits and pruning here. Avoid summing percentiles. Metrics are diagnostic and cannot authorize publication.

M27 exposes coherent phase timings for the most recent direct publication and the slowest measured support-to-unlock publication in the window. Read `xrplite_direct_{latest,slowest}_sequence` and the matching `_{phase}_us` gauges together. The sequence is a value. Missing support suppresses the two support-relative gauges. Before-attempt time includes retry and scheduling delay. Debug-level Acquisition events identify failed attempts by sequence and probes by parent sequence. These intervals may overlap and should not be summed.

## Proxy restrictions

Each port defaults to all IPv4 interfaces. Set `ip=127.0.0.1` explicitly for local clients only. To place a listener behind a private reverse proxy set its `ip` and `trusted_proxy` to distinct private IPv4 addresses in that port section. Only the exact proxy source IP is accepted. Forwarded headers have no authority. Set the upstream Host to localhost with the node port. Terminate TLS, authenticate clients, restrict routes including metrics and apply per-client limits at the proxy. Isolate the unencrypted internal link. Keep the restricted upstream socket private.

A shared limit allows 64 accepted connections and WebSocket messages combined per one-second window. Excess connections or sessions close. Limit concurrency independently with `clients` in [node].

### History source selection

`xrplite_history_discovered_total` counts new addresses assigned to history lanes. `xrplite_history_delegated_total` counts primary jobs claimed by observers. Both are aggregate scheduling counters. Check committed progress and failure reasons separately.
