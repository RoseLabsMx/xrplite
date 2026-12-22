# Operations

Use `xrplite check --config FILE` to validate configuration. `xrplite run --config FILE` creates a store or reopens it. Send SIGINT or SIGTERM for a clean stop. With the node stopped, `xrplite verify-store --config FILE` checks an existing store without modifying it. See [storage maintenance](storage.md#maintenance) for recovery and compaction and [body conversion](storage.md#upgrading-and-rolling-back) for offline migration and downgrade.

## Probes and alerts

Run `xrplite health --config FILE` for liveness. Add `--ready` for fresh service. Exit 0 indicates success, exit 1 indicates unavailable or invalid configuration. Both send one bounded `server_info` request through the first HTTP listener reachable on loopback. The three-second client timeout excludes configuration parsing. No store is opened. An installation with only a trusted proxy needs a separate loopback listener. A full connection budget can delay probes.

[Docker and Compose](installation.md#docker-and-compose) use liveness every 30 seconds, a five-second timeout, three retries and a five-minute startup allowance. Replay on large stores may take longer. Allow that time before diagnosing a hang. Do not restart solely on a readiness failure. During list refresh, joining, repair or quarantine, keep fresh traffic withdrawn and inspect the cause.

For optional monitoring, enable `prometheus=true`, use a Prometheus scrape job named `xrplite` at the HTTP port and load [alerts.yml](../deploy/alerts.yml). Import the [Grafana dashboard](../deploy/dashboard.json) and choose your Prometheus data source. Each rule includes a suggested action. Treat latency as local publication delay. Use [paired windows](testing.md#m27-tip-qualification) to measure consumer delay. Route release and majority warnings to the [protocol owner](amendments.md). Inspect the [metric definitions](rpc-api.md#optional-metrics) and [disk reserves](storage.md#retention) before tuning.

## Readiness

Inspect `server_info`, `complete_ledgers` and the returned `validated_ledger`. Latest reads require current trust, enough active peer subnets, complete coverage, no pending join and a close timestamp within the allowed age. A tracking node can still trail a reference. Use the [tip probe](testing.md#live-checks) to measure lag.

| Observation | What to check |
|---|---|
| `connecting` | DNS, firewall, public peer availability and recent subnet diversity |
| `waiting_for_lists` | Clock, publisher HTTPS, expiry and refresh errors |
| `syncing` | Supported votes, parent proofs, missing ranges, disk pressure and close time |
| `halted` or repeated guard failures | Stop and preserve both storage locations and logs for investigation. Do not reset trust. |
| Held sessions below the configured limit | Seed availability, corroborated discovery and per-peer cooldowns. Slots are a ceiling. |
| Old historical requests unavailable | Check `complete_ledgers` and repair status. Never infer absence from a gap. |

## Diagnosing a list wait

When `server_state` is `waiting_for_lists`, inspect `list_wait_reason`, `list_refresh_age` and `list_max_age` in `server_info`. A retained range can remain readable by explicit sequence. The node withholds `validated_ledger` until it has current trust and a fresh complete tip. Peer hints and advertised sources cannot clear this condition.

| Reason | What to check |
|---|---|
| `refresh_required` | Both publishers must refresh after startup, including after journal replay. Look for a signed list from each publisher and any incomplete refresh messages. |
| `refresh_stale` | The last complete refresh is older than the configured maximum. Check the configured sites, DNS, HTTPS access and publisher errors. |
| `clock_gap` | More than 20 whole seconds elapsed since the clock baseline. Check for suspension, CPU starvation or prolonged stalls. |
| `clock_drift`, `clock_regression`, `refresh_time_invalid` | Check UTC synchronization, clock adjustments and the host clock relative to recorded observations. |
| `roster_unavailable` | Current signed membership or delegations could not be established. Check list expiration and publisher updates. |

The coordinator checks the clock every five seconds even during peer requests and retry waits. A failed clock check suspends publication until a new complete refresh. A clock fault can bring the next regular check forward once 60 seconds have elapsed since the last successful refresh. Failed downloads retain their bounded retry schedule. A refresh spanning a clock fault cannot restore trust. Once the lists recover, `syncing` may persist while the node obtains fresh support and joins a gap. Keep the journal and guard intact.

## Diagnosing low peer sequences

If a sequence such as 583130 appears in an Overlay log, check `result.state.peer_hints` in `server_state` or `result.info.peer_hints` in `server_info`. For example, a single session might supply both of these observations.

```json
{
  "status": {"seq": 109037289, "slot": 3, "age": 1},
  "below_fingerprint_validation": {"seq": 583130, "slot": 3, "age": 2, "signer_resolved": false}
}
```

Here the peer reported a recent status and delivered a low validation whose signer XRPLite could not link to a listed master. The session slot identifies a connection within this process. It survives observation window renewals and changes on reconnect. It cannot identify the validator. Check the [hint categories](rpc-api.md) and compare `validated_ledger.seq` and `validated_ledger.age` over time.

The node logs a below-fingerprint observation at INFO at most once per 30 seconds per message type across all slots. Session summaries show the last status and validation separately. The counters `xrplite_below_fingerprint_status_total` and `xrplite_below_fingerprint_validation_total` count deliveries since startup, including duplicates. `xrplite_below_fingerprint_resolved_validation_total` counts the subset of low validations with a resolved signer. The `xrplite_unanchored_hint` gauge follows the RPC field and disappears when it is null. Historical requests and advertised history ranges are separate from these diagnostics.

## Logs and metrics

Logs go to stderr in UTC with a component, severity and message. Levels are `FTL`, `ERR`, `WRN`, `NFO`, `DBG` and `TRC`. Set `log=info` for periodic Network, Backfill and Resources summaries. The network summary distinguishes held sessions from peers active in the last 20 seconds. Backfill progress is the smaller of the count and elapsed-time fractions. A negative tip age indicates a future close timestamp.

For a short investigation, set `log=debug` and restart. Compare `Validations`, `InboundLedger` and `LedgerMaster` lines by sequence. A vote threshold precedes parent checks. Acquisition times cover connection, headers, parent proofs, transactions and durable commit. A batch accumulates times across its ledgers. A failed request includes its phase and planned retry delay. Check RPC coverage before treating a staged tip as published.

```sh
journalctl -u xrplite -o cat -f
curl -fsS http://127.0.0.1:5005/metrics
```

[Metric definitions](rpc-api.md#optional-metrics) describe the optional endpoint. Keep logs and captures private and use rotation. Logs and counters cannot establish ledger authority.

### Reading XRPLA logs

The XRPLA summary covers only the configured provider. Backfill also includes progress from peers and gap recovery. Compare the two before attributing a slow interval to the archive. At info level, watch for the selected mode, the signed catalog generation and advertised range, pacing changes and a summary about every 30 seconds. Debug logs distinguish metadata, ordinary ranges, prefetched ranges and overlapping reads. The logs omit endpoint addresses, publisher keys and response text.

| Observation | Interpretation |
|---|---|
| Starts and bytes increase with no commits | A segment may still be incomplete. Check the transfer stage and decode time. |
| Commits with few starts | The worker is consuming a previously decoded segment. |
| Waiting for download budget | Earlier responses consumed the shared allowance. A 4 MiB range requires at least four seconds between starts. |
| Outside archive coverage | Ordinary history can bridge the missing range. The catalog refresh interval is ten minutes. |
| HTTP 429 or 503 | Wait for automatic backoff and any provider retry instructions. |
| HTTP 401 or 403, signature rejection or invalid framing | The provider is disabled until restart. Check access, source type and the independently pinned key before restarting. |
| Optional history paused | The message identifies resource or live pressure. Check Network and Resources for context. |

The reported bytes per commit divide cumulative successful response payloads by durable provider fills. Metadata and discarded successful ranges count. Transfer latency includes completed attempts and excludes time waiting for the pacing clock. Average bytes per commit above roughly 102 KiB would put 10 fills/s out of reach at 1 MiB/s even before other delays.
