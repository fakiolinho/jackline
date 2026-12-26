# Operations: runbooks, dashboards and multi-gateway deployment

This guide covers running the gateway in production: a supported topology, what to monitor, and what to do when a dependency fails. It complements the settings reference in the [gateway guide](gateway.md) and the guarantees in the [security model](../security-model.md).

## Topology

A single gateway process is enough for one team or one host:

```text
agent / framework ──HTTPS──▶ jackline-gateway ──HTTPS──▶ model provider
                                    │
                                    └─ local SQLite journal (gateway.db)
```

For several gateways behind a load balancer, every gateway needs **the same config, the same keys and a shared `[budget_store]`** (Redis or PostgreSQL):

```text
              ┌──▶ gateway-a ── local journal-a.db ──┐
LB ──HTTPS────┤                                      ├── Redis / PostgreSQL
              └──▶ gateway-b ── local journal-b.db ──┘        (budgets, labels,
                                                              delegations,
                                                              run sets)
```

- **Budgets, labels, endorsements, run sets and delegation state** are shared through `[budget_store] kind = "redis" | "postgres"`. Keep `on_error = "closed"` (the default) in production. With the in-memory store, sticky sessions are not enough once a run moves between gateways: keep each run on one gateway or use the shared store.
- **Each gateway keeps its own journal** on local disk (or a reliable block volume). Do not put SQLite on NFS/SMB. A run whose requests alternate between gateways has entries in each gateway's journal; `jackline-gateway verify` and anchors run per journal file.
- **Admin mutations** (freeze, suspend/resume, hold, policy state) are stored in each gateway's own journal. During an incident, call each gateway's admin endpoint (or script over the pool), and verify per journal.
- **Health checks:** `GET /healthz` is a liveness probe. Readiness should be based on your load balancer plus `on_error = "closed"` behavior: a gateway that can't reach Redis/Postgres will refuse metered calls rather than spend unchecked, so remove it from rotation only if you prefer fail-over to fail-closed refusal.
- **Drain gracefully:** stop accepting new connections (or remove from the LB), wait for in-flight responses, then stop the process. Open calls at restart are closed as `interrupted` and charged their reservation; see below.

## What to monitor

`GET /metrics` exports Prometheus text metrics:

- `jackline_gateway_calls_total{verdict="..."}` — calls by verdict (`ok`, `unmetered`, `would_refuse_*`, `refused_*`, `budget_store_error`, `journal_error`, `unauthorized`, `proxy_*`, `tool_*`, `egress_*`, ...).
- `jackline_gateway_cost_usd_total` and `jackline_gateway_estimated_cost_usd_total`.
- `jackline_gateway_refused_spend_usd_total{mode="enforce"|"shadow"}`.
- `jackline_gateway_redactions_total`.
- `jackline_gateway_overhead_seconds` and `jackline_gateway_upstream_ttfb_seconds` histograms.

Ready-to-use examples live in [`examples/ops/`](https://github.com/fakiolinho/jackline/tree/main/examples/ops):

- `prometheus-alerts.yml` — rules for gateway down, store/journal errors, enforcement refusals, auth failures, tripwires, egress refusals and estimated-cost spikes.
- `grafana-dashboard.json` — a small starting dashboard (traffic/verdicts, spend, latency, errors). Import it in Grafana and point it at your Prometheus datasource.

Use `jackline-gateway report --since 24h --json` for cost and refusal summaries per scope, and `report --run RUN` for incident timelines.

## Runbook: Redis or PostgreSQL is unavailable

**Symptoms:** `403`/`503` responses with `budget_store_unavailable` or `delegation_ledger_unavailable`; `jackline_gateway_calls_total{verdict="budget_store_error"}` rises; admission errors in logs.

- With `on_error = "closed"` (recommended), metered calls are refused and nothing is forwarded unchecked. Do **not** switch to `"open"` during an outage unless you explicitly accept unlimited, unmetered traffic; switch back as soon as the store recovers.
- Check connectivity from the gateway host (`redis-cli ping` or `psql`), the URL secret (`*_ENV` or env `*_FILE`), TLS settings (`sslmode=require`/`verify-full` for remote Postgres), and firewall/DNS.
- If the store was lost/restored from a backup, budgets may under-count spend that happened after the backup. Check `report --since` and the provider bill, and lower limits or rotate keys until reconciled.
- Crash recovery is idempotent: reservation ids are derived from journal call rows, so a settlement retried after a restart is not charged twice. Expired settlement markers are cleaned up automatically.
- After recovery, verify budgets with `GET /jackline/v1/budget` or `report --since 1h`, and confirm `budget_store_error` stops increasing.

## Runbook: journal disk full or write failures

**Symptoms:** `503 journal_unavailable` on calls (with `on_journal_error = "closed"`), `journal_error` verdicts, SQLite `database or disk is full` in logs, `verify` failures after storage corruption.

- Keep `on_journal_error = "closed"` (the default). With `"open"`, calls are forwarded without a journal entry and lose replay/audit guarantees; only use it as a deliberate last-resort tradeoff.
- Free disk space on the journal volume; check `df -h`, file ownership/permissions, and that another process isn't holding a long write lock. Journals set a 5s `busy_timeout`; repeated lock timeouts point to a stuck reader/writer or a slow volume.
- Never edit or delete rows by hand. Take a consistent backup with SQLite (`sqlite3 gateway.db ".backup backup.db"` or stop the process and copy the file plus any `-wal`/`-shm` files).
- Run `jackline-gateway verify --config jackline.toml`. If verification fails, preserve the database and backups, freeze the gateway if needed, and restore from the last verified backup. Erasures are distinguished from tampering by the erasure log; use `hold` to stop retention/erase during an investigation.
- Restart the gateway; open runs are closed as `interrupted` with their reservation charged as estimated cost. The gateway can continue serving new runs.

## Runbook: provider outage or slow responses

**Symptoms:** upstream 5xx/timeouts/streams cut; `jackline_gateway_upstream_ttfb_seconds` high; calls journaled with errors and estimated cost; `refused_unknown_price` only if a new model has no `[prices]` entry.

- Do not bypass the gateway with direct provider calls; that loses budgets, journaling and policy. If a provider is down, switch `[upstream]`/provider config to a healthy endpoint or region and restart/reload the config, or fail over at the provider.
- A request that may have reached the provider (or a cut stream) is charged its reservation unless usage arrived. Check `estimated_cost_usd_total` and the journal; cost is an upper bound, not a bill.
- If the provider's errors are frequent, check `[upstream] timeout_seconds`, streaming timeouts and `[egress]` settings; use `[alerts]` for `call_refused`/`tripwire` events and `[metrics]` or OTel for trends.
- Test config changes in `mode = "shadow"` first; shadow records would-refusals without blocking.

## Runbook: gateway crash or restart

- On start, calls with an open intent and no result are closed as `interrupted` and charged their reservation (estimated). The journal hash chain remains valid.
- Verify the journal after recovery (`jackline-gateway verify`); if `JACKLINE_JOURNAL_KEY` is set, check head signatures too.
- Shared-store reservations use a stable id per journal call row, so a settlement that landed before the crash is not charged again on restart. Verify Redis/Postgres are reachable before returning the gateway to rotation.
- Library runs can be continued with `jl.resume`; never rerun an irreversible tool call without `reconcile` or manual resolution.

## Runbook: suspected key compromise

1. **Freeze** the gateway (`POST /jackline/v1/admin/freeze` or `jackline-gateway kill freeze`) or **suspend** the affected `key_id` (`/admin/keys/<KEY_ID>/suspend`). Controls are persisted in the gateway's journal and apply to model calls and egress proxy connections; call every gateway in a load-balanced pool.
2. Rotate the gateway keys in your secret manager and `[[auth.keys]]`/`auth.keys_env`, then restart gateways. Revoke any issued short-lived keys (`/admin/keys/<KEY_ID>/revoke`).
3. Review `GET /jackline/v1/admin/audit`, `jackline-gateway report`, and journal traces for the affected scope. Rotate provider API keys if they may have been exposed.
4. Export an anchor (`jackline-gateway anchor export`) off-host before remediation so later journal changes are detectable; keep a legal hold if an investigation is needed.
5. Unfreeze/resume only after rotation and review.

## Runbook: approvals backlog or webhook outage

- Approval webhooks fail closed: a timeout, non-2xx, missing/invalid signature or digest mismatch denies/errors the call; the journal records the outcome. Check the webhook receiver and signing secret (`webhook_secret_env` or `*_FILE`); a missing secret prevents startup.
- Inspect `GET /jackline/v1/admin/approvals?status=pending` (or the DevTools Approvals tab) for age, votes and escalation tiers. Escalations are claimed once and fire signed `approval_escalated` alerts to configured tiers.
- Use `required_approvals` quorum with named admin/OIDC approvers; a webhook approval counts as one `webhook` vote and cannot satisfy a quorum alone.
- For webhook maintenance, keep approvers available through the admin API/CLI or Slack interactivity; do not disable signature verification.

## Runbook: retention, legal hold and erasure

- Set a legal hold (`hold set` or `POST /jackline/v1/admin/hold`) before an investigation: `prune`, hourly retention and explicit `erase` are refused while held. Clearing the hold resumes normal retention.
- `erase` matches scopes by exact path segments and removes payloads, calls (with `--entries`) and dependent approval/endorsement/label rows for the erased runs; it is recorded in the hash-chained erasure log.
- Keep off-host anchors (`anchor export`) if you must detect whole-run deletion; keep `JACKLINE_JOURNAL_KEY` for signed run heads. Journals are not encrypted, so protect the file and backups like any sensitive log.
