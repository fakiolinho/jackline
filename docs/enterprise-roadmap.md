# Enterprise roadmap

Jackline already provides the hard runtime controls an agent needs: budgets,
capabilities, data-flow policy, approvals, a tamper-evident journal and one
policy/budget/trace line from local development to production and postmortem.
This page turns the findings of the [LangChain 2027 State of Agent
Engineering](https://www.langchain.com/state-of-agent-engineering) survey into
the enterprise work still ahead. The core kernel, gateway, policy engine,
journal and local DevTools stay open source; the operational, team and
compliance layer is where enterprise features live.

## What the survey says

1. **Security and compliance is the #1 blocker to production agents.** 33% of
   respondents name it as the top blocker, up from 16% a year earlier. Agents
   are more autonomous and closer to sensitive data, and single-layer controls
   such as prompt instructions are no longer enough. Governance standards such
   as ISO/IEC 42001 are pushing teams to standardise controls and evidence.
2. **Evals are everywhere, but production regression confidence is low.** 87%
   run evals and 70% use LLM-as-judge, yet only 12% are very confident they
   would detect a meaningful quality regression in production. Only 31% use
   production data to catch regressions and 23% create online evals.
3. **Business logic and company knowledge dominate engineering time.** 41%
   name business logic as the biggest pre-production time sink, and 56% involve
   subject-matter experts in eval workflows. Trace annotations become the
   standard evals measure against, and knowledge connections and memory are
   top harness priorities.

## Where Jackline fits today

- **Enforcement outside the model:** hard budgets, tool grants and narrowing,
  data-flow labels, exact-call approvals, egress policies, delegated
  capabilities, tripwires and kill switches.
- **One line across stages:** replay-backed evals, budgeted LLM judges,
  datasets, annotations, OpenInference/OTLP traces, local DevTools and
  postmortem reports over the same journal, policy and span stream.
- **Audit substrate:** hash-chained journals, signed run heads, redaction,
  retention/erasure, post-quantum evidence export and signed alert webhooks.
- **Framework-agnostic adoption:** gateway for any framework/language, Python
  and TypeScript libraries, MCP support, coding-agent sandboxes and harness
  recipes.

## Gap matrix

| Survey signal | Open-source core today | Team/commercial/future gap |
|---|---|---|
| Security/compliance is the top blocker | Strong runtime enforcement; admin RBAC/OIDC/workload roles/audit; quorum/escalation/Slack approvals; signed policy lifecycle + simulation/gates; anchors/audit export/OTel audit/legal hold/compliance maps | Multi-team/SCIM control plane, fleet policy governance, WORM/S3 archive orchestration, dynamic secret managers, third-party certification |
| 87% run evals; only 12% trust regression detection | Replay evals, budgeted judges, online guardrail worker/alerts, calibration, A/B variant comparison/rollout gate, versioned datasets, DevTools Online evals tab, CI gate | Hosted/distributed online eval fleet, rollout traffic router/experiment registry (commercial control plane) |
| 41% business logic time; 56% SME involvement | Annotation queues/comments/adjudication/agreement, incident review loop, policy recipes, eval promotion, RAG provenance + W6 quarantined extraction | Shared multi-user review/eval store and reviewer roles (commercial), full planner/quarantine split (future) |
| Persistent, autonomous agents | Budgets, journals, approvals, capabilities, cross-host Redis/PostgreSQL delegation/budget state | HA/Helm/operator, scale storage, multi-tenancy (operations/commercial) |
| Agents touch sensitive/customer data | Redaction, retention/erasure, legal hold, labels/egress, file-backed secrets, W6 extraction | Dynamic secret-manager rotation, DLP/residency/BYOK, managed WORM/retention orchestration |
| Enterprise adoption | Scoped/short-lived keys, OIDC, workload subject roles, per-actor attribution, RBAC, audit log, Slack approvals | SCIM, multi-team workspaces, org-wide roles, central fleet governance (commercial) |

## What we miss

### 1. Enterprise identity and governance

- SSO/OIDC/SAML for the admin, DevTools and team UI, with SCIM provisioning.
- Org → team → project → agent → environment tenancy and RBAC roles: owner,
  security admin, policy author, approver, operator, viewer.
- Per-user and per-workload attribution in the journal and audit log, not just
  scoped gateway keys.
- Workload identity (mTLS/SPIFFE/OIDC) and asymmetric capability tokens/JWKS
  in addition to the shared HMAC delegation secret.
- Separation of duties, quorum approvals, break-glass access and emergency
  revocation.
- An agent registry: owner, model, tools, policy version, environment, risk
  tier and last review.

### 2. Policy and compliance lifecycle

- Signed, versioned policy bundles; diff review; approval; promotion from dev
  to staging to production; rollback; drift detection; simulation against
  production journals before rollout.
- Compliance control packs mapping ISO/IEC 42001, SOC 2, EU AI Act and
  GDPR/HIPAA-style controls to policy rules, approval requirements, retention
  settings and evidence exports.
- Full audit evidence export (decisions, refusals, approvals, budget changes,
  policy versions and admin actions) to SIEM, S3/WORM storage and legal hold.
- External anchoring of signed run heads so deleting a whole run is detectable,
  and policy/version comparison on replay.
- Data governance: classification-aware redaction/DLP, per-tenant retention and
  erasure, residency, customer-managed keys/BYOK workflows.
- Dynamic secret-manager integrations (Vault, AWS/GCP/Azure Secret Manager)
  with rotation and hot reload beyond mounted `*_FILE` secrets.

### 3. Production quality guardrails

This is the clearest product opportunity: Jackline already sits on the runtime
path and owns the journal/trace/eval line.

- Online, sampled evals and LLM judges attached to live runs/spans, with hard
  per-run and per-tenant budgets and async execution.
- Quality tripwires and statistically meaningful regression alerts wired into
  the existing alerting system.
- Canary/shadow/A-B experiments across prompt, model and policy versions, with
  replay/eval gates before promotion.
- Judge operations: calibration against SME labels, agreement metrics,
  versioned rubrics and judge cost/quality reporting.
- Turnkey CI/CD gates (replay + evals + policy simulation + policy diff) and
  shareable reports.
- Scale storage for journals, traces and eval reports beyond local SQLite/JSONL
  and loopback DevTools (e.g. Postgres/object store, retention/TTL, search).

### 4. SME annotation and knowledge workflows

Do not build a generic knowledge base. Build the feedback and context
governance loop around company knowledge:

- Multi-user annotation queues: shared store, comments, bulk assign/status,
  review/adjudication, inter-annotator agreement, dataset versioning and
  golden/holdout sets.
- SME reviewer roles and incident → annotation → eval → policy loops.
- Safe knowledge/RAG context: document provenance labels, source allow-lists,
  per-source trust policy and quarantined extraction to raise useful task
  completion without allowing prompt injection to reach effects.
- Approval operations: built-in queue/UI, Slack/Teams/Jira/ServiceNow
  integrations, escalation, expiry and quorum approvals.

### 5. Deployment, operations and scale

- Shared Redis/PostgreSQL delegation ledger for cross-host capability state.
- Helm chart/Kubernetes operator, load-balanced gateway deployment, Prometheus
  dashboards, runbooks, backup/restore and DR.
- Kubernetes network policies, host egress firewall integration, image/binary
  authorization, signed images, SBOM/attestation.
- FinOps: team/customer cost allocation, forecasting, budget alerts and spend
  anomaly reports.
- External security review and SOC 2 / ISO 27001 / ISO 42001 readiness.

## Build plan

### Phase 1 — Enterprise adoption blockers

Immediate slices, in order:

1. **Admin RBAC, actor attribution and audit log** (implemented): named admin
   keys with roles (`viewer`, `approver`, `operator`, `admin`), authenticated
   actor identity on approval decisions, audit entries for every admin action,
   and `GET /jackline/v1/admin/audit`.
2. **SSO/OIDC admin authentication** (implemented): OIDC discovery/JWKS
   verification, group-to-role mapping, exact-`sub` role mapping for
   workload/service-account tokens and actor attribution. Still next: SCIM
   provisioning and built-in mTLS ingress (use a proxy cert-to-token
   exchange in the meantime).
3. **Policy lifecycle** (in progress): semantic policy versions, recorded
   journal history, `policy load` audit entries, `policy check` drift gates,
   `policy diff` semantic review, Ed25519 signed policy bundles with fail-closed
   `serve --policy-signature` verification, a local bundle store with
   promotion/rollback history, `policy simulate` pre-rollout replay over full
   or metadata-only recorded calls and a `policy promote --journal
   --max-new-refusals` simulation gate are implemented. Still next: policy
   promotion approval workflow.
4. **Approval queue and integrations** (implemented core): journaled approval
   queue with admin API/CLI and RBAC guards, approvals audited, signature
   alert webhooks with Slack/Teams payload formats (`[alerts] format`), quorum
   approvals (`required_approvals` + `approval_votes`), escalation
   tiers/events (`approval_escalated`), enriched queue detail APIs and the
   DevTools **Approvals** tab with a server-side admin proxy and Slack
   interactive Approve/Deny buttons with signed requests and mapped approvers
   are done. Still next: native interactive Teams/PagerDuty/Jira connectors.
5. **Compliance evidence pack** (in progress): offline `audit export`
   (JSON/JSONL for SIEM) with journal verification, signed external
   `anchor export|verify` for deleted-run/head detection and
   [compliance control maps](compliance/control-maps.md) are implemented,
   and `[otel] audit = true` streams admin audit and `policy.load` events to
   OTLP `/v1/logs` for live SIEM/collector ingestion, and journal legal holds
   (`hold set|clear|status`, admin API, audit entries) pause retention
   pruning. Still next: S3/WORM archive integration and third-party
   certification/audit.
6. **Dynamic secret managers and cross-host delegation ledger** (cross-host
   ledger implemented): `[budget_store]` Redis/PostgreSQL now also stores
   delegation sub-budget/step/completion/parent-hold state with atomic
   updates across hosts. Dynamic secret-manager clients/dynamic credentials
   beyond mounted `*_FILE` are still next.

### Phase 2 — Quality and knowledge moat

7. **Online eval guardrails** (in progress): sampled production code/LLM-judge
   evals over live journals, idempotent JSONL results and signed
   `quality_eval_failed`/rolling-window `quality_regression` alerts are
   implemented in `jl.online_evals` + `jackline online-evals`, and
   `jl.evals.calibrate_judge`/`jackline eval --calibrate` reports confusion,
   agreement/kappa and disagreements against SME labels, `jackline gate`
   combines evals, calibration thresholds and library policy simulation as a
   turnkey CI/CD gate, and `jl.evals.compare_variants` /
   `rollout_gate` + `jackline rollout-gate` compare A/B prompt/model/policy
   reports with regression, coverage and pass-rate gates; DevTools adds an
   Online evals tab for online guardrail summaries and recent failures. The
   open-source individual workflow is complete; live fleet canary/shadow
   traffic routing and the experiment registry belong to the commercial
   team/control-plane layer.
8. **Team annotation/eval workflow** (in progress): append-only annotations
   with status/assignee queues, review comments (`comment` + DevTools comment
   API), bulk workflow updates, reviewer adjudication (`adjudicate`),
   inter-annotator agreement (pairwise percent agreement + Cohen's kappa),
   annotation-to-eval promotion, content-hash dataset versioning with
   deterministic golden/holdout splits (`save_dataset`/`load_dataset`/
   `split_dataset`, eval report dataset metadata) and the incident → eval →
   policy review loop (`jl.incident` / `jackline incident`, per-run promotion
   and candidate-policy simulation) are implemented. The open-source
   single-user workflow is complete; shared multi-user review store and
   reviewer roles belong to the commercial team/control-plane layer.
9. **Safe context/RAG governance and quarantined extraction** (open-source
   core implemented): provenance-tagged document labels
   (`jl.document`/`document` in TypeScript), per-source trust
   (`trusted`/`untrusted`), source-aware `block_source`/`blockSource` flow
   rules and quarantined extraction (W6: `run.extract`, gateway
   `/jackline/v1/extract`, schema-constrained `untrusted_typed` fields with
   `allow_untrusted_typed` opt-in, journaling and replay) are implemented. The
   wider planner/quarantine split (keeping untrusted text out of the deciding
   model entirely) remains research/future work.

### Phase 3 — Enterprise operations at scale

10. **Scale storage and multi-tenancy** for journals, traces and evals;
    hosted or self-hosted enterprise control plane.
11. **Agent inventory/risk registry**, cost showback, HA/Helm/operator,
    Kubernetes egress/binary authorization, runbooks/dashboards, certifications
    and outside review.

## Open-source and commercial split

**The core is MIT-licensed and complete for one individual developer or solo
operator on a single project/gateway, and every capability shipped in this
repository today stays open source.** An individual experimenting, building an
agent or running a single-operator production setup should not need an account,
seat, sales call or commercial service. Team and organisation collaboration is
the commercial boundary. That includes
the kernel, gateway, native TOML policy engine, journal, Python/TypeScript
libraries, CLI, local DevTools and embedded drawer, approvals (exact-call,
quorum, escalation, Slack and admin APIs), admin RBAC/OIDC/workload roles and
audit log, policy versions/diff/signed bundles/simulation/promotion gates,
anchors/audit export/control maps/OTel audit stream/legal hold, online evals,
judge calibration, rollout gates, incident review loop, annotations/comments/
adjudication/agreement, versioned datasets, quarantined extraction (W6),
framework recipes and `jackline init`/`jackline dev`. We do not later move
these behind a commercial licence or remove them from the MIT packages.

**The commercial product is for teams and organisations: a separate, additive
control plane and enterprise service**, not a feature-gated version of the
library:

- multi-team/multi-tenant workspaces, org → team → project → environment
  administration, SCIM provisioning, reviewer/approver roles and shared
  multi-user annotation/eval queues;
- a central fleet policy registry: cross-gateway promotion/approval/canary
  orchestration, experiment registry, drift dashboards and enterprise audit
  reporting;
- managed/long-term SIEM/OTel audit streams, S3/WORM archive integration,
  retention/legal-hold orchestration across fleets and packaged compliance
  evidence;
- enterprise connectors (Jira/ServiceNow/Teams/PagerDuty interactive workflows,
  dynamic secret-manager rotation) and hosted or self-hosted scale storage,
  HA/Helm/operator deployment;
- support/SLA, training, deployment/security-review assistance and
  certification/audit support.

New commercial code lives in separate services/packages (or a separate
repository) and consumes the same open inputs and formats: TOML policy
configs, SQLite journals, JSONL eval/audit exports and OTLP/OpenInference
traces. The open-source project stays fully usable and self-hostable without
the commercial service.

## What not to build

- Do not build another agent framework or generic observability platform;
  export OTel/OpenInference to Phoenix, LangSmith, Langfuse, Datadog, Grafana
  and other collectors.
- Do not build a full knowledge base; build context governance, provenance and
  eval feedback loops.
- Do not lead with strict labels alone while utility is 35% versus 90%
  undefended; pair labels with shadow mode, approvals, quarantined extraction
  and clear policy tiers.
- Do not chase compliance frameworks before identity, evidence export and
  policy lifecycle exist.

## Success measures

- An enterprise can run a pilot with named humans/workloads, least-privilege
  admin roles and an audited approval trail without sharing a static admin key.
- Policy changes are reviewed, simulated and promoted with evidence.
- A production regression is detected by an online quality guardrail and
  alerts the owning team before users report it.
- An auditor can verify a window of agent activity from external evidence and
  an anchored journal.
- The core open-source install remains a single gateway or library with no
  enterprise control plane required.
