# Road to production

Jackline is pre-1.0 and not yet ready for production. This page says what "ready for production" means for it, where it stands, and what's left, in the order we plan to do it.

## What "ready for production" means

Jackline is security software: a team trusts it to stop overspending and harmful tool calls. So production-ready means more than "the tests pass":

1. **Proven on real traffic.** At least one team has run it in front of a real provider on production traffic, and the numbers (cost accuracy, added latency, refusals) are published.
2. **Its guarantees hold under attack and failure.** Every guarantee in the [specification](spec/guarantees.md) has a test, the journal detects every kind of tampering it claims to, and the parts that read untrusted input have been fuzzed and reviewed by someone outside the project.
3. **Its utility is acceptable.** The data-flow defence doesn't refuse so much legitimate work that teams turn it off.
4. **It's stable.** The API and the journal format are frozen at 1.0, with a migration path for older journals and a deprecation policy.
5. **It's operable.** Teams can deploy, monitor and recover it with documented procedures.

## Where it stands

| | Today |
|---|---|
| Library (Python, TypeScript) | Works end to end; tested on Linux and macOS. Not used outside the project yet. |
| Gateway | Released since 0.1.0-alpha.3 (binaries and a container image). Tested against fake providers, one real client library, and the real OpenAI and Anthropic APIs: on 2026-12-20 the Real APIs framework suite passed 22/22 runs through the gateway, JSON and streaming, with the journal verified and $0.011 settled cost. Not yet against production traffic. Since 0.1.0-alpha.4 it records each call's TLS key exchange and can refuse calls that aren't post-quantum. |
| Security | No action-based attack got through on AgentDojo with a scripted hijacked model. The parsers that read untrusted input are fuzzed in CI. No outside review yet. |
| Utility | 35% of AgentDojo tasks complete under strict labels, against 90% undefended (Claude Haiku 5.5). |
| Journal | Hash-chained; added fields, changed kinds and truncation are detected, and run heads can be signed with a journal key. A whole deleted run still can't be detected, and the policy version isn't compared on resume. The gateway writes the same journal format as the library, and format version `1` is checked on open (newer versions are refused). |
| Stability | The 1.0 public API surface and journal format version `1` are frozen with compatibility guards, under a published [versioning and deprecation policy](reference/versioning.md) and supported-version list. 1.0 itself still waits on the pilot, outside review and the two-minor no-Breaking window. |

## What's left

Each workstream ends with an exit criterion that can be checked.

### 1. Real-world proof

- ~~A nightly CI job that calls the real OpenAI and Anthropic APIs through the gateway, streaming and tool calls included, within a small fixed budget~~ (done: the Real APIs workflow runs the framework suite with `--real` under a $0.50 daily budget. First green run on 2026-12-20: 22/22 runs across LangGraph, the OpenAI Agents SDK, PydanticAI and the Vercel AI SDK refused the refund, JSON and streaming, through real OpenAI `gpt-5.4-mini` and Anthropic `claude-haiku-5-5`; the journal verified and the gateway settled $0.011.)
- ~~A load test of the gateway~~ (done: `examples/load.rs`, run weekly in CI; at 200 calls a second the gateway adds 3–5 ms at p95 end to end with budgets in Redis, see [Latency](guides/gateway.md#latency)). Still to do: the same at the pilot's real request rate, on its hardware.
- A design-partner pilot, in the phases of the [gateway spec](spec/gateway.md#13-pilot-plan): shadow mode on staging, shadow mode on one production tenant, budgets enforced for that tenant, then all tenants.

**Exit:** one production deployment where the gateway's daily cost matches the provider's usage within 1%, the added latency meets the target, and shadow mode raised no false refusal for a week. The numbers are published.

### 2. Journal integrity, before any format freeze

- ~~Detect truncation of a run's last entries~~ (done: run heads, signed with `JACKLINE_JOURNAL_KEY`).
- ~~Detect fields added to an entry~~ (done, along with a changed `kind` column).
- Anchor run heads outside the journal, so deleting a whole run is detected.
- Compare the policy and the Jackline version on replay, not only `code_version` (guarantee G9).
- ~~Move the gateway onto the kernel's run journal, so one CLI and one format cover both.~~ (done: gateway calls are `gateway_call` intents/results in the shared `entries`/`heads` format and `jackline` CLI/Python/TypeScript readers can read them; `crates/jackline-gateway/tests/kernel_interop.rs` opens and verifies a gateway journal with the kernel store, and gateway verify covers edited bodies/fields/kinds, truncation and signed heads. Old `jackline-gateway-2` journals are migrated with `jackline-gateway migrate --journal old.db --out new.db`, which verifies the old chain/heads/erasures first and copies calls, payloads, erasures, labels, approvals and controls.)

**Exit:** a test for each kind of tampering that `verify` claims to catch, and one journal format for the library and the gateway. `jackline-journal` and the gateway journal tests cover edited bodies, added fields, changed `kind` columns, removed middle/last entries, rewritten links/heads and signatures; the kernel and gateway share format version `1`.

### 3. Utility

- ~~Quarantined extraction (gateway W6, and its library counterpart): untrusted text goes through a model with no tools, which returns typed fields, and typed fields carry a weaker label that policies can allow.~~ (done: `POST /jackline/v1/extract`, Python/TypeScript `run.extract`, `untrusted_typed` labels and `allow_untrusted_typed` policy opt-in.)
- A published AgentDojo run with a real model, next to the published CaMeL and FIDES numbers.

**Exit:** the defence costs under 10 points of utility against no defence, with no successful action-based attack. Until then, budgets, replay and the journal are the reasons to adopt Jackline; the policy tier is offered as strict.

### 4. Security review

- ~~Fuzz the parsers that read untrusted input~~ (done: six targets in `fuzz/`, a minute each on pull requests and twenty minutes nightly; the first runs found three bugs, all fixed).
- ~~Dependency auditing in CI (advisories and licences), and a software bill of materials with each release~~ (done: cargo-deny, `npm audit` and `pip-audit` on every pull request and weekly; SPDX and CycloneDX SBOMs with each release).
- An outside review of the code against the [security model](security-model.md).

**Exit:** fuzzing runs in CI without findings for a month, and the review's findings are fixed or documented.

### 5. Correctness gaps

- ~~Cut synchronous Python tools off at the run's deadline.~~ (done: sync tools run in a daemon worker thread so `asyncio` deadlines cut the run off and replay consistently; Python can't kill the thread, so late work may finish in the background but loses strict-mode mediation and the run records `DeadlineExceeded`.)
- ~~Test the Windows builds in CI, Python and Node.js~~ (done: `checks.yml` runs Python 3.12 and TypeScript Node 20/22 tests plus demos on `windows-latest`, with cross-platform venv paths and SQLite fallback; release builds Windows wheels and packages). Still to do: publish the Windows npm package (the build exists; publication is blocked by npm's automated false positive on the platform package and needs a follow-up with npm support).
- Test the MCP adapter against real MCP servers.
- A conservative input bound for Claude models (Anthropic's tokenizer isn't public).

**Exit:** none of these is listed under "Known limitations" in the changelog.

### 6. Stability: 1.0

- ~~Freeze the Python and TypeScript APIs and the journal format.~~ (done: Python/TS public export and method freeze tests (`tests/test_api_freeze.py`, `typescript/test/api-freeze.test.ts`), golden format-1 chain hashes in `crates/jackline-core/src/entry.rs`, and frozen SQLite schema/format-version tests in `crates/jackline-journal/src/lib.rs`; [Versioning and support](reference/versioning.md) states the 1.0 contract. The 1.0 release itself still waits on the exit criteria below.)
- ~~A migration command for journals written by 0.x versions.~~ (done for old gateway journals: `jackline-gateway migrate --journal old.db --out new.db` moves `jackline-gateway-2` journals to the shared format with verification, id/timestamp preservation and extra-table copying, without changing the source; tests cover full and missing-column journals, tampering, bad head signatures, overwrite refusal and the CLI. Library journals in format 1 from 0.x already load with field defaults.)
- ~~A deprecation policy and the list of supported Python, Node.js and platform versions.~~ (done: [Versioning, deprecation and supported versions](reference/versioning.md), plus `meta.format_version` checks in the kernel journal and gateway with tests that newer journal versions are refused.)

**Exit:** 1.0 is released, and the changelog has had no "Breaking" entry for two minor versions before it. `scripts/check_release.py`, run by the release workflow, checks version pins, the changelog section format and the 1.0 no-Breaking rule at tag time.

### 7. Operations

- ~~Runbooks for when Redis, the journal disk or the provider fails, matching the `on_error` and `on_journal_error` settings.~~ (done: [Operations and runbooks](guides/operations.md) covers store/journal/provider outages, crash recovery, key compromise, approvals and legal hold.)
- ~~Example dashboards and alerts built on the gateway's Prometheus metrics.~~ (done: `examples/ops/prometheus-alerts.yml` and `examples/ops/grafana-dashboard.json`, validated by `tests/test_ops_examples.py`.)
- ~~A documented and tested deployment with several gateways behind a load balancer.~~ (done: [Operations](guides/operations.md#topology) documents the shared-store topology; existing two-gateway Redis/PostgreSQL integration tests in `tests/gateway.rs` and `tests/federation.rs` cover shared budgets, labels and delegation state.)
- ~~Postgres as a budget store, if a design partner needs it instead of Redis.~~ (done: `[budget_store] kind = "postgres"` shares budgets, run clocks, labels/endorsements/sent calls and crash settlement across gateways; atomic reservations use a per-prefix transaction advisory lock; rustls TLS for remote connections; unit and gateway integration tests run against `JACKLINE_TEST_POSTGRES_URL`, started in Linux CI.)

**Exit:** a new team can deploy the gateway, see it on a dashboard and recover from each failure using only the docs.

## Order

1. **Real-world proof (1) and journal integrity (2), in parallel.** The pilot shows the value, and the format changes have to land before anything is frozen.
2. **Utility (3).** It decides whether the policy tier can be sold on its own.
3. **Security review (4) and stability (6), together.** The review should look at the code that 1.0 freezes.
4. **Correctness gaps (5) and operations (7)** alongside, as the pilot and early users need them.

Progress is tracked in the [changelog](https://github.com/fakiolinho/jackline/blob/main/CHANGELOG.md), whose "Known limitations" list should be empty at 1.0.
