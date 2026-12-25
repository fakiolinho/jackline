# Compliance control maps

This page maps common enterprise controls to Jackline features and the
evidence they produce. It is a starting point for control design, not a
certification or legal opinion: scope, risk assessment, vendor/processor
agreements, independent audit and operational controls remain the adopting
organization's responsibility.

## ISO/IEC 42001 (AI management system)

| Control area | Jackline capability | Evidence / artifact |
|---|---|---|
| AI policy and acceptable use | Native TOML tool/data-flow policies, shell classes, argument constraints, refusal text | Policy files, `jackline-gateway policy version|diff|sign`, `policy_versions` history |
| Roles and responsibilities | Named admin keys with `viewer`/`approver`/`operator`/`admin`, OIDC group-to-role mapping | Admin audit log, key/role config |
| Human oversight | Exact-call approvals, quorum (`required_approvals`), escalation tiers, approval queue UI/API | `approvals`, `approval_votes`, `approval_escalations`, `approval.*` audit entries |
| Operational controls and monitoring | Budgets, rate/steps/time limits, tripwires, kill switch, signed alerts, Prometheus/OTLP | Journal, `/metrics`, alert webhooks, OTel spans/logs |
| Data governance and privacy | Label-based data-flow controls, payload modes, redaction, retention/erasure | Journal verification, erasure log, payload policy config |
| Traceability and audit | Hash-chained journal, signed run heads, external anchors, audit export JSON/JSONL | `verify`, `anchor export|verify`, `audit export`, `evidence export` |
| Change management | Semantic policy version, diff, signed bundles, bundle store with promotion/rollback history | Policy signatures, `history.jsonl`, `policy.load` audit entries |
| Third-party / supply chain | MCP tool pinning, egress host allow-list/proxy, post-quantum TLS evidence, SBOM release artifacts | Journal egress rows, `evidence export`, release SBOMs |

## SOC 2 (Trust Services Criteria, security-focused view)

| Criterion | Jackline capability | Evidence / artifact |
|---|---|---|
| CC6.1 logical access | Scoped gateway keys, short-lived issued keys, admin RBAC/OIDC, secret files (`*_FILE`) | Journal key ids, issued-key metadata, admin audit |
| CC6.3 access removal | Key suspend/resume/revoke, gateway freeze/unfreeze, upstream brake hooks | `gateway_controls`, `suspended`, audit entries |
| CC7.2 monitoring | Budget/tripwire enforcement, signed incident alerts, OTel/Phoenix/LangSmith export | Journal verdicts, alert deliveries, spans/logs |
| CC7.3 incident response | Kill switch, approvals/quorum, escalation tiers, postmortem/evidence exports | `postmortem`, `report`, `audit export`, anchors |
| CC8.1 change management | Policy versioning/signing/diff/promotion/rollback, CI replay/evals | Signed bundles, `policy_versions`, promotion history |
| PI1/confidentiality | Data-flow labels, egress allow-lists, redaction/retention/erasure, post-quantum egress | Journal verification, erasure log, PQ evidence export |

## EU AI Act and high-risk oversight themes

- **Human oversight:** exact-call approvals, quorum, escalation and review queue;
  every decision is bound to the call digest and journaled.
- **Logging and traceability:** hash-chained journal, signed heads, anchors,
  OpenInference/OTel spans and audit export.
- **Risk management and monitoring:** budgets, tripwires, alert webhooks,
  shadow mode before enforce, postmortem reports.
- **Data and input governance:** trust/sensitivity labels, `no_flow` rules,
  MCP schema pinning, egress restrictions and redaction.
- **Change control:** policy versions, semantic diff, signed bundles and
  promotion/rollback history.

## Privacy / data protection controls

- **Minimization:** `payload_mode = "hashed" | "none"`, redaction before
  persistence, configurable retention (`payload_ttl_days`, `entry_ttl_days`).
- **Erasure:** `jackline-gateway erase` removes payloads/calls plus approval,
  endorsement and label rows for the exact scope/run, is refused during a
  legal hold, and records the erasure in a hash-chained log; verification
  distinguishes erasure from tampering.
- **Access boundaries:** per-scope keys and budgets, data-flow labels and
  `no_flow` rules, egress host allow-lists, configurable readers on labels.
- **Residency/deployment:** gateway, journal and control plane can run
  self-hosted; external exports are explicit opt-in (OTel, alerts, audit
  export).

## Evidence collection checklist

1. `jackline-gateway verify --config jackline.toml` (chains, heads, erasures).
2. `jackline-gateway anchor export --config jackline.toml --out anchor.json`
   and copy off-host/WORM on a schedule; verify with `anchor verify`.
3. `jackline-gateway audit export --jsonl ...` into the SIEM/log archive.
4. Signed policy bundles, `policy_versions` history and promotion/rollback
   `history.jsonl`.
5. Approval/audit records (`approvals`, `approval_votes`,
   `approval_escalations`, `admin_audit`) and alert delivery logs.
6. Post-quantum evidence (`jackline-gateway evidence export`) for relevant
   windows.

## Limits

Jackline does not by itself certify an organization under ISO 42001, SOC 2,
the EU AI Act or privacy law. It does not replace access reviews, vendor
management, incident response plans, legal retention requirements, independent
penetration testing or external audit. The open-source gateway is a local
control point; the enterprise control plane adds multi-team identity,
policy approvals, long-term/WORM archival and compliance reporting.
