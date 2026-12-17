# Operations

Use `xrplite check --config FILE` before starting. `xrplite run --config FILE` creates a store or reopens it. Send SIGINT or SIGTERM for a clean stop. Use [storage maintenance](storage.md#maintenance) for compaction.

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

## Logs and metrics

Logs go to stderr in UTC with a component, severity and message. Levels are `FTL`, `ERR`, `WRN`, `NFO`, `DBG` and `TRC`. Set `log=info` for periodic Network, Backfill and Resources summaries. The network summary distinguishes held sessions from peers active in the last 20 seconds. Backfill progress is the smaller of the count and elapsed-time fractions. A negative tip age indicates a future close timestamp.

For a short investigation, set `log=debug` and restart. Compare `Validations`, `InboundLedger` and `LedgerMaster` lines by sequence. A vote threshold precedes parent checks. Acquisition times cover connection, headers, parent proofs, transactions and durable commit. A batch accumulates times across its ledgers. A failed request includes its phase and planned retry delay. Check RPC coverage before treating a staged tip as published.

```sh
journalctl -u xrplite -o cat -f
curl -fsS http://127.0.0.1:5005/metrics
```

[Metric definitions](rpc-api.md#optional-local-metrics) describe the optional endpoint. Keep logs and captures private and use rotation. Logs and counters cannot establish ledger authority.
