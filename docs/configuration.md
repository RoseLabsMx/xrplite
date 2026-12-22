# Configuration

Start from [local.cfg](../deploy/local.cfg) or [xrplite.cfg](../deploy/xrplite.cfg). Each section uses a bracketed name on its own line. Place values on separate lines. The node and listener sections use `key=value`. Use `#` for comments. There is no environment expansion or general xrpld configuration import. Unknown settings, duplicate sections and obsolete service modes fail validation.

Run `xrplite check --config FILE` after editing. This parses the settings and checks path constraints without dialing peers, binding ports or initializing a store.

## Sections

| Section | Accepted values |
|---|---|
| `network_id` | Required. `main` or `mainnet`. |
| `database_path` | Defaults to `db` relative to the configuration directory. Use a private, writable location. |
| `guard_path` | Defaults to `guard` under the database. An external guard must not overlap the database. Use separate protection where possible. |
| `ips` | 1–16 public IPv4 addresses with a nonzero port, or `r.ripple.com:51235`. Private and loopback peers are rejected. |
| `peers_max` | 2–50 outbound slots. Default 50. Account proofs reserve one slot and require at least three. The `outbound` node option is an alternative spelling. |
| `ledger_history` | Count floor, 1–1,000,000. Default 360,000. Both history floors must be met. |
| `fallback` | Up to two optional HTTPS or WSS root URLs. No query, fragment or user info. |
| `server` | Up to four listener section names beginning with `port_`. Each needs a distinct address, nonzero `port` and `protocol=http` or `protocol=ws`. `ip` defaults to `0.0.0.0` (all IPv4 interfaces). Set `127.0.0.1` or `::1` for loopback only. See [proxy restrictions](rpc-api.md#proxy-restrictions). |

**Upgrades** — A port section without `ip` permits remote IPv4 clients. An explicit loopback address stays local. HTTP RPC and enabled metrics share the same access settings. Neither transport provides authentication or TLS.

Paths must not contain parent traversal or symlink components. Keep the node, guard and configuration directories under your control.

## Node options

| Option | Default | Meaning |
|---|---|---|
| `clients` | 4 | 1–16 shared HTTP and WebSocket connections |
| `log` | warn | fatal, error, warn, info, debug or trace |
| `report_seconds` | 30 | Periodic status interval, 5–3600 seconds |
| `prometheus` | false | Enable `GET /metrics` on HTTP listeners |
| `xrpld_version_check` | true | Check GitHub on startup and every six hours during `run`. [Warnings and response](amendments.md) |
| `low_latency` | false | Enable bounded live acquisition optimizations together. See [migration](#live-acquisition). Restart to change. |
| `history_fetch_packs` | false | Experimental optional history on eligible warm sessions. Use only with controlled peers while sender qualification is pending. Requires a dedicated lane. |
| `optional_history` | true | Schedule older history. Set false for live-only measurements. Required joins, repairs and both retention floors remain active. Restart to change. |
| `account_proofs` | false | Enable verified AccountRoot requests when a peer supplies proofs |
| `max_age` | 30 | Latest-tip age limit, 1–120 seconds, inclusive |
| `refresh_seconds` | 300 | Regular publisher refresh, 60–3600 seconds, at most `list_max_age`. A [clock fault](operations.md#diagnosing-a-list-wait) can trigger an earlier check |
| `list_max_age` | 900 | Maximum refresh age, 60–3600 seconds |
| `retain_days` | 15 | History time floor, 1–3650 days |
| `bootstrap_rounds` | 2 | Consecutive supported rounds for anchoring, 2–10 |
| `quorum_floor` | 21 | Minimum eligible master votes, 21–2048. A floor above available votes prevents progress. |

## Live acquisition

To evaluate the low-latency settings, change the existing line under `[node]` to `low_latency=true` and restart. The switch prepares [parent proofs](architecture.md) during idle time, stages [early headers and transaction replies](m27.md#optional-candidate-preparation), requests [deeper transaction branches](verification.md#live-transaction-reply-depth) and uses [hash and sequence](verification.md#requesting-a-selected-header-by-hash) with [bounded announcement waits](m27.md#peer-announcement-timing). The profile also allows [bounded RPC visibility](rpc-api.md) of a verified direct successor up to two seconds before its recorded close if the quorum signing median is already due. Quorum, verification, freshness and durable admission checks stay in force. History and account proofs are independent. The switch is off by default pending sustained qualification.

For an existing config, replace the seven legacy lines with one `low_latency` line. When the switch is omitted, each old flag still works independently, defaulting to false. With the switch present, any explicit old values must agree with it. Configuration validation rejects conflicts.

| Legacy settings | `low_latency=true` | `low_latency=false` |
|---|---|---|
| `idle_proofs`, `early_header`, `early_body`, `deep_live`, `direct_wait` | true | false |
| `observer_batches`, `preclose_cache` | false | false |

The standalone `early_body` option requires `early_header`. Observer batching and the passive cache remain available for compatibility and developer comparisons. With metrics enabled, `xrplite_low_latency_enabled` is 1 when the effective options exactly match the enabled profile, including legacy equivalents. Individual gauges and counters remain available. To revert, remove any legacy overrides and set `low_latency=false`.

## Publishers

Omit list sections to use the two ordered [pinned keys](../src/node/policy.rs) and `https://vl.ripple.com/` and `https://unl.xrplf.org/`. To override sites, supply both `[validator_list_keys]` and `[validator_list_sites]` in matching order with the exact pinned keys, either inline or in a file named by `[validators_file]`. Put `[validator_list_threshold]` in the same location if used. Values 0 and 1 select the supported membership threshold of one. Both sites must still refresh.

The [storage policy](storage.md) binds the publisher keys, both retention floors, list freshness, vote floor and bootstrap rounds at initialization.

## Optional XRPLA provider

Use `mode=rpc` for a WebSocket ledger service. Switching the same URL to `mode=archive` fails configuration validation. Archive mode needs the publisher's HTTPS base URL under which `catalog/current.json` is available, plus the separately verified Ed25519 public key as 64 hexadecimal digits in `publisher_key`. Changing a WebSocket URL's scheme alone does not establish archive support. The offline configuration check cannot verify catalog access or key ownership.

Omit `[xrpla]` to disable. Only configure an endpoint with explicit permission and an appropriate bandwidth allowance. Use one provider per node. Example syntax with a reserved example domain follows.

```ini
[xrpla]
mode=rpc
url=https://example.org/
```

For archive mode replace the whole section with the following structure, substituting the authorized base URL and verified key.

```ini
[xrpla]
mode=archive
url=https://example.org/mainnet
publisher_key=<64 hexadecimal digits>
```

Keep only the fields shown for your mode. Remove all manual tuning fields from older files before upgrading. The configuration check rejects them to avoid silently overriding an operator's previous limits. Pacing is internal, with at most one request start per second, no catch-up credit and at most 1 MiB/s of amortized response payload, plus transport overhead. The controller charges a range against the shared clock before dispatch. Individual responses can arrive in bursts. There is no ledger-rate cutoff.

Both transports automatically halve their operating rate on transient failure, down to one start every eight seconds and 128 KiB/s. Existing exponential backoff, provider retry instructions and outstanding byte debt can delay the next start further. Every four successful responses restore 128 KiB/s and a proportional share of the request budget. The XRPLA log reports current spacing and payload allowance, transfer and commit rates, mean latency, decode time and cumulative bytes per commit every 30 seconds. Debug logging adds individual transfer timings. Warnings distinguish coverage gaps, refusals, transport failures and verification failures without exposing endpoints or response text.

HTTPS and WSS RPC require a root URL. Archive mode uses an HTTPS base path and an additional `publisher_key` of 32 bytes in hexadecimal, verified out of band. URLs with credentials or query strings are rejected. Do not duplicate this service through fallback aliases. Optional history must be enabled and a dedicated lane available. Keep these settings out of shipped configurations.

RPC mode keeps a single HTTPS client or WebSocket open. It requests exactly the next missing sequence and treats unavailable replies as range misses, avoiding extra polling. A successful reply needs an explicit validated flag, matching full binary transaction data and the expected parent hash. The local guarded child remains authoritative. HTTP access denial or invalid ledger contents suspend this source until restart. Transient failures return work to paced overlay acquisition.

Archive mode selects the signed Mainnet catalog and downloads the segment containing the missing predecessor. While the worker commits decoded rows, it can fetch one immediately older segment within the ledger-count target. The node can continue on demand beyond that floor to satisfy retention by age. The client requires exact HTTPS partial responses, limits each range to 4 MiB, and supports XRPP v1 and XRPH v2. It rejects segments above 128 MiB compressed, sections above 128 MiB expanded, and more than 384 MiB of total section output or retained transaction and metadata bytes per segment. The independent canonical digest stream can cover up to 512 MiB including the record index and state patches. Patch bytes are discarded after hashing. The dictionary supports up to four million atoms. These are independent limits on a single segment workspace. Overflow, denied access or verification failure returns acquisition to the paced peer path. Use a provider with explicit archive access and suitable capacity. The public test service has no established bulk allowance.

Archive metadata is serial. The downloader normally uses one request slot. Four consistent 4 MiB transfers taking about 4.25–8 seconds can open a second slot for a disjoint range of the same segment. The first response must have valid headers and the shared start and byte deadlines must have elapsed. A latency spike or failure reduces pressure. Data is consumed in order. Only use a source that permits this envelope. No feedback from the service can raise the built-in ceilings.

With XRPLA configured, the status thread checks for pressure every five seconds even if metrics and informational logs are disabled. It pauses optional history when CPU reaches 85% of the visible limit (up to two cores), the working set reaches 80% of the memory limit (up to 6 GiB), or less than 768 MiB remains. Reclaimable inactive file pages are discounted. A tip older than the smaller of 12 seconds and the configured age limit or a publication delay over two seconds in the last ten seconds also pauses optional history. Work can resume on a healthy sample. Live priority, trust, disk, join and repair checks still apply between samples. Pending bounded reads can finish during a pause.

A small publisher-specific generation marker under the database directory records the verified generation and digest across restarts. This protects against network rollback while local files are intact. It has no role in ledger admission. Disabling the provider requires no data migration. On restart the client locates the next guarded predecessor again.
