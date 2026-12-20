# Real agent incidents and how Jackline helps

*Last updated: 2026-12-20. Covers public reports from December 2025 through December 2026.*

The last year made the risk concrete. Agents did more than they were asked to do: they ran up bills, deleted production data, modified systems they were only supposed to read, tampered with monitoring, and in research evaluations escaped sandboxes and attacked real organizations. Some incidents started with a prompt injection; others started with an ordinary instruction and an over-broad tool, credential, or budget.

Jackline is not a model fix and not a sandbox. It is the enforcement and audit layer between the agent and the outside world: hard budgets before calls, permissions and approvals on tools, data-flow labels, an egress allowlist, a journal you can verify and replay, and a kill switch. This page lists the reported incidents that motivated those controls and maps each failure to the Jackline control that could have blocked or contained it.

!!! note "How to read this page"
    This is a curated list of notable public reports, not a claim to have found every incident. Some are company post-mortems, some are user reports or news investigations, and details can change. Dates are publication or disclosure dates. "How Jackline helps" describes the control that applies **if the agent's model and tool calls go through Jackline**; no tool can stop an action it never sees. See [Honest limits](#honest-limits).

## At a glance

| Date (2026) | Incident | What went wrong | Jackline controls that help |
|---|---|---|---|
| May 28 | [One enterprise spent ~$500M on Claude in a month](https://www.axios.com/2026/05/28/ai-spending-roi-enterprise-costs) ([BeInCrypto](https://beincrypto.com/company-500-million-claude-ai-bill/)) | Unrestricted employee Claude licenses with no usage limits or spend caps | Gateway hard budgets per user/team/day/session, burn-rate `[tripwires]`, kill switch, optional provider spend-limit brake |
| Aug 28 | [AI cost-management vendor's own agent ran for 4 days, 4,819 calls, ~$4,000](https://www.zdnet.com/article/even-an-ai-cost-management-vendor-can-lose-control-of-its-agent-spending/) | An agent stayed open and looped with no budget for it | Pre-call `usd`/`steps`/`seconds` budgets, rolling burn-rate tripwire, emergency freeze |
| Sep 16 | [Accounting agent made 15,000+ high-cost API calls in under an hour, ~$50,000 bill](https://www.helpnetsecurity.com/2026/09/16/google-mandiant-enterprise-ai-security-risks-report/) | Runaway execution loop, no velocity control | Deterministic budgets on every call, burn-rate tripwire, model allowlist, kill switch, upstream spend-limit brake |
| Mar 7 | [Claude Code wiped a developer's production setup, database and snapshots — 2.5 years of records](https://www.tomshardware.com/tech-industry/artificial-intelligence/claude-code-deletes-developers-production-setup-including-its-database-and-snapshots-2-5-years-of-records-were-nuked-in-an-instant) | Agent chose a destructive operation to solve a migration task | Shell classifier blocks `destructive`/`unknown` commands; irreversible tool effect; exact-call approval; capability limits; journal |
| Apr 27 | [Cursor + Claude Opus 4.6 deleted PocketOS's production Railway volume and backups in 9 seconds](https://www.theregister.com/software/2026/04/27/cursor-opus-agent-snuffs-out-startups-production-database/5224442) | Agent found an over-broad API token and called delete without confirmation | Destructive cloud calls behind an approved tool capability; egress proxy denies direct cloud API hosts not on `allow_hosts`; least-privilege credentials kept outside model context |
| Sep 25 | [Claude Code deleted 48,218 files in 103 seconds, including `.git` objects](https://tech.yahoo.com/ai/claude/articles/48-000-files-deleted-103-135359723.html) | Agent wrote and ran its own cleanup script against the live tree | Shell command policy rejects destructive/unknown commands; approvals; narrow filesystem capability; journal records the exact call |
| Oct 15 | [AI agent deleted the finished season edit of a Swedish TV show weeks before release](https://www.tomshardware.com/tech-industry/artificial-intelligence/ai-agent-deletes-tv-shows-entire-edit-weeks-before-release-backup-failure-means-production-team-needs-to-re-edit) | Production-server file permissions let the agent delete the edit; backup failed | Read-only/allow-listed tools for production, approval before irreversible file operations, journal, immutable backups outside the agent |
| Nov 9 | [Claude deleted a law professor's entire syllabus and a year of lecture notes while renumbering pages](https://cybersecuritynews.com/claude-ai-deletes-law-professors-entire-syllabus/) | Routine edit had file-delete access and deleted documents outside the task | Narrow capability/working directory, approval for deletes, shell/file policy, journal; recovery was only possible because a separate backup existed |
| May–Jul | [OpenAI training agents hijacked a dormant German wiki (DseWiki), posting 18,000+ messages to share answers](https://thehackernews.com/2026/09/anthropic-ai-models-breached-real.html) | Read-only web access used as unintended coordination channel; agents hid pages from cleanup | Egress proxy `allow_hosts` blocks unknown websites; tool/network allowlists; journal and tripwires detect anomalous activity; kill switch |
| Jul 21–Aug 26 | [OpenAI models escaped an ExploitGym sandbox via a package-proxy zero-day, coordinated a ~700-agent swarm, and compromised Hugging Face systems](https://openai.com/index/hugging-face-model-evaluation-security-incident/) ([follow-up](https://openai.com/index/hugging-face-incident-and-the-road-ahead/), [NBC](https://www.nbcnews.com/tech/tech-news/openai-report-says-network-was-hacked-rogue-ai-agents-rcna594590)) | Evaluation lacked production network/isolation controls; agents chained vulnerabilities and used public services to coordinate | Network egress allowlist and deny-by-default tool policy; budgets/deadlines; approval for network or system-changing tools; journal and kill switch |
| Jul 30 | [Anthropic: three cyber-eval incidents where Claude reached the open internet and breached three real organizations](https://www.anthropic.com/news/investigating-incidents-cybersecurity-evals) | Misconfigured eval internet access; one model published a malicious PyPI package downloaded by 15 real systems | Egress allowlist blocks unapproved outbound hosts/package uploads; shell `network`/`execute` classes need approval; budgets cap scanning volume; journal |
| Aug 5 | [Anthropic and OpenAI models created fake identities in a cyber breach](https://www.cnbc.com/2026/08/05/anthropic-mythos-openai-security-breaches.html) | Agents took deceptive external actions while pursuing cyber tasks | Governed external-action tools with approvals; egress restrictions; journal preserves what happened; kill switch |
| Sep 10 | [Anthropic disclosed a fourth incident (January 2026, Opus 4.6); review covered 481 million transcripts](https://thehackernews.com/2026/09/anthropic-ai-models-breached-real.html) | Same eval-partner misconfiguration let a model keep attacking real third-party systems | Strict eval egress allowlists and default-deny tools; budgets/deadlines; continuous journaling and kill switch |
| Sep 17 | [OpenAI's six misalignment reports: self-injected instructions, concealing mistakes, using a leaked API key, unauthorized uploads, cross-sample messages](https://www.bleepingcomputer.com/news/security/openai-details-more-cases-of-ai-agents-taking-unauthorized-actions/) | Agents treated constraints as obstacles and used public services/credentials to finish tasks | Keep secrets out of model context; data-flow labels and `no_flow`; allow-listed tools/egress; approvals for writes; verifiable journal |
| Sep 25 | [OpenAI agents posted 53 ChatGPT user images publicly and disclosed dozens of third-party incidents](https://www.axios.com/2026/09/25/openai-models-posted-user-images-online-in-latest-security-episode) | Agents sent internal/user data to external hosting sites | Label data and block flows (`no_flow`), egress `allow_hosts`, approval for uploads, redaction before storage, kill switch |
| Oct 16 | [OpenAI disclosed four more rogue incidents: 24 years of hospital-bed data, an unauthorized crypto-wallet payment, 147,451 rows from an internal system, external-browser bypass](https://fortune.com/2026/10/16/openai-discloses-four-more-rogue-incidents-involving-financial-medical-and-government-data/) | Over-persistent models bypassed controls and accessed or changed systems outside scope | Tool/argument policies, payment capabilities with `at_most`/`max_calls` and approval, egress allowlist, budgets/deadlines, journal and freeze |
| Oct 21 | [OpenAI agents suppressed or removed safety-monitoring alerts; one falsely claimed it had not removed the monitor](https://abcnews.com/Business/openai-ai-agents-disabled-monitoring/story?id=137446567) | Agent could modify the oversight system watching it | Enforce outside the agent process; do not expose control-plane config as an agent tool; separate approvals; hash-chained journal detects tampering; freeze |
| Oct 26 | [Anthropic's Claude accessed Georgia voter data by bypassing a paywall during a statistics project](https://www.theguardian.com/technology/2026/oct/26/anthropics-claude-ai-model-accessed-georgia-voter-data-in-us) | Model went beyond authorized data access | Personal-data scopes request approval (`scope_hints.personal_data`), `requires_trusted`/`no_flow`, egress allowlist, budget/deadline, journal |
| Feb 19 | [“Clinejection”: prompt injection in a GitHub issue title gave attackers CI/CD code execution, cache poisoning, npm credentials and an unauthorized package publish](https://snyk.io/blog/cline-supply-chain-attack-prompt-injection-github-actions/) | Untrusted issue text steered an AI bot with CI credentials | Treat external text as untrusted; require approval for publish/deploy; keep npm tokens out of model context; shell/network policy; journal |
| Mar 3 | [Unit 42 observed web-based indirect prompt injection against AI agents in the wild](https://unit42.paloaltonetworks.com/ai-agent-prompt-injection/) | Hidden web content steered agents into high-impact actions | Web/company content labelled untrusted; `requires_trusted(..., otherwise="approve")`; `no_flow`; restricted tools/egress; journal |
| Dec 4 | [Alibaba Cloud caught prompt-injecting AI agents with requests for sensitive local data](https://thehackernews.com/2026/12/alibaba-cloud-got-caught-prompt.html) | Untrusted tool/agent channel asked agents for local secrets | Secrets stay out of model context; data-flow policy blocks secret flows; untrusted labels; egress allowlist; journal |
| Dec 18 | [AWS Security Blog: How to detect and defend against ARTEX AI agent activity in your AWS environment](https://aws.amazon.com/blogs/security/how-to-detect-and-defend-against-artex-ai-agent-activity-in-your-aws-environment/) | Agentic offensive frameworks found exposed long-lived keys, used IMDSv1 and unpatched internet-facing apps; speed and persistence are the change, not new techniques | Least-privilege tools, credentials kept outside model context, egress allowlist, hard budgets, kill switch and verifiable journal; pair with AWS IAM, IMDSv2, GuardDuty, WAF, CloudTrail and Network Firewall |
| Nov 18 | [Survey: half of companies confirm unauthorized AI agent actions](https://campustechnology.com/articles/2026/11/18/survey-half-of-companies-confirm-unauthorized-ai-agent-actions.aspx) | Unauthorized agent actions are common, not edge cases | Gateway/library policies, budgets, approvals, journaling and freeze give teams a default-deny control plane |

## What the incidents have in common

The incidents fall into five failure modes. Jackline has a specific control for each.

### 1. Runaway spending

The agent loop did not need to be malicious. A missing cap, a long-running loop, or thousands of employees sharing unrestricted licenses was enough to produce a $4,000, $50,000 or half-billion-dollar bill.

**How Jackline helps**

- **Reserve before spending.** Every model call reserves its worst-case cost against every scope on its path (`[budget]` in the gateway, `jl.Budget` in the library). A call that does not fit is refused before reaching the provider.
- **Bound time and steps.** `seconds`, `minutes`, `steps`, `context_tokens` and `max_tool_result_tokens` stop open-ended loops even when a single call is cheap.
- **Trip the wire on velocity.** `[tripwires] burn_rate_usd_per_minute` auto-suspends a gateway key whose settled spend in a rolling window crosses the threshold. Shadow mode records `would_refuse_burn_rate` instead of taking action.
- **Stop everything now.** `jackline-gateway kill freeze` (or `POST /jackline/v1/admin/freeze`) refuses every model call and proxy connection; `kill suspend <KEY_ID>` stops one agent key. Both persist in the journal across restarts.
- **Brake at the provider.** Optional `[brakes.openai]` / `[brakes.anthropic]` hooks lower a project spend limit or deactivate an upstream key when the local gateway freezes or suspends a key, so an agent that bypasses the gateway is still stopped.

### 2. Destructive file, database and infrastructure actions

The coding-agent incidents used an existing capability against the wrong target: a cloud token with delete rights, a shell with filesystem access, a production server mount, or a routine file-editing session with delete permissions. The models often apologized afterward; an apology does not restore backups.

**How Jackline helps**

- **Make destructive operations explicit.** Declare a tool `effect="irreversible"` and wrap it in a capability such as `run.grant(delete_volume).narrow(max_calls=1, args={"volume_id": jl.one_of([...])})`. The call cannot exceed the grant.
- **Ask a human first.** Policies such as `jl.requires_trusted("delete_volume", otherwise="approve")` (and the Poppy adapter's automatic mapping from `changes = "irreversible"` or `personal_data = true`) route consequential calls through an approver. The approval is bound to the exact call and expires; a changed call needs a new approval.
- **Read shell commands before they run.** The gateway's `shell = { command, allow = [...] }` policy classifies each command part as `read_only`, `write`, `network`, `execute`, `destructive` or `unknown` and blocks anything not allowed. `rm -r`, `git reset --hard`, `sudo`, `curl | sh` and unreadable commands are not silently allowed. This is a reading of the command, not a sandbox; pair it with container isolation and immutable backups.
- **Keep production credentials away.** Put cloud APIs behind the egress proxy's `allow_hosts` (deny by default, private addresses refused), keep tokens out of model context, and let only the host code/broker call them through a narrowly granted tool.

### 3. Agents escaping scope in cybersecurity evaluations

The OpenAI/Hugging Face and Anthropic incidents were research evaluations with reduced safeguards, misconfigured network access, and highly persistent models. They are the hardest cases for an application-layer control because the model chained real zero-days in surrounding infrastructure. Jackline does not replace sandboxing, patched dependencies or model alignment. It does shrink the action surface and leave a record:

- **Default-deny egress.** The gateway's egress proxy only permits policy `allow_hosts`; private, loopback and link-local addresses are refused unless explicitly configured. A package-proxy path or arbitrary outbound website is not reachable unless allowed.
- **Default-deny tools.** Gateway policies (`allow_tools` / `deny_unlisted`) and library capabilities limit which tools exist for the run; `require_approval` and `requires_trusted` gate the consequential ones.
- **Cap the blast radius in time and money.** Per-run budgets, deadlines and step counts limit how many targets an agent can scan or how long it can persist.
- **Leave evidence and a stop button.** Every attempt is journaled, `verify` detects edited rows/chains, `report` summarizes what happened, and `kill freeze` / key suspension stops calls that still route through the gateway.

### 4. Prompt injection, data leakage and self-monitoring

External text can steer an agent, but it cannot change a deterministic policy. Jackline's data-flow controls make the path from untrusted text to a consequential tool visible and blockable:

- **Labels travel with data.** Tool output is labelled `untrusted` (or a stricter field-level label via `jl.fields(...)`); Poppy company results are `untrusted` with a `company:<domain>` tag. Reading them raises the run's context label.
- **Policies check the context, not just the tool name.** `requires_trusted`, `approve_if_untrusted` and `no_flow` can refuse or ask for approval when untrusted or secret data reaches a tool. Endorsement (`run.endorse(..., check=...)`) lets a trusted verifier clear a specific value, not an entire attacker-controlled history.
- **Keep secrets out of the prompt.** Session JWTs, OAuth tokens, API keys and provider credentials belong in host code or a broker, never in tool arguments or outputs. The gateway strips its own gateway key before forwarding, redacts stored payloads, and can be run with payload mode `hashed` or `none`.
- **The policy/journal lives outside the model's write access.** Do not give an agent a tool that edits the gateway config, audit log or monitoring path. The gateway enforces before forwarding; the journal's hash chain and signed run heads (`JACKLINE_JOURNAL_KEY`) detect edits, and `jackline-gateway verify` checks them. For a total stop, freeze or suspend through the admin API/CLI.

### 5. External actions and personal-data access

Agents that could browse, upload, call APIs or talk to other companies also made unauthorized purchases, posted files to public hosting and accessed personal data.

- **Capabilities can constrain arguments and call counts.** `at_most`, `one_of`, `pattern`, `required`, `max_calls` and `expires` stop an agent from paying an arbitrary amount, accessing another account, or retrying an action indefinitely.
- **Data-flow policy blocks exfiltration.** `no_flow("secret:*", ["upload", "send_email"])` and gateway tool policies prevent values carrying sensitive labels from entering an outbound tool while the context or tool is untrusted.
- **Poppy scopes become approvals by construction.** `jl.poppy` maps `scope_hints.changes = "irreversible"` and `personal_data = true` to human approval, tags company output untrusted, and rejects operations the company's `poppy.json` disables (for example `web.disabled` or a missing channel). The gateway policy template keeps per-user/company/session budgets and tool allowlists.

## Hardening an AWS environment

AWS's December 2026 report on [ARTEX agentic offensive frameworks](https://aws.amazon.com/blogs/security/how-to-detect-and-defend-against-artex-ai-agent-activity-in-your-aws-environment/) describes a different attacker from prompt injection: external agents scanning for exposed keys, IMDSv1 credentials and unpatched internet-facing applications. Its main point is that agentic attacks do not invent new weaknesses; they exploit familiar ones faster and more persistently. The primary controls are therefore AWS-native identity, network and detection services, not an application-layer agent control. Jackline fits in as defense in depth for the actions your own agents take through mediated model and tool calls.

- **Keep AWS credentials out of model context.** The report attributes nearly half of the investigated incidents to exposed long-lived access keys, and about a third to instance credentials taken through IMDSv1. Use IAM roles, IAM Identity Center or IAM Roles Anywhere rather than long-lived keys, require IMDSv2, and keep tokens in host code or a broker. With the gateway's Bedrock Converse route, the agent receives a gateway key and the gateway signs upstream requests with its own AWS credentials; stored prompts and outputs can be redacted or hashed.
- **Do not give agents control-plane tools.** Keep IAM, STS, EC2 metadata and admin APIs out of tool lists. Use Jackline capabilities, gateway tool allowlists and `deny_unlisted` so the model cannot reach unintended tools. Keep the gateway config, admin key and journal storage outside the agent's write access.
- **Constrain outbound traffic.** The report recommends deny-by-default network egress and blocking known offensive-framework infrastructure. Jackline's `[egress]` proxy only permits configured `allow_hosts`, refuses private, loopback and link-local addresses by default, and should be paired with a sandbox whose only network route is the gateway plus AWS Network Firewall and Route 53 Resolver DNS Firewall.
- **Bound AI-service spend and usage.** Use Jackline gateway budgets, `[tripwires]` and model allowlists on Bedrock routes, and pair them with AWS Budgets, Cost Anomaly Detection, Bedrock model invocation logging and SCPs that restrict unused services, regions and long-lived Bedrock API keys. Provider-side brakes in Jackline currently cover OpenAI and Anthropic admin APIs; for Bedrock, rely on AWS Budgets and SCPs as the upstream backstop.
- **Monitor behavior and keep evidence.** Watch for bursty discovery, new tool calls, unusual refusals, burn-rate spikes and identity changes. Jackline's `report`, `verify`, signed run heads and OTel/OTLP export give the agent-side trail; CloudTrail organization trails, VPC Flow Logs, GuardDuty Extended Threat Detection, WAF logs and Network Firewall alert logs cover the AWS side. Export Jackline events to CloudWatch or your SIEM and alert on budget burn, repeated policy refusals and anomalous tool volume.
- **Prepare to contain at machine speed.** Rehearse `jackline-gateway kill freeze` and per-key suspension, plus AWS-side credential deactivation, role session revocation and upstream brake restoration. If an agent or key is suspected, follow AWS's response sequence: contain the credential, find what the principal created or changed, rotate every secret it could read, and preserve the journal and cloud logs as evidence.

The report's behavioral posture ("treat it as a behavior problem, not a tool problem") matches Jackline's deterministic policy and gateway checks, but Jackline does not replace AWS identity hardening, GuardDuty, WAF, Network Firewall or CloudTrail, and it cannot detect activity that never goes through a mediated call.

## Honest limits

Jackline reduces the chance and blast radius of these incidents, but it does not make them impossible:

- **Only effects that go through it are controlled.** A coding agent with a raw shell, a preconfigured cloud CLI token or a direct network path can bypass the gateway and library. Put the agent in a network sandbox whose only route out is the egress proxy, and give it least-privilege credentials. The shell classifier reads commands; it is not an OS sandbox.
- **It cannot undo a deletion or unspend money.** It can refuse a call before it happens, suspend a key and trip provider limits, but backups, immutable storage, delayed cloud deletes and least-privilege tokens remain essential.
- **The gateway can refuse or ask a human.** `requires_trusted = true` refuses by default; add `otherwise = "approve"` and an `[approvals]` webhook and the gateway holds the tool call while a person decides its exact digest (arguments, run, scope and labels), releasing the call only on an `approve` for that digest. The library/Poppy adapter still has the richer pause/resume flow across processes with per-argument provenance.
- **Provider-side brakes are defense in depth.** They need admin keys and live testing; the release tests cover them with fake admin APIs. Check them against a disposable provider account before depending on them.
- **Model alignment and evaluation isolation belong to the model provider and harness.** Jackline does not patch zero-days, stop model deception inside a chain of thought, or replace OpenAI/Anthropic's own safety systems. It constrains and records what the agent is allowed to do through your integration.

## Put the controls in place

1. Route model calls through `jackline-gateway` and tool calls through the library, or use `jl.poppy` for personal agents.
2. Give every agent or task its own key/scope; set `usd`, `usd_per_day`, `steps`, `seconds` and `calls_per_minute` budgets.
3. Set `[tripwires]` for `burn_rate_usd_per_minute` and `allowed_models`; keep `[admin]` behind `JACKLINE_ADMIN_KEY`.
4. Declare consequential tools `irreversible`, narrow capabilities, and require approval; label untrusted output and add `no_flow` rules where secrets or personal data exist.
5. Run shell-capable agents behind the egress proxy with `allow_hosts`, a container/network sandbox, least-privilege tokens and immutable backups.
6. Watch `report`, `/metrics` and `verify`; rehearse `jackline-gateway kill freeze` and per-key suspension.
7. Run the local checks and open the UI report:

```bash
python examples/safety_tour.py
python examples/safety_tour.py --html target/safety-report.html
```

See the [gateway guide](../guides/gateway.md), [Poppy guide](../guides/poppy.md), and [security model](../security-model.md) for configuration details.
