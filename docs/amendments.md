# xrpld releases and amendment response

XRPLite reviews a specific xrpld protocol registry. The baseline is [xrpld 3.5.0](https://github.com/XRPLF/xrpld/tree/fc46e966d221aea0b78d9d3088c5c0be4151b79f). XRPLite has its own package version. A new xrpld release may have no compatibility impact. A feature can also gain majority before a stable release appears.

## Two independent warnings

* During `run`, the default `xrpld_version_check=true` checks [GitHub's latest release](https://docs.github.com/en/rest/releases/releases#get-the-latest-release) at startup and six hours after each attempt. A background worker sends an unauthenticated HTTPS GET to `api.github.com/repos/XRPLF/xrpld/releases/latest` with a fixed user agent. DNS and GitHub can observe the source address and timing. The node sends no store data or credentials. It pins the selected public IPv4 address for that request, verifies TLS, disables proxies and redirects, limits resolution to five seconds, HTTP to 20 seconds and the body to 256 KiB. Only stable numeric triples, optionally prefixed by `v`, are accepted. The check cannot install code, grant authority or change the reviewed baseline.
* The node also reads `Majorities` from the latest verified direct decision's **parent** Amendments entry. An unknown or explicitly unsupported ID triggers a warning even with the GitHub check disabled. The field names and tags come from the [pinned registry and generator](verification.md). Only enabled IDs affect rule checks. An unsupported activation still prevents acceptance. Warnings use the latest guarded observation and can be stale when progress stops. Missing parent data, malformed fields or a missing scrape cannot establish safety.

Inspect `server_info.info.xrpld_release` for `reviewed`, `latest`, `newer`, `failed` and `age_seconds`. Until a successful check, the latest version, comparison and age are null. A failure keeps the last success until process exit. A newer release triggers a warning on change or recovery and a daily reminder while newer. Inspect `amendment_watch` for the parent sequence, unreviewed count, malformed flag and earliest unreviewed ID with its `since` value in XRPL seconds. Add 946684800 for Unix time. Check the full set against the upstream register when multiple IDs are present. Route the [alerts](../deploy/alerts.yml) to the release maintainer. If unavailable or disabled, review [all releases](https://github.com/XRPLF/xrpld/releases) and the [known amendments](https://xrpl.org/docs/references/protocol/amendments) daily, including previews.

```sh
xrplite check-xrpld
docker compose -f deploy/compose.yaml exec -T xrplite xrplite check-xrpld
```

This explicit one-shot check needs no database. Exit 0 means a stable response at or below the reviewed version. Exit 1 reports either a newer version or unavailable metadata. The scheduled CI check is independent of the node setting. A successful version check cannot prove readiness.

## Response timetable

The [XRPL amendment process](https://xrpl.org/docs/concepts/networks-and-servers/amendments) uses sustained supermajority support and periodic flag ledgers. Use the earliest observed majority start plus 14 days as a planning estimate. Never promise that exact activation time or assume 14 days remain from **detection**. The metric `xrplite_amendment_review_seconds` counts down to this estimate, clamps at zero and disappears without an unreviewed majority. The urgent alert fires at 72 hours. Recheck after lost and regained majorities. If a deadline has already passed, escalate immediately.

| When | Responsible role and deliverable |
|---|---|
| Every day and on new release or preview | Release maintainer compares release notes and feature lists with the reviewed pin. Open a tracking item per change with ID, upstream revision, review owner, impact, majority time, estimated activation, candidate and fallback. |
| Within 24 hours of detection | Protocol owner checks field types, transaction and ledger formats, binary ordering, rules, quorum and proof handling, RPC projections and historical replay. Record an evidence-backed no-impact decision or assign implementation. Page immediately for an unreviewed majority. |
| By majority day 4 | Pin the source commit, license and input hashes. Regenerate and diff the catalog. Add independent before, boundary and after fixtures, including unsupported activation, rollback, lost majority and conflicting histories. Keep affected features unsupported until reviewed. |
| By day 7 | Compare the candidate with an authorized isolated xrpld at the new pin. Recheck old data, current Mainnet, recovery and RPC projections. Require independent review of every changed rule. Move the baseline and reference checks together only after review. |
| By day 10 | Prepare a verified source update and operator advisory with support matrix, remaining time, upgrade and safe rollback limits. Rehearse on disposable data. Target operator rollout at least 72 hours before the estimate, subject to authorization. |
| Within 72 hours with no verified update | Escalate to the release owner and operators. Prepare for loss of fresh service. Preserve the journal and protected guard. Do not override gates, force a head or claim fresh coverage. |

If blocked, withdraw the endpoint from fresh traffic. Keep the last verified range and evidence. Check the affected amendment, review status and clock. Install only a reviewed compatible build, verify offline, restart under the same policy and confirm complete coverage, fresh authority, gap closure and provenance. An older executable that cannot interpret the new rules is unsafe for rollback even when it understands the body format.
