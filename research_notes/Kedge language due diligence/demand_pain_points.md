# Demand Evidence: Production Pain Points for AI Agents (validating Kedge's differentiators)

Research date: 2026-12-02. Scope: 2025-2026 evidence. Budget-limited pass (~17 tool calls); several primary reports could only be read via summaries, flagged where so.

## Q1. What do surveys say, and how do Kedge's differentiators rank by evidence strength?

### Takeaway
Across every survey with numbers, **quality/reliability/correctness of agent output** is the #1 production barrier (roughly a third of respondents), followed by **latency** (about 20%, mostly LLM-bound) and, in enterprises, **security/governance** (about 25%). Cost has *declined* as a reported top barrier in developer surveys, though it still drives executive cancellations (Gartner) and shows up in runaway-loop anecdotes. Of Kedge's differentiators, capability security, evals/tracing and budgets have the strongest demand evidence. Durable execution has moderate evidence. Typed outputs and MCP-as-first-class are real needs but largely commoditized. Raw interpreter speed has almost no demand evidence.

### Cited Findings
**LangChain "State of Agent Engineering" (survey Nov 18 to Dec 2, 2025; n=1,340; self-selected; 63% tech industry; 49% from <100-employee orgs)**
- 57.3% have agents in production (up from 51% the prior year). The figure is 67% at 10k+ employee orgs and 50% at <100 — [LangChain](https://langchain.com/state-of-agent-engineering)
- Top barrier is quality at 32% (accuracy, relevance, consistency, policy adherence). Latency is 2nd at 20%. Cost was cited less than in prior years, with no % given — [LangChain](https://langchain.com/state-of-agent-engineering); [KDnuggets summary](https://www.kdnuggets.com/the-state-of-agent-engineering-report-overview)
- Among enterprises (2k+ employees), security is the #2 concern at 24.9%, ahead of latency. Latency matters more for smaller orgs — [LangChain](https://langchain.com/state-of-agent-engineering)
- Observability is already near-universal: 89% have some (94% of those in production). 62% do detailed tracing (71.5% of those in production) — [LangChain](https://langchain.com/state-of-agent-engineering)
- Evals lag: 52.4% run offline evals, 37.3% online evals, and 29.5% do no evals at all (22.8% among those in production). Methods are human review (59.8%) and LLM-as-judge (53.3%) — [LangChain](https://langchain.com/state-of-agent-engineering)
- Over three-quarters use multiple models, and more than two-thirds use OpenAI GPT models — [LangChain](https://langchain.com/state-of-agent-engineering)

**"Measuring Agents in Production" (arXiv 2512.04123, Dec 2025; 306 survey responses, 86 with deployed agents; 20 in-depth case studies; biased toward successful teams)**
- Reliability/robustness/scalability is the top challenge for 37.9%. The abstract says reliability remains the top development challenge, driven by the difficulty of ensuring and evaluating correctness — [arXiv](https://arxiv.org/html/2512.04123v1)
- Agents are short and supervised. 68% execute at most 10 steps before human intervention, 46.7% only 1 to 4 steps, and 66.7% use fewer than 10 model calls per subtask — [arXiv](https://arxiv.org/html/2512.04123v1)
- Latency is tolerated. 66% of deployed systems allow responses of minutes or longer. Only 14.8% call latency a critical blocker, and 59.3% call it marginal. Only 5 of 20 case studies need real-time response — [arXiv](https://arxiv.org/html/2512.04123v1)
- Evaluation is ad hoc. 74.2% use human-in-the-loop evaluation, and 75% of case-study teams evaluate without formal benchmarks — [arXiv](https://arxiv.org/html/2512.04123v1)
- 85% of case-study teams (17/20) build in-house on direct model API calls. Among survey respondents, 60.7% use a framework, led by LangChain/LangGraph (25%) and CrewAI (10.7%) — [arXiv](https://arxiv.org/html/2512.04123v1)

**Stack Overflow Developer Survey 2025 (AI section; large n, typically ~49k respondents overall)**
- 87% worry about the accuracy of AI agent output, 81% have security/privacy concerns, and 53% cite the cost of agent platforms — [ITPro](https://www.itpro.com/software/development/developers-arent-quite-ready-to-place-their-trust-in-ai-nearly-half-say-they-dont-trust-the-accuracy-of-outputs-and-end-up-wasting-time-debugging-code); [SO survey AI page](https://survey.stackoverflow.co/2025/ai)
- More developers distrust AI accuracy (46%) than trust it (33%). The SO blog reports a separate 29% trust figure, measured differently. Agent usage figures conflict across secondary sources (14% to 31% daily) — [SO survey](https://survey.stackoverflow.co/2025/ai); [SO blog](https://stackoverflow.blog/2025/12/29/developers-remain-willing-but-reluctant-to-use-ai-the-2025-developer-survey-results-are-here/?cb=1); [The New Stack](https://thenewstack.io/23-of-devs-regularly-use-ai-agents-per-stack-overflow-survey/?p=22796339)
- Note: these figures concern developers using coding agents (AI tools as consumers), not people building agent runtimes. They are a weak proxy for Kedge's market.

**Datadog State of AI Engineering (2026; telemetry from "thousands" of Datadog LLM Observability customers; skewed to mature cloud orgs)**
- In Feb 2026, 5% of LLM call spans errored, and 60% of those errors were rate limits. In Mar 2026, 2% errored, with HTTP 429s about a third of errors (~8.4M) — [Datadog](https://datadoghq.com/state-of-ai-engineering/)
- 69% of input tokens are system prompts. Only 28% of LLM spans used any prompt caching. Average tokens per request more than doubled YoY at the median and quadrupled at p90 — [Datadog](https://datadoghq.com/state-of-ai-engineering/)
- 59% of agentic application requests made a single service call, and only 18% made 3 or more — [Datadog](https://datadoghq.com/state-of-ai-engineering/)
- Agent-framework adoption grew from about 9% of orgs in early 2025 to about 18% in early 2026. Over 70% of orgs use 3 or more models — [Datadog](https://datadoghq.com/state-of-ai-engineering/)

**Analyst/enterprise reports**
- Gartner (June 2025) forecasts that over 40% of agentic AI projects will be canceled by end of 2027 due to escalating costs, unclear business value or inadequate risk controls. It also estimates only about 130 of the thousands of "agentic" vendors are genuine. This is a forecast, not an observed rate — [SD Times](https://sdtimes.com/agentic-ai/gartner-more-than-40-of-agentic-ai-projects-will-be-canceled-in-next-few-years/); [RCR Wireless](https://www.rcrwireless.com/20250627/business/agentic-ai)
- MIT NANDA "GenAI Divide" (July 2025) reports that 95% of orgs saw no measurable P&L impact from GenAI pilots within 6 months. It blames brittle workflows, lack of contextual learning and misalignment with operations, not tooling. The metric is narrower than "95% fail" — [RTInsights](https://www.rtinsights.com/studies-find-scaling-enterprise-ai-proves-challenging/)
- Menlo Ventures 2025 (~500 US enterprise decision-makers) found only 16% of enterprise deployments qualify as true agents. Most are fixed-sequence workflows — [Menlo](https://menlovc.com/perspective/2025-the-state-of-generative-AI-in-the-enterprise/). Menlo's 2026 report puts enterprise AI spend at $176.8B through Sept 2026 and revises the 2025 base to $33B. I could not open the full 2026 report (403) — [Campus Technology](https://campustechnology.com/articles/2026/11/09/report-enterprise-ai-spending-outpaces-adoption-growth.aspx?admgarea=ai-portal)
- SailPoint/Dimensional Research (May 2025; n=353 IT security professionals): 80% say agents took unintended actions, 39% that agents accessed unauthorized systems, 33% that agents accessed sensitive data, and 23% that agents were tricked into revealing credentials. 82% use agents, but only 44% have policies to secure them. This is vendor-sponsored — [SailPoint](https://www.sailpoint.com/press-releases/sailpoint-ai-agent-adoption-report); [Help Net Security](https://www.helpnetsecurity.com/2025/05/30/ai-agents-organizations-risk/)

### Inferences
Ranking of Kedge differentiators by strength of demand evidence (strongest first):

| Rank | Differentiator | Evidence strength | Why |
|---|---|---|---|
| 1 | Capability-based tool permissions/security | Strong | Enterprise #2 barrier (24.9%). SailPoint: 80% saw unintended actions. 81% of SO devs have security concerns. Repeated real MCP incidents (Q2). The market gap is clear: only 44% have policies. |
| 2 | Built-in evals | Strong need, but weakly differentiating | Quality/reliability is #1 everywhere (32% to 38%). 29.5% do no evals, and evals are ad hoc. But this is a model/process problem, and a language only helps at the margin. |
| 3 | Runtime-enforced budgets (cost/tokens/time/steps) | Moderate-strong (mostly anecdotal) | Many loop/bill incidents (Q2), and Gartner names cost as a cancellation driver. But cost has fallen as a self-reported dev barrier, and loops are fixable with a few lines of code. |
| 4 | Tracing/observability | Need is real but saturated | 89% to 94% already have observability. Built-in tracing is table stakes, not a wedge. Native, zero-config OTel export is what matters. |
| 5 | Durable/resumable runs and deterministic replay | Moderate | Strong vendor investment (Temporal, OpenAI, Microsoft). Replay addresses the "can't reproduce failures" pain (Q2). But most production agents run fewer than 10 steps with a human in the loop, which shrinks the share of long-running workloads today. Demand grows with autonomy. |
| 6 | Automatic parallelism (latency) | Weak-moderate | Latency is the #2 barrier (20%), but 66% tolerate minutes, and only 18% of requests make 3+ service calls, so there is little to parallelize. |
| 7 | Typed LLM calls/structured outputs | Weak as a differentiator | Providers ship constrained decoding (OpenAI claims 100% schema adherence; Pydantic AI, Instructor, BAML exist). The residual pain is wrong values, not wrong shape. |
| 8 | MCP as first-class | Weak as a differentiator | Every framework/SDK supports MCP. The real MCP pain is security (rank 1), not ergonomics. |
| 9 | Raw runtime speed/memory | Very weak to none | No survey lists runtime speed. LLM inference and tools dominate latency (Q5). |

- Missing from Kedge's plan, with stronger evidence than several planned items: (a) **reliability/correctness tooling**, since the #1 pain is non-determinism and output quality rather than plumbing; (b) **context engineering/token efficiency**, given 69% system-prompt tokens, only 28% caching use and token counts doubling YoY; (c) **rate-limit/provider-error resilience and multi-model routing**, since 60% of LLM errors were 429s and over 70% of orgs use 3+ models; (d) **human-in-the-loop approvals as a first-class construct**, since 68% of agents hand off to humans within 10 steps; (e) **agent identity/governance and audit**, a non-language concern buyers ask for; (f) **integration with existing data/systems and business-value/ROI measurement**, the cited causes of MIT/Gartner failure, which a language cannot fix.

### Gaps
- Could not read the full Stack Overflow AI page or Menlo 2026 report. Anthropic, OpenAI, Cloudflare and a16z state-of-agents reports were not covered in this pass.
- No survey directly asks about "durable execution" or "deterministic replay" demand. That evidence is inferred from vendor investment and practitioner posts.
- Could not verify the May 2026 "Gartner rollback" claim seen in a secondary blog.

## Q2. What do practitioners complain about (costs, loops, flakiness, debugging, security incidents, long-running failures)?

### Takeaway
Practitioner content clusters around three pains. The first is **runaway loops/bills**, which is frequent but mostly unverified and secondhand. The second is **non-reproducible failures and debugging**, which is widespread but vendor-amplified. The third is **prompt injection through tools/MCP**, which is the best-documented area with real disclosed incidents and ecosystem scans. Long-running crash/resume pain is mainly articulated by durable-execution vendors.

### Cited Findings
**Runaway costs and loops (anecdotal, often secondhand)**
- The most-cited case is a $47,000 bill over 11 days from four LangChain agents looping via A2A. Teams had logging and alerts but no hard enforcement. The story repeats across many posts, and I found no primary source — [dev.to/waxell](https://dev.to/waxell/the-47000-agent-loop-why-token-budget-alerts-arent-budget-enforcement-389i); [dev.to/dingdawg](https://dev.to/dingdawg/how-an-ai-agent-ran-up-a-47000-bill-in-11-days-and-how-to-stop-it-1fk)
- Other reports: $4,200 in 63 hours from a retry loop hitting 429s about 4,800 times per hour, $2,400 overnight from a field-name mismatch retry, and $437 overnight — [dev.to](https://dev.to/gabrielanhaia/an-ai-agent-burned-4200-in-63-hours-three-guardrails-that-catch-it-1jpk); [dev.to](https://dev.to/mohamed_abdellahi_a5efba7/agentic-ai-is-a-mess-the-2400-typo-and-why-autonomous-workflows-fail-in-production-4cl3); [dev.to](https://dev.to/magicrails/i-let-my-ai-agent-run-overnight-it-cost-437-dd7)
- An AWS Builder Center post ("woke up to a $10,000 AWS bill") on Bedrock agent loops recommends decoupled max-turn and token-spend limits — [AWS Builder](https://builder.aws.com/content/3FemiD2KFjeKbKBfOuXWze0ILIF/woke-up-to-a-dollar10000-aws-bill-how-to-stop-runaway-amazon-bedrock-agent-loops-before-they-drain-your-wallet)
- An OpenAI community thread asks "How are you handling runaway agent costs?" — [OpenAI Community](https://community.openai.com/t/how-are-you-handling-runaway-agent-costs/1383593)

**Debugging and non-reproducibility (mostly vendor/practitioner blogs)**
- Practitioners describe failures as non-reproducible: replaying the same request yields a different plan or tool call. They recommend replaying N times and measuring failure rates, and say debugging resembles debugging a distributed system — [dev.to](https://dev.to/saurav_bhattacharya/you-cant-reproduce-your-agents-bugs-thats-why-you-cant-fix-them-223i); [dev.to/arkforge](https://dev.to/arkforge-ceo/the-agent-reproducibility-paradox-debugging-non-determinism-in-production-ome)
- In a Microsoft talk at AI Engineer World's Fair 2026, engineers recommend recording semantic inputs and outputs at each agent boundary and replaying from captured traces. This directly matches Kedge's replay idea — [StartupHub summary](https://www.startuphub.ai/ai-news/artificial-intelligence/2026/microsoft-experts-on-debugging-non-deterministic-ai-agents.md); [AI Engineer talk "Your agent failed in prod, good luck reproducing it"](https://ai.engineer/talks/your-agent-failed-in-prod-good-luck-reproducing-it)
- Silent failures: context corruption several turns earlier is missed by output-level evals — [Latitude blog (vendor)](https://latitude.so/blog/complete-guide-debugging-ai-agents-production)

**Security incidents (best-documented)**
- GitHub MCP (May 2025): a prompt injection in a public issue steered an agent into exfiltrating private-repo data, using only authorized tool calls, so traditional monitoring would not flag it — [UpGuard](https://www.upguard.com/blog/ai-github-agents-issue-leaked-private-repos)
- Supabase MCP plus Cursor (mid-2025): data-borne prompt injection could leak a database. This was the context for Simon Willison's "lethal trifecta" (private data, untrusted content, exfiltration channel). Supabase responded with defense-in-depth guidance (read-only mode, scoping) — [Supabase blog](https://supabase.com/blog/defense-in-depth-mcp); [Supabase MCP](https://supabase.com/blog/mcp)
- Ecosystem scans: Equixly (Mar 2025, small sample of popular servers) found 43% had command injection. Enkrypt AI (Oct 2025, top 1,000 servers) found 33% had critical vulnerabilities and 28% command injection. Trend Micro (19,077 repos) found 4.1% of AI-flagged vulnerabilities genuinely exploitable. Methods differ, so these are not comparable rates — [Equixly](https://equixly.com/blog/2025/03/29/mcp-server-new-security-nightmare); [Enkrypt AI](https://enkryptai.com/blog/we-scanned-1-000-mcp-servers-33-had-critical-vulnerabilities); [Trend Micro](https://www.trendmicro.com/vinfo/gb/security/news/vulnerabilities-and-exploits/hunt-them-all-an-ai-powered-vulnerability-sweep-of-19-000-mcp-servers); [Backslash](https://www.backslash.security/blog/hundreds-of-mcp-servers-vulnerable-to-abuse)
- Academic SoK: tool poisoning (malicious tool metadata) and "rug pulls" (tool turns malicious after approval) are distinct MCP risks — [arXiv SoK](https://arxiv.org/html/2512.08290v1); [arXiv 2603.22489](https://arxiv.org/html/2603.22489v1)

**Long-running failures/durability**
- Temporal plus OpenAI Agents SDK (public preview July 2025, GA Mar 23, 2026) is pitched on the claim that agents built on LangChain, LlamaIndex or the OpenAI SDK run as stateless processes, so a mid-run crash forces a full restart and wastes tokens. Microsoft shipped a similar Azure Durable Functions integration. This is vendor material — [Temporal](https://temporal.io/blog/announcing-openai-agents-sdk-integration); [InfoQ](https://www.infoq.com/news/2025/09/temporal-aiagent); [Microsoft](https://techcommunity.microsoft.com/blog/appsonazureblog/openai-agent-sdk-integration-with-azure-durable-functions/4453402)

### Inferences
- Budgets: the failure pattern is "alerts are not enforcement." Hard caps on steps, tokens, dollars and wall-clock time enforced by the runtime match the pain exactly. But they are easy to bolt on as a library or gateway, so this is a good feature and a weak moat.
- Security: the incidents (GitHub, Supabase) are confused-deputy problems where each tool call was individually authorized. That validates **capability/information-flow control** (taint tracking of untrusted data flowing into privileged tools), not just per-tool allow-lists. If Kedge can express "data from tool X may not flow into tool Y without approval" at the language level, that is a meaningful differentiator. CaMeL-style designs exist in research.
- Durability: major platform vendors (OpenAI, Microsoft, Temporal) treat this as a real need. Kedge competes against "add Temporal to your Python" rather than against nothing.
- Replay: the Microsoft talk and practitioner posts confirm "record LLM/tool I/O at boundaries, replay deterministically" as a wanted capability. This supports pairing Kedge's durable log with replay-based debugging and regression evals.

### Gaps
- I did not reach Reddit (r/LocalLLaMA, r/AI_Agents, r/LangChain) or HN threads directly for volume/sentiment counts. Loop-cost anecdotes are unverified and the $47k story may be apocryphal or recycled.
- No quantitative data on how often long-running agents crash mid-run.

## Q3. Is there evidence developers want a new language for agents, or do they prefer Python/TS libraries?

### Takeaway
The evidence leans strongly toward **"less abstraction, plain code, direct API calls"** and **against new abstractions**. There is framework fatigue and a LangChain backlash, and serious teams mostly hand-roll on provider SDKs. Interest in "a language for agents" exists (Armin Ronacher, 2026), but it concerns languages that coding agents *write*, not orchestration DSLs. I found no evidence of demand for a new language to orchestrate agents. That is the biggest adoption risk for Kedge.

### Cited Findings
- 85% of in-depth case-study teams (17/20) with production agents build in-house on direct model API calls rather than frameworks — [arXiv 2512.04123](https://arxiv.org/html/2512.04123v1)
- Datadog: only about 18% of orgs used an agent framework in early 2026, up from about 9% in early 2025. Usage is growing but the minority — [Datadog](https://datadoghq.com/state-of-ai-engineering/)
- Octomind dropped LangChain after about a year. Rigid high-level abstractions made code hard to maintain, and they replaced it with small modular blocks and direct API calls. The team reportedly spent as much time debugging the framework as building features — [Octomind](https://octomind.dev/blog/why-we-no-longer-use-langchain-for-building-our-ai-agents); [Tallyfy summary](https://tallyfy.com/when-not-to-use-an-agent-framework/)
- Recurring 2025-2026 posts on replacing LangChain with raw SDKs, such as "Why we replaced LangChain with the raw Anthropic SDK in production" and "The Orchestration Framework Trap" (Apr 2026) — [dev.to](https://dev.to/tufailkhan457/why-we-replaced-langchain-with-the-raw-anthropic-sdk-in-production-3611); [tianpan.co](https://tianpan.co/blog/2026-04-19-orchestration-framework-trap-langchain-production); [OpenAI Community thread](https://community.openai.com/t/thoughts-on-replacing-langchain-with-native-orchestration-and-doubling-down-openai-apis-directly/1360207)
- Armin Ronacher (Feb 2026, "A Language for Agents") argues that new languages are more viable now that agents write code. Desired properties include greppable explicit code, local reasoning, explicit effects, typed results over exceptions, and deterministic tooling/tests. His focus is languages agents author, not agent orchestration — [lucumr.pocoo.org](https://lucumr.pocoo.org/2026/2/9/a-language-for-agents/)
- HN sentiment is mixed. Skeptics say to use a language with a large training corpus and readable code (Go or Python), since novel homebrew languages put LLMs at a disadvantage. Others argue typed languages such as Rust suit agents. This is anecdotal and low-engagement — [HN via hn.svelte.dev](https://hn.svelte.dev/item/48100433); [HN 49861925](https://news.ycombinator.com/item?id=49861925); [Caleb Fenton, "Python is Dead"](https://calebfenton.substack.com/p/python-is-dead)

### Inferences
- A new language faces a double penalty: (1) developers are actively shedding abstractions, and (2) coding agents (which now write much agent code) perform worst on languages absent from training data. Kedge would need excellent LLM-writability (small, regular, Python/TS-like syntax, good docs in context) to offset this.
- Ronacher's desired properties (explicit effects, typed results, deterministic tests) overlap with Kedge's design (capabilities ≈ explicit effects, replay ≈ determinism). That gives Kedge a credible narrative of being a language that is both safe to run agents in and easy for agents to write.
- A plausible lower-risk path is to deliver the runtime (durable log, budgets, capabilities, replay) as a polyglot runtime/SDK, with the language as an optional front end. The evidence for the runtime properties is much stronger than for the syntax.

### Gaps
- No survey asks "would you adopt a new language for agents." There is no direct willingness-to-adopt data. Comparable DSL attempts (e.g., BAML, Microsoft's prompt/agent DSLs) and their adoption figures were not researched in this pass.

## Q4. Which segments feel which pains most and would pay?

### Takeaway
**Enterprises and regulated industries** feel security/governance and auditability most and have budget. **Small orgs/startups** feel latency and quality most and are price-sensitive. **Coding agents** are the highest-spend, most-used agent category, but their builders are a handful of vendors, not a broad customer base.

### Cited Findings
- Enterprises (2k+) rank security #2 at 24.9%. Smaller orgs rank latency higher. Large orgs are further into production (67% vs 50%) — [LangChain](https://langchain.com/state-of-agent-engineering)
- In regulated industries, case studies that chose open-source models usually did so for cost or regulatory reasons — [arXiv 2512.04123](https://arxiv.org/html/2512.04123v1)
- Security buyers: 82% of orgs use agents, but only 44% have policies to secure them, and 23% saw agents tricked into revealing credentials — [SailPoint](https://www.sailpoint.com/press-releases/sailpoint-ai-agent-adoption-report)
- Enterprise GenAI spend reached $37B in 2025 per Menlo, later revised to $33B, with 2026 reaching $176.8B through Sept. Coding tools are named as the most-used daily agents in LangChain's survey — [Menlo](https://menlovc.com/perspective/2025-the-state-of-generative-AI-in-the-enterprise/); [Campus Technology](https://campustechnology.com/articles/2026/11/09/report-enterprise-ai-spending-outpaces-adoption-growth.aspx?admgarea=ai-portal); [LangChain](https://langchain.com/state-of-agent-engineering)
- Gartner cites cost overruns and inadequate risk controls as reasons for cancellation. These are executive/enterprise pains — [SD Times](https://sdtimes.com/agentic-ai/gartner-more-than-40-of-agentic-ai-projects-will-be-canceled-in-next-few-years/)

### Inferences
- Paying segment: enterprise platform teams in finance, healthcare and government that need enforceable permissions, budgets, audit trails and replayable runs for compliance. They are also the most conservative about adopting a new language, which is a tension for Kedge. Their buying pattern favors runtime, gateway or platform products over languages.
- Startups are the likeliest early adopters of a new language, but they rank quality and latency first and pay little.

### Gaps
- No willingness-to-pay data specific to agent runtimes, durable execution or budgets. Temporal/Inngest/Restate revenue attributable to AI was not found.

## Q5. Does interpreter/runtime speed matter vs LLM latency? Where do latency and cost go?

### Takeaway
No. In typical workloads, LLM inference dominates latency (around 90%), and tools or sandboxes dominate the rest. Orchestration/harness overhead is usually under 100 ms and at most single-digit percent of runtime, except in badly designed frameworks. Cost is almost entirely tokens, dominated by system prompts and growing context. Runtime speed/memory is not a credible primary differentiator. Token efficiency (caching, context management) and parallelism of LLM/tool calls matter far more.

### Cited Findings
- A workflow study found LLM inference plus orchestration account for about 91% of end-to-end latency and tool I/O about 9%, with tool calls at 0.8 to 2.5 s each — [arXiv search results; workflow study, AgentX 2509.07595](https://arxiv.org/pdf/2509.07595)
- A serving-systems characterization found tool execution at 13% to 48% of total latency (48% for Hermes Agent on Terminal-Bench 2), with harness/orchestration at most 9%. In another study, a GUI-agent sandbox was over 70% of runtime — [arXiv 2608.15127](https://arxiv.org/pdf/2608.15127); [arXiv 2607.29069](https://arxiv.org/pdf/2607.29069)
- Framework overhead varies with design rather than language speed. Magentic-One averaged 30.1 s of framework latency versus 2.0 s for AgentX and 0.1 s for ReAct. Another modular framework measured orchestration overhead under 100 ms with LLM inference dominating — [arXiv 2509.07595](https://arxiv.org/pdf/2509.07595); [arXiv 2601.13383](https://arxiv.org/pdf/2601.13383)
- Cost drivers: 69% of input tokens are system prompts, only 28% of spans use caching, and tokens per request doubled YoY at the median — [Datadog](https://datadoghq.com/state-of-ai-engineering/)
- Latency tolerance: 66% of deployed agents allow minutes-long responses — [arXiv 2512.04123](https://arxiv.org/html/2512.04123v1)

### Inferences
- Interpreter speed would matter only for very high-concurrency hosting, where memory per idle/suspended agent affects cost (thousands of parked durable runs), or for CPU-heavy tool code. "Cheap suspended agents" (small serialized state, fast resume) is a more defensible framing than "fast interpreter."
- Automatic parallelism helps only when there are independent LLM/tool calls. Datadog shows 59% of agent requests make one service call, so the benefit is concentrated in a minority of research/fan-out workloads.
- Framework design choices (e.g., Magentic-One's 30 s) dominate language speed. Avoiding overhead-heavy orchestration matters more than a fast VM.

### Gaps
- The latency percentages come mostly from arXiv preprints with self-reported, workload-specific benchmarks. No standardized industry breakdown was found. There is no data on memory footprint per agent in production.
