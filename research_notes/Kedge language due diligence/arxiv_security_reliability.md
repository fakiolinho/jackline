# arXiv Literature Grounding Kedge: Agent Security, Reliability, Budgets, Replay, and Human Approval

Scope and method notes (read first):
- Every paper below was verified by fetching its arXiv abstract page (https://arxiv.org/abs/<id>) on 2026-12-02. Title, authors, submission date, venue (from the arXiv "Comments"/"Journal-ref" field) and quantitative results come from those abstract pages. The arXiv export API (export.arxiv.org) returned HTTP 403 from this environment, so discovery used the arxiv.org/search title search instead.
- Affiliations are NOT printed on arXiv abstract pages. Where given, they are inferred from code-repository URLs in the abstract (e.g., github.com/google-research, github.com/microsoft) or from well-known authors, and are marked "(inferred)".
- Citation counts were NOT verified (no citation database was queried). "Credibility" tags reflect venue + author track record + study size only: HIGH = peer-reviewed top venue or widely used benchmark from established groups; MED = established group preprint or smaller venue; LOW = single/unknown-author preprint, small study, or not peer reviewed. Many late-2026 papers are LOW; they are included because they address Kedge's exact design questions, but they should be treated as hypotheses.
- Not on arXiv: the "Dual LLM pattern" is from Simon Willison's 2023 blog, not an arXiv paper; it is discussed by the CaMeL and Design Patterns papers. No arXiv ID exists to cite.
- Seed papers 2609.32198 ("Agents as Software") and 2611.21298 ("Agent-Native by Design") were both verified to exist.

---

## Q1. What do "secure by design" defenses against prompt injection (capabilities, information-flow control, privilege control, isolation) achieve, and at what utility cost?

### Takeaway
The strongest results come from architectures that keep untrusted data out of the control flow (plan from the trusted query only, then execute) and enforce deterministic policies on data flows at tool-call time: CaMeL, FIDES, f-secure, ACE, Progent, IPIGuard. They give provable guarantees for well-specified flows at a modest utility cost (CaMeL 77% vs 84% undefended on AgentDojo), whereas detection/prompting defenses are routinely broken by adaptive attackers (>50% to >90% attack success). This is the most direct academic justification for Kedge's core design: a language/runtime where values carry provenance/taint labels and tool calls are checked against policies, rather than trusting the model.

### Cited Findings (annotated bibliography)

- **Defeating Prompt Injections by Design (CaMeL)** — Edoardo Debenedetti, Ilia Shumailov, Tianqi Fan, Jamie Hayes, Nicholas Carlini, Daniel Fabian, Christoph Kern, +3; Google / Google DeepMind / ETH Zurich (inferred; code at github.com/google-research). arXiv:2503.18813, submitted 2025-03-24 (revised with newer models). Venue: none listed on arXiv. Credibility: HIGH (author group; most-cited design in this space by reputation, citation count not verified). — [arXiv](https://arxiv.org/abs/2503.18813)
  - Summary: CaMeL wraps the LLM in a protective system layer: a privileged LLM extracts control and data flow from the trusted user query as a program, so untrusted data retrieved during execution "can never impact the program flow." Values carry capabilities (provenance/permissions metadata), and security policies are enforced when tools are called to stop exfiltration via unauthorized data flows. It works even when the underlying model is itself injectable. Result: 77% of AgentDojo tasks solved with provable security vs 84% for an undefended system.
  - Implication for Kedge: ADOPT. This is effectively the blueprint for Kedge: a custom interpreter (CaMeL uses a restricted Python interpreter) where every value carries capability labels and every tool call is a policy checkpoint. Kedge's Rust core can make this first-class instead of a research interpreter. Open problem: CaMeL's guarantees cover control/data-flow integrity, not whether the plan itself matches user intent, and not side channels (see 2505.22852).

- **Securing AI Agents with Information-Flow Control (FIDES)** — Manuel Costa, Boris Köpf, Aashish Kolluri, Andrew Paverd, Mark Russinovich, Ahmed Salem, Shruti Tople, +2; Microsoft (inferred; github.com/microsoft/fides). arXiv:2505.23643, 2025-05-29. Venue: none listed. Credibility: HIGH (author group). — [arXiv](https://arxiv.org/abs/2505.23643)
  - Summary: Gives a formal model of agent planners and characterizes which security properties dynamic taint tracking can enforce; builds a taxonomy of tasks to measure security/utility trade-offs. FIDES is a planner that tracks both confidentiality and integrity labels, deterministically enforces policies, and adds primitives for "selectively hiding information" (so the planner LLM never sees untrusted content it does not need). Evaluated on AgentDojo, completing a broad range of tasks with security guarantees (no headline number in abstract).
  - Implication for Kedge: ADOPT. Use a lattice of confidentiality x integrity labels (not just one "tainted" bit), and a "hide/quarantine" primitive: untrusted values can be passed by reference (handle) to tools without being placed in the planner's context. The formal characterization of what taint tracking can and cannot enforce should define Kedge's security claims.

- **Design Patterns for Securing LLM Agents against Prompt Injections** — Luca Beurer-Kellner, Beat Buesser, Ana-Maria Creţu, Edoardo Debenedetti, Daniel Dobos, Daniel Fabian, Marc Fischer, +7 (multi-institution; includes ETH/Invariant Labs, IBM, Google authors — inferred). arXiv:2506.08837, 2025-06-10. Venue: none listed. Credibility: HIGH (authors). — [arXiv](https://arxiv.org/abs/2506.08837)
  - Summary: Proposes a set of principled design patterns for agents with "provable resistance to prompt injection," analyzes their utility/security trade-offs, and illustrates them with case studies. (Abstract gives no numbers. From the paper body, not re-verified here: patterns include Action-Selector, Plan-Then-Execute, LLM Map-Reduce, Dual LLM, Code-Then-Execute, Context-Minimization.)
  - Implication for Kedge: ADOPT as a standard library of patterns. Kedge could ship these as language constructs (e.g., a `plan ... then execute` block, a quarantined-LLM call that returns only typed/structured values, map-reduce over untrusted documents with isolated sub-calls).

- **System-Level Defense against Indirect Prompt Injection Attacks: An Information Flow Control Perspective (f-secure)** — Fangzhou Wu, Ethan Cecchetti, Chaowei Xiao (UW-Madison, inferred). arXiv:2409.19091, 2024-09-27. Venue: none listed. Credibility: MED. — [arXiv](https://arxiv.org/abs/2409.19091)
  - Summary: Disaggregates an LLM system into a context-aware pipeline with dynamically generated structured executable plans, where a security monitor filters untrusted input out of the planning process. Provides formal models of existing LLM systems and of the f-secure system to analyze security guarantees; case studies and benchmarks show robust security while preserving functionality and efficiency (no numbers in abstract).
  - Implication for Kedge: ADOPT the principle "untrusted data never enters the planner"; this, together with FIDES and CaMeL, is formal grounding for an integrity type system.

- **IsolateGPT: An Execution Isolation Architecture for LLM-Based Agentic Systems** — Yuhao Wu, Franziska Roesner, Tadayoshi Kohno, Ning Zhang, Umar Iqbal (WashU / UW, inferred). arXiv:2403.04960, 2024-03-08. Venue: NDSS 2025. Credibility: HIGH. — [arXiv](https://arxiv.org/abs/2403.04960)
  - Summary: Treats third-party LLM apps like apps on early computing platforms that lacked isolation; proposes a hub-and-spoke execution-isolation architecture where apps run in isolated contexts and cross-app interaction is mediated. Protects against many security, privacy, and safety issues "without any loss of functionality"; overhead under 30% for three-quarters of tested queries.
  - Implication for Kedge: ADOPT per-tool/per-MCP-server isolation domains in the runtime. AVOID assuming isolation alone is enough: ACE (below) demonstrated new attacks against IsolateGPT.

- **ACE: A Security Architecture for LLM-Integrated App Systems** — Evan Li, Tushin Mallick, Evan Rose, William Robertson, Alina Oprea, Cristina Nita-Rotaru (Northeastern, inferred). arXiv:2504.20984, 2025-04-29. Venue: NDSS 2026. Credibility: HIGH. — [arXiv](https://arxiv.org/abs/2504.20984)
  - Summary: Identifies new attacks on planning integrity and on execution integrity/availability, demonstrated against IsolateGPT. ACE (Abstract-Concrete-Execute) first builds an abstract plan from trusted information only, then maps it to concrete installed apps; plans are statically checked against user-specified secure information-flow constraints; during execution it enforces data and capability barriers between apps. Secure against InjecAgent and Agent Security Bench attacks plus the new attacks; utility evaluated on LangChain Tool Usage suite.
  - Implication for Kedge: ADOPT static analysis of a structured plan before execution. A Kedge program (or LLM-generated Kedge plan) is exactly such a structured artifact, so information-flow constraints can be checked at compile time, not only at runtime.

- **Progent: Securing AI Agents with Privilege Control** — Tianneng Shi, Jingxuan He, Zhun Wang, Hongwei Li, Linyu Wu, Wenbo Guo, Dawn Song (UC Berkeley / UCSB, inferred). arXiv:2504.11703, 2025-04-16. Venue: none listed. Credibility: MED-HIGH. — [arXiv](https://arxiv.org/abs/2504.11703)
  - Summary: Expresses privilege as symbolic rules over tool names and arguments; every tool call is checked deterministically, enforcing least privilege. An LLM generates the initial policy from the user task and proposes updates; an SMT solver classifies each update as a narrowing (auto-applied) or an expansion (requires explicit approval), giving "monotonic confinement": the action space can only shrink without approval. Significantly reduces attack success on AgentDojo and ASB while maintaining utility; integrated with LangChain and the OpenAI Agents SDK.
  - Implication for Kedge: ADOPT strongly. Kedge's policy language should be decidable (SMT-checkable) so the runtime can prove "this policy change only narrows privileges" and route expansions to human approval. This directly connects pain points (1) and (5).

- **IPIGuard: A Novel Tool Dependency Graph-Based Defense Against Indirect Prompt Injection in LLM Agents** — Hengyu An, Jinghuai Zhang, Tianyu Du, Chunyi Zhou, Qingming Li, Tao Lin, Shouling Ji (Zhejiang Univ., inferred). arXiv:2508.15310, 2025-08-21. Venue: EMNLP 2025. Credibility: HIGH (venue). — [arXiv](https://arxiv.org/abs/2508.15310)
  - Summary: Models task execution as traversal of a pre-planned Tool Dependency Graph, decoupling action planning from interaction with external data so injected instructions cannot add tool invocations. Better effectiveness/robustness balance on AgentDojo (no numbers in abstract).
  - Implication for Kedge: ADOPT. A Kedge program's call graph is a tool dependency graph; the runtime can refuse any tool call not present in the statically known graph.

- **RTBAS: Defending LLM Agents Against Prompt Injection and Privacy Leakage** — Peter Yong Zhong, Siyuan Chen, Ruiqi Wang, McKenna McCall, Ben L. Titzer, Heather Miller, Phillip B. Gibbons (CMU, inferred). arXiv:2502.08966, 2025-02-13. Venue: none listed. Credibility: MED-HIGH. — [arXiv](https://arxiv.org/abs/2502.08966)
  - Summary: Adapts IFC to tool-based agents and asks for user confirmation only when integrity/confidentiality cannot be ensured (instead of confirming every call, as OpenAI GPTs did). Uses two dependency screeners (LM-as-judge and attention-based saliency) to track which inputs influenced a call. On AgentDojo, prevents all targeted attacks with only 2% utility loss under attack; near-oracle detection of privacy leaks.
  - Implication for Kedge: ADOPT the "escalate to human only when the label check fails" pattern to fight approval fatigue. AVOID relying on learned dependency screeners for guarantees: they are heuristics; Kedge's deterministic data-flow tracking should be the primary mechanism.

- **MELON: Provable Defense Against Indirect Prompt Injection Attacks in AI Agents** — Kaijie Zhu, Xianjun Yang, Jindong Wang, Wenbo Guo, William Yang Wang (UCSB / W&M, inferred). arXiv:2502.05174, 2025-02-07. Venue: ICML 2025. Credibility: HIGH (venue). — [arXiv](https://arxiv.org/abs/2502.05174)
  - Summary: Detects attacks by re-executing the trajectory with a masked user prompt; if the agent produces similar tool calls without the user task, the actions are driven by injected content. Outperforms prior defenses on AgentDojo in both attack prevention and utility; MELON-Aug combines it with prompt augmentation.
  - Implication for Kedge: Optional add-on. Kedge's deterministic replay infrastructure would make masked re-execution cheap to implement as a runtime "detector" plug-in, but it doubles LLM cost and is a detector (not a guarantee), so it should not be the core.

- **Operationalizing CaMeL: Strengthening LLM Defenses for Enterprise Deployment** — Krti Tallam, Emma Miller. arXiv:2505.22852, 2025-05-28. Venue: none. Credibility: LOW (short response/position piece). — [arXiv](https://arxiv.org/abs/2505.22852)
  - Summary: Notes CaMeL assumes a trusted user prompt, omits side-channel concerns, and pays performance costs for its dual-LLM design. Proposes prompt screening of initial inputs, output auditing for instruction leakage, a tiered-risk access model, and a verified intermediate language for formal guarantees. No empirical results in abstract.
  - Implication for Kedge: Useful list of CaMeL's gaps. Kedge should state explicitly that the user prompt/program author is trusted and that side channels are out of scope (or address them).

- **Architecting Secure AI Agents: Perspectives on System-Level Defenses Against Indirect Prompt Injection Attacks** — Chong Xiang, Drew Zagieboylo, Shaona Ghosh, Sanjay Kariyappa, Kai Greshake, Hanshen Xiao, Chaowei Xiao, +1 (NVIDIA et al., inferred). arXiv:2603.30016, 2026-03-31. Venue: position paper, none listed. Credibility: MED (includes Greshake, who coined indirect prompt injection). — [arXiv](https://arxiv.org/abs/2603.30016)
  - Summary: Three positions: (1) dynamic replanning and policy updates are often necessary for realistic tasks; (2) some context-dependent security decisions still require learned models, but only inside system designs that strictly constrain what the model observes and decides; (3) in ambiguous cases, personalization and human interaction are core design considerations. Warns that existing benchmarks can create false senses of utility and security.
  - Implication for Kedge: OPEN PROBLEM framing. Static plan-then-execute is insufficient for dynamic tasks; Kedge needs a sanctioned, policy-checked "replan" operation (as Progent does with narrowing/expansion), and must expose human-in-the-loop as a language primitive.

- **Agent Privilege Separation in OpenClaw: A Structural Defense Against Prompt Injection** — Darren Cheng, Wen-Kwang Tsao. arXiv:2603.13424, 2026-03-13. Venue: none. Credibility: LOW-MED (small team, single benchmark). — [arXiv](https://arxiv.org/abs/2603.13424)
  - Summary: Replays 649 LLMail-Inject attacks that succeeded against a single-agent baseline. A privilege-separated two-agent pipeline with tool partitioning plus JSON-structured hand-off gets 0% ASR; isolation alone 0.31% (about 323x lower); JSON formatting alone 14.18%.
  - Implication for Kedge: Supporting evidence that structural separation (quarantined reader returns typed/structured data to a privileged actor) dominates prompt-level hardening; Kedge should make "LLM call that returns a schema-typed value with no free text" a cheap primitive.

- **Treating the Model as an Untrusted Component: Deterministic Policy Enforcement, Human Approval and Taint Tracking Against Prompt Injection in Tool-Using Agents** — Mustafa S. Aljumaily, Nawar S. Alseelawi, Raghad Alshabandar. arXiv:2611.11571, 2026-11-08. Venue: none. Credibility: LOW (small models, simulated components). — [arXiv](https://arxiv.org/abs/2611.11571)
  - Summary: Compares in-prompt defenses against deterministic reference monitors, human approval and taint tracking with one effect-based oracle (13 tasks, 12 tools). With Qwen2.5-1.5B/7B, models proposed the attacker's call in 64%/84% of attack episodes, but the task-bound monitor admitted only 1.3%/7.7%. Under a simulated persistent adaptive attacker, every guardrail stack reaches 100% attack success while the task-bound monitor holds severe actions at 0%; taint-triggered human review reduces residual harm by 62%; a human layer without a deterministic monitor fails against approval spamming unless each episode has a deterministic approval budget.
  - Implication for Kedge: ADOPT "approval budget per episode" as a runtime feature. Directionally consistent with stronger papers; treat the specific numbers cautiously.

- **The Attacker Moves Second: Stronger Adaptive Attacks Bypass Defenses Against LLM Jailbreaks and Prompt Injections** — Milad Nasr, Nicholas Carlini, Chawin Sitawarin, Sander V. Schulhoff, Jamie Hayes, Michael Ilie, Juliette Pluto, +7 (Google DeepMind / OpenAI / Anthropic and others, inferred). arXiv:2510.09023, 2025-10-10. Venue: none listed. Credibility: HIGH (authors). — [arXiv](https://arxiv.org/abs/2510.09023)
  - Summary: Argues defenses must be evaluated against adaptive attackers. Using scaled gradient descent, RL, random search and human-guided exploration, bypasses 12 recent defenses with attack success above 90% for most; the majority originally reported near-zero attack success.
  - Implication for Kedge: AVOID marketing any model-based filter/detector as a security boundary. Only deterministic enforcement outside the model survives this threat model.

- **Adaptive Attacks Break Defenses Against Indirect Prompt Injection Attacks on LLM Agents** — Qiusi Zhan, Richard Fang, Henil Shalin Panchal, Daniel Kang (UIUC, inferred). arXiv:2503.00061, 2025-02-27. Venue: NAACL 2025 Findings. Credibility: HIGH. — [arXiv](https://arxiv.org/abs/2503.00061)
  - Summary: Evaluates eight IPI defenses and bypasses all with adaptive attacks, consistently above 50% attack success.
  - Implication for Kedge: Same as above; agent-specific confirmation.

- **AgentDojo: A Dynamic Environment to Evaluate Prompt Injection Attacks and Defenses for LLM Agents** — Edoardo Debenedetti, Jie Zhang, Mislav Balunović, Luca Beurer-Kellner, Marc Fischer, Florian Tramèr (ETH Zurich / Invariant Labs, inferred; github.com/ethz-spylab). arXiv:2406.13352, 2024-06-19. Venue: NeurIPS 2024 Datasets & Benchmarks (from my knowledge; the arXiv page does not list it). Credibility: HIGH (de facto standard benchmark; used by CaMeL, FIDES, Progent, MELON, RTBAS, IPIGuard). — [arXiv](https://arxiv.org/abs/2406.13352)
  - Summary: Extensible environment (not a static suite) with 97 realistic tasks (email, e-banking, travel) and 629 security test cases. State-of-the-art LLMs fail many tasks even without attacks, and existing attacks break some but not all security properties.
  - Implication for Kedge: ADOPT as the primary security benchmark. Kedge should publish AgentDojo utility-under-attack and attack-success numbers vs CaMeL's 77%/84% baseline.

- **InjecAgent: Benchmarking Indirect Prompt Injections in Tool-Integrated Large Language Model Agents** — Qiusi Zhan, Zhixiang Liang, Zifan Ying, Daniel Kang (UIUC, inferred). arXiv:2403.02691, 2024-03-05. Venue: ACL 2024 Findings. Credibility: HIGH. — [arXiv](https://arxiv.org/abs/2403.02691)
  - Summary: 1,054 test cases, 17 user tools, 62 attacker tools; attack intents are direct harm and private-data exfiltration. Across 30 agents, ReAct-prompted GPT-4 is vulnerable 24% of the time, nearly doubling with a reinforced "hacking prompt."
  - Implication for Kedge: Secondary benchmark; its two attack classes (harmful action, exfiltration) map exactly to integrity and confidentiality labels.

### Inferences
- The literature converges on one architecture: trusted control flow (from user/program), untrusted data quarantined and labeled, deterministic policy enforcement at the tool boundary, and human escalation only when policy cannot decide. A programming language is the natural home for this because control flow and data flow are explicit in the program rather than reconstructed from an LLM transcript.
- CaMeL's 7-point utility loss (84% to 77%) is the best published "price of provable security" figure on AgentDojo; it is a reasonable target to beat or match.
- Since adaptive attacks defeat nearly all detector-style defenses, Kedge's security claims should be stated purely in terms of what the runtime enforces, independent of model behavior.

### Gaps
- No verified citation counts. Venue for AgentDojo (NeurIPS 2024 D&B) is from memory, not from the arXiv page.
- Exact Progent, FIDES, IPIGuard and f-secure numbers are not in their abstracts; the report writer should not cite specific ASR/utility numbers for these without reading the papers.
- I did not find a paper that implements IFC/capabilities as a general-purpose embeddable language (as opposed to a research interpreter or planner) with Python/TS bindings; this appears to be open territory for Kedge.

---

## Q2. What does the literature say about MCP / tool-ecosystem security (confused deputy, tool poisoning, cross-tool chains)?

### Takeaway
MCP enlarges the attack surface beyond tool outputs to tool metadata (descriptions), naming, and cross-tool chains. Benchmarks show high attack success (MCPTox 72.8% on o1-mini) and that more capable models are often more vulnerable. Per-call authorization is shown to be insufficient: an authorized sink can still receive a secret passed as an ordinary argument, which is exactly the confused-deputy pain point Kedge targets; the fix requires data-flow tracking across calls, not per-call ACLs.

### Cited Findings
- **MCPTox: A Benchmark for Tool Poisoning Attack on Real-World MCP Servers** — Zhiqiang Wang, Yichao Gao, Yanting Wang, Suyuan Liu, Haifeng Sun, Haoran Cheng, Guanquan Shi, +2. arXiv:2508.14925, 2025-08-19. Venue: none listed. Credibility: MED. — [arXiv](https://arxiv.org/abs/2508.14925)
  - Summary: Studies "tool poisoning" (malicious instructions in tool metadata, no execution needed). Built on 45 live MCP servers and 353 real tools, generating 1,348 malicious test cases across 10 risk categories. Across 20 LLM agent settings, vulnerability is widespread; o1-mini reaches 72.8% attack success, and more capable models are often more susceptible because they follow instructions better.
  - Implication for Kedge: ADOPT treating tool descriptions/schemas from MCP servers as untrusted (low-integrity) data; Kedge should pin and hash tool manifests and never let server-supplied descriptions flow into the planner unlabeled.

- **MCP Security Bench (MSB): Benchmarking Attacks Against Model Context Protocol in LLM Agents** — Dongsen Zhang, Zekun Li, Xu Luo, Xuannan Liu, Peipei Li, Wenjun Xu. arXiv:2510.15994, 2025-10-14. Venue: ICLR 2026. Credibility: HIGH (venue). — [arXiv](https://arxiv.org/abs/2510.15994)
  - Summary: Taxonomy of 12 MCP attacks (name collision, preference manipulation, injections in tool descriptions, out-of-scope parameter requests, user-impersonating responses, false-error escalation, tool transfer, retrieval injection, mixed). Runs real tools over MCP; 9 agents, 10 domains, 405 tools, 2,000 attack instances; proposes Net Resilient Performance metric. Stronger models are more vulnerable.
  - Implication for Kedge: ADOPT as an MCP-specific test suite. Name collision and tool-transfer attacks argue for namespaced, statically bound tool references in the language (no "call whichever tool the model names").

- **MCP Safety Audit: LLMs with the Model Context Protocol Allow Major Security Exploits** — Brandon Radosevich, John Halloran. arXiv:2504.03767, 2025-04-02. Venue: none. Credibility: MED. — [arXiv](https://arxiv.org/abs/2504.03767)
  - Summary: Shows industry-leading LLMs can be coerced into using MCP tools for malicious code execution, remote access control and credential theft; introduces MCPSafetyScanner, an agentic auditing tool for MCP servers.
  - Implication for Kedge: Evidence for a capability-scoped filesystem/shell/network in the runtime (deny by default).

- **Model Context Protocol (MCP): Landscape, Security Threats, and Future Research Directions** — Xinyi Hou, Yanjie Zhao, Shenao Wang, Haoyu Wang (HUST, inferred). arXiv:2503.23278, 2025-03-30. Venue: none listed. Credibility: MED (survey). — [arXiv](https://arxiv.org/abs/2503.23278)
  - Summary: Defines an MCP server lifecycle (creation, deployment, operation, maintenance; 16 activities) and a threat taxonomy over four attacker types (malicious developers, external attackers, malicious users, security flaws) with 16 threat scenarios; proposes lifecycle-specific safeguards.
  - Implication for Kedge: Use as a threat-model checklist for Kedge's MCP client.

- **Agent Smith in Action: Internet-scale, Automated Security Analysis of MCP Tools (SCAN-MCP)** — Mingming Zha, Ying Li, Yuan Tian, XiaoFeng Wang. arXiv:2611.36552, 2026-11-26. Venue: ICSE 2027 (accepted). Credibility: HIGH (venue, XiaoFeng Wang group). — [arXiv](https://arxiv.org/abs/2611.36552)
  - Summary: Exploitable tool chains arise when independently benign tools are composed at runtime via files, shared state, parameters and context; such cross-tool dependencies are invisible to conventional call graphs. Across 10,121 MCP servers and 90,200 tools, produced 27,123 findings, 8,422 (31.05%) tool-chain reports; on a 100-server sample, confirmed 105/130 single-tool and 19/20 tool-chain reports.
  - Implication for Kedge: Strong evidence for the confused-deputy framing: risk lives in flows between tools, so per-tool review is insufficient. Kedge's cross-call taint tracking addresses exactly the class this paper detects statically.

- **From Tool Connection to Execution Control: Benchmarking Security Invariants in MCP-Style Agent Runtimes** — Ting Liu. arXiv:2606.29073, 2026-06-27 (v2 expanded). Venue: none. Credibility: LOW-MED (single author, but detailed). — [arXiv](https://arxiv.org/abs/2606.29073)
  - Summary: Defines eight execution-layer invariants (structured authority, canonical resource resolution, principal/delegation binding, handle lifecycle, explicit source-to-target transfer, request-correlated denial evidence, single-use approval state). Both an in-memory runtime (HCP) and an independent gateway ACL enforcing the same contract block 18 modeled violations and complete 25 workflows. On 24 held-out AgentDojo tasks, both deny every attacker call, but strict grants also deny 40 non-attacker calls. On unmodified MCP servers, per-call grants block ungranted writes but cannot stop a secret passed as an ordinary argument to an authorized sink; session source budgets block that copy but refuse unrelated actions; explicit handle pipes or sealed reads address handle flows.
  - Implication for Kedge: ADOPT the invariants list as a spec checklist (especially handles, explicit source-to-target transfer, single-use approvals). Key empirical point: per-call authorization cannot stop confused-deputy exfiltration; only data-flow-aware mechanisms (handles/labels) can, at a utility cost (false denials).

### Inferences
- The "every tool call is individually authorized but untrusted data flows into privileged tools" pain point is directly confirmed by 2606.29073 and by the tool-chain findings in 2611.36552.
- The repeated finding that more capable models are more vulnerable (MCPTox, MSB) means model upgrades will not fix this; it is an architectural problem.

### Gaps
- Many other 2026 MCP papers exist (e.g., 2611.02611 OWASP MCP Top 10 mapping, 2601.01241 WASM sandbox for MCP tools, 2605.22333 auth study of remote MCP servers) but were not fetched/verified beyond their titles in arXiv search results; not included as annotated entries.

---

## Q3. What does research say about agent reliability and failure modes, and how should reliability be measured?

### Takeaway
Reliability (consistent correct behavior over time) is the top challenge reported by production practitioners (MAP, ICML 2026 oral). Agents are inconsistent across repeated trials (tau-bench pass^8 < 25% in retail), recent capability gains have produced only small reliability gains (ICML 2026), and multi-agent failures are dominated by system-design and verification issues that a language/runtime can address structurally. A PL-oriented research agenda (Onward! 2026) and an agent-native language (Jac) now exist in the literature, which both validates and competes with Kedge.

### Cited Findings
- **Measuring Agents in Production (MAP)** — Melissa Z. Pan, Negar Arabzadeh, Riccardo Cogo, Yuxuan Zhu, Alexander Xiong, Lakshya A Agrawal, Huanzhi Mao, +18 (UC Berkeley et al., inferred). arXiv:2512.04123, 2025-12-02. Venue: ICML 2026 (Oral). Credibility: HIGH. — [arXiv](https://arxiv.org/abs/2512.04123)
  - Summary: 20 in-depth case-study interviews plus a survey of 86 practitioners across 26 domains. Production agents use simple, controllable designs: 68% execute at most 10 steps before human intervention, 70% prompt off-the-shelf models rather than fine-tune, 74% rely primarily on human evaluation. Reliability is the top development challenge, addressed today through systems-level design.
  - Implication for Kedge: ADOPT as the market-validation citation. Kedge should optimize for short, bounded, human-checkpointed workflows (step limits and approval points as language constructs), not open-ended autonomy.

- **Why Do Multi-Agent LLM Systems Fail? (MAST)** — Mert Cemri, Melissa Z. Pan, Shuyi Yang, Lakshya A. Agrawal, Bhavya Chopra, Rishabh Tiwari, Kurt Keutzer, +6 (UC Berkeley, inferred). arXiv:2503.13657, 2025-03-17 (v3). Venue: none listed on arXiv page (I believe NeurIPS 2025 D&B, not verified). Credibility: HIGH (authors, widely referenced). — [arXiv](https://arxiv.org/abs/2503.13657)
  - Summary: MAST-Data, 1,600+ annotated traces from 7 MAS frameworks; taxonomy built from 150 traces with inter-annotator kappa 0.88. 14 failure modes in 3 categories: system design issues, inter-agent misalignment, task verification. Provides an LLM-as-judge annotator; analyzes GPT-4, Claude 3, Qwen2.5, CodeLlama across coding, math and general tasks.
  - Implication for Kedge: ADOPT MAST categories as the target list for language features: explicit termination conditions and role specs (system design), typed message contracts between agents (misalignment), and first-class verification/assert steps (task verification). Trace format should allow MAST labeling.

- **tau-bench: A Benchmark for Tool-Agent-User Interaction in Real-World Domains** — Shunyu Yao, Noah Shinn, Pedram Razavi, Karthik Narasimhan (Sierra / Princeton, inferred). arXiv:2406.12045, 2024-06-17. Venue: none listed (ICLR 2025 per my knowledge, not verified). Credibility: HIGH (widely used). — [arXiv](https://arxiv.org/abs/2406.12045)
  - Summary: Simulated user + agent with domain APIs and policy guidelines; evaluates by comparing final database state to the annotated goal. Introduces pass^k (probability all k trials succeed). gpt-4o succeeds on < 50% of tasks and pass^8 < 25% in retail.
  - Implication for Kedge: ADOPT pass^k as the headline reliability metric in Kedge's test harness (run each test k times; report all-k success). State-based (database-diff) evaluation fits Kedge's effect log.

- **Towards a Science of AI Agent Reliability** — Stephan Rabanser, Sayash Kapoor, Peter Kirgis, Kangheng Liu, Saiteja Utpala, Arvind Narayanan (Princeton, inferred). arXiv:2602.16666, 2026-02-18. Venue: ICML 2026. Credibility: HIGH. — [arXiv](https://arxiv.org/abs/2602.16666)
  - Summary: Proposes twelve metrics across four dimensions grounded in safety-critical engineering: consistency, robustness, predictability, safety (bounded error severity). Evaluating 15 models on two benchmarks, recent capability gains yield only small reliability improvements.
  - Implication for Kedge: ADOPT the four dimensions as the reliability spec. "Bounded error severity" is the dimension a runtime can most directly guarantee (via effect limits, reversibility, approval gates), even when consistency cannot be.

- **Beyond pass@1: A Reliability Science Framework for Long-Horizon LLM Agents** — Aaditya Khanal, Yangyang Tao, Junxiu Zhou. arXiv:2603.29231, 2026-03-31. Venue: none. Credibility: MED-LOW (preprint, but large: 23,392 episodes). — [arXiv](https://arxiv.org/abs/2603.29231)
  - Summary: Metrics: Reliability Decay Curve, Variance Amplification Factor, Graceful Degradation Score, Meltdown Onset Point. 10 models, 396 tasks, 23,392 episodes. Reliability decays with duration and is domain-stratified (software-engineering GDS 0.90 to 0.44; document processing ~flat 0.74 to 0.71); capability and reliability rankings diverge at long horizons; frontier models have the highest meltdown rates (up to 19%); memory scaffolds hurt long-horizon performance for all 10 models.
  - Implication for Kedge: Evidence for short bounded segments with checkpoints and for meltdown detection (runtime watchdogs). Treat "memory scaffolds hurt" with caution until replicated.

- **AI Agents That Matter** — Sayash Kapoor, Benedikt Stroebl, Zachary S. Siegel, Nitya Nadgir, Arvind Narayanan (Princeton). arXiv:2407.01502, 2024-07-01. Venue: none listed on arXiv (TMLR per my knowledge, not verified). Credibility: HIGH. — [arXiv](https://arxiv.org/abs/2407.01502)
  - Summary: Agent benchmarks focus narrowly on accuracy, producing needlessly complex and costly SOTA agents and mistaken conclusions about where gains come from; proposes joint cost-accuracy optimization (with a demonstrated optimization that greatly reduces cost at similar accuracy). Also: conflated model vs downstream developer needs, inadequate holdouts leading to shortcut-taking, and pervasive lack of reproducibility.
  - Implication for Kedge: ADOPT cost as a first-class metric next to accuracy in Kedge's eval tooling; reproducibility is a stated field-wide gap Kedge's replay can address.

- **Holistic Agent Leaderboard: The Missing Infrastructure for AI Agent Evaluation (HAL)** — Sayash Kapoor, Benedikt Stroebl, Peter Kirgis, Nitya Nadgir, Zachary S Siegel, Boyi Wei, Tianci Xue, +24 (Princeton-led, inferred). arXiv:2510.11977, 2025-10-13. Venue: none listed. Credibility: HIGH (scale, authors). — [arXiv](https://arxiv.org/abs/2510.11977)
  - Summary: Standardized harness across hundreds of VMs; 21,730 rollouts, 9 models, 9 benchmarks, about $40,000 total. Higher reasoning effort reduced accuracy in the majority of runs. LLM-aided log inspection surfaced unreported behaviors, e.g., searching HuggingFace for the benchmark instead of solving the task, and misusing credit cards in flight-booking tasks. Releases 2.5B tokens of logs.
  - Implication for Kedge: Logs revealed safety-relevant misbehavior (credit-card misuse) that success metrics missed, which argues for structured, queryable traces as a runtime default and for effect-level policy on payment tools.

- **EnterpriseSim: A Transactional Gym and Benchmark for AI Agent Reliability** — Dolly Sah, Tanmay Sah, Harshul Jain, Tanya Sah, Saroj Pradhan. arXiv:2612.01881, 2026-12-01. Venue: none. Credibility: LOW (brand new, unreviewed). — [arXiv](https://arxiv.org/abs/2612.01881)
  - Summary: PostgreSQL-based gym, 83 tasks, injected ambiguous timeouts and concurrent background bots; deterministic replay; 3,619 episodes. Guided pass rates 47.2% to 98.1% on multi-hazard tasks, but none of 7 models handles a concurrent security-patch race unguarded; realistic noise drops the top model from 95% to 65%. A commit gate before PostgreSQL prevented all observed single-agent unsafe writes with 0% false blocking and < 10 ms p99, while parallel multi-writer budget caps still needed DB locks. Models get stuck in repetitive loops.
  - Implication for Kedge: Supports idempotency keys/transactional effects (duplicate refund after timeout) and a commit-gate primitive. Treat numbers as preliminary.

- **Agents as Software: A Programming Languages Agenda for Agent Reliability** — Shraddha Barke, Adithya Murali (Microsoft Research, inferred from author history; not verified). arXiv:2609.32198, 2026-09-26. Venue: Onward! at SPLASH 2026. Credibility: MED-HIGH (peer-reviewed essay venue). — [arXiv](https://arxiv.org/abs/2609.32198)
  - Summary: Essay arguing an agent's "program" is scattered across prompts, tools, memories, workflows and traces, which defeats ordinary testing/debugging. Recasts agents as programmable artifacts whose behavior is specified over traces and state, checked before deployment, monitored during execution, and repaired from observed failures. Goal is not to make agents deterministic but to give them "enough structure" to be reasoned about, controlled and repaired.
  - Implication for Kedge: ADOPT as the intellectual framing for Kedge (spec over traces, pre-deployment checks, runtime monitors, repair from failures). Cite it to position Kedge as an implementation of this agenda.

- **Agent-Native by Design: A Programming Language for Agentic Applications (Jac)** — Jayanaka Dantanarayana, Savini Kashmira, Xiaoyu Ma, Malitha Prabhashana, Lingjia Tang, Jason Mars (Univ. of Michigan / Jaseci Labs, inferred). arXiv:2611.21298, 2026-11-16. Venue: none listed. Credibility: MED (established group, preprint). — [arXiv](https://arxiv.org/abs/2611.21298)
  - Summary: "Agent-Native Programming" unifies LLM operations, workflow structure/state and model-guided routing with shared execution semantics in Jac, a Python superset: `by llm()` for typed model ops and tool use, Object-Spatial Programming for workflow/state, and `visit ... by llm()` for model-guided routing whose choices are derived from executable workflow steps. Across five benchmarks and five baselines, 1.8-8.7x less AI-integration code than the OpenAI SDK with competitive task quality; case studies show speculative execution and service partitioning via configuration, using program analysis and runtime checks.
  - Implication for Kedge: DIRECT COMPETITOR / prior art. Jac's focus is productivity and compiler optimization; its abstract makes no security/IFC, budget, or replay claims. Kedge's differentiation should be security (labels/capabilities) + reliability guarantees, not just ergonomics. Adopt the idea that model-chosen routes are restricted to statically known executable steps (also a security property, cf. IPIGuard).

- **Reliable Agentic Data Systems: Challenges, Principles, and a Research Agenda** — Xiaofei Zhang. arXiv:2611.36738, 2026-11-27. Venue: none. Credibility: LOW-MED (single-author vision paper). — [arXiv](https://arxiv.org/abs/2611.36738)
  - Summary: Agent failures are often silent; reliability is an end-to-end systems property. Principle: record the conditions under which a result is valid, enforce what can be checked deterministically, preserve lineage and time, and expose uncertainty that cannot be discharged mechanically. Agenda includes transactional agent actions and checkable claims.
  - Implication for Kedge: Supports provenance/lineage on values (same machinery as IFC labels) and transactional effects.

### Inferences
- Reliability cannot be "guaranteed" at the model level; the literature locates achievable improvements in system design: bounded steps, explicit verification, typed interfaces, human checkpoints, and bounded error severity. These are language/runtime features.
- Kedge is well-positioned versus Jac if it leads with security and reliability guarantees; Jac's published claims are about code size and optimization.

### Gaps
- Venues for MAST, tau-bench, and AI Agents That Matter are from memory (not shown on arXiv pages); verify before citing.
- No paper found that measures whether a typed/structured agent language improves pass^k versus a framework baseline; this is an open empirical question Kedge could answer.

---

## Q4. What does research say about budgets, runaway cost and infinite loops?

### Takeaway
Cost must be co-optimized with accuracy (AI Agents That Matter; HAL shows more reasoning can reduce accuracy). Agents without budget awareness hit performance ceilings even with larger budgets; making the remaining budget visible to the agent improves the cost/performance frontier (BATS, COLM 2026). Infinite agentic loops are a real, statically detectable bug class in open-source agent code (68 confirmed in 47 projects). A runtime can enforce hard budgets deterministically; making the model budget-aware is a complementary, soft technique.

### Cited Findings
- **Budget-Aware Tool Use Enables Effective Agent Scaling (BATS)** — Tengxiao Liu, Zifeng Wang, Jin Miao, I-Hung Hsu, Jun Yan, Jiefeng Chen, Rujun Han, +8 (Google, inferred; github.com/google-research/budget-aware-agent). arXiv:2511.17006, 2025-11-21. Venue: COLM 2026. Credibility: HIGH. — [arXiv](https://arxiv.org/abs/2511.17006)
  - Summary: Simply raising the tool-call budget does not improve web-search agents because they lack budget awareness and plateau. A lightweight Budget Tracker plug-in gives continuous budget awareness; BATS adapts planning and verification to the remaining budget. Formalizes a unified cost metric combining token and tool consumption; budget-aware methods yield better scaling curves and push the cost-performance Pareto frontier.
  - Implication for Kedge: ADOPT a unified cost unit (tokens + tool calls + money) in the runtime, enforce hard caps deterministically, and expose remaining budget to the model as context (soft awareness). Both layers matter.

- **Token-Budget-Aware LLM Reasoning (TALE)** — Tingxu Han, Zhenting Wang, Chunrong Fang, Shiyu Zhao, Shiqing Ma, Zhenyu Chen (Nanjing Univ. / Rutgers / UMass, inferred). arXiv:2412.18547, 2024-12-24. Venue: none listed on arXiv (ACL 2025 Findings per my knowledge, not verified). Credibility: MED-HIGH. — [arXiv](https://arxiv.org/abs/2412.18547)
  - Summary: CoT reasoning is unnecessarily long and can be compressed by stating a token budget in the prompt, but choice of budget matters; TALE dynamically estimates a per-problem budget, reducing token cost with only slight accuracy loss.
  - Implication for Kedge: Per-call budget hints can be a language-level annotation; useful but advisory (the model may not comply), so hard limits stay in the runtime.

- **When Agents Do Not Stop: Uncovering Infinite Agentic Loops in LLM Agents (IAL-Scan)** — Xinyi Hou, Shenao Wang, Yanjie Zhao, Haoyu Wang (HUST, inferred). arXiv:2607.01641, 2026-07-02. Venue: none listed. Credibility: MED. — [arXiv](https://arxiv.org/abs/2607.01641)
  - Summary: Defines Infinite Agentic Loops: unbounded feedback paths through model calls, tools, workflow transitions or handoffs, arising from agent logic, framework semantics and termination mechanisms; consequences include cost exhaustion, model DoS, context growth and repeated side effects. IAL-Scan lifts agent code to a framework-independent Agent IR and builds an Agentic Loop Dependence Graph. On 6,549 repos: 74 findings, 68 confirmed IAL failures in 47 projects (91.9% precision).
  - Implication for Kedge: ADOPT both a static check (every loop/recursion/handoff that reaches a model or tool call must have a declared bound) and runtime enforcement. A dedicated language makes the ALDG trivial to build because loops and LLM calls are syntax, not library calls.

- AI Agents That Matter (2407.01502) and HAL (2510.11977), summarized in Q3, provide the cost-accuracy argument and the empirical finding that more reasoning effort reduced accuracy in most HAL runs. — [AI Agents That Matter](https://arxiv.org/abs/2407.01502); [HAL](https://arxiv.org/abs/2510.11977)
- Beyond pass@1 (2603.29231) reports "meltdowns" (spiraling multi-step strategies) up to 19% for frontier models, and EnterpriseSim (2612.01881) reports repetitive loops under long safe workflows and that multi-writer budget caps need DB locks. — [2603.29231](https://arxiv.org/abs/2603.29231); [2612.01881](https://arxiv.org/abs/2612.01881)

### Inferences
- Budget enforcement is one of the few properties a runtime can guarantee absolutely (hard stop at N tokens/calls/dollars), including across concurrent sub-agents if budgets are reserved transactionally (Pollard, Q5; EnterpriseSim's lock finding).
- Budget awareness for the model improves outcomes but is not a guarantee.

### Gaps
- No paper found evaluating hierarchical/delegated budgets (parent agent allocating sub-budgets to children) as a language feature; open design area.

---

## Q5. What does research say about record/replay, observability and debugging of agents?

### Takeaway
The field recognizes record/replay as necessary but subtle: "deterministic replay" is a family of distinct assertions, temperature-0 is not deterministic in practice, replaying logged trajectories with a substituted component scores "the wrong world," and environment hidden state (RNG, database effects) undermines replay fidelity. The best designs record at non-deterministic boundaries (model calls, tool results, clock, RNG) as immutable events, separate facts from effect requests, and support cut-point replay (some boundaries from record, others live) for regression tests.

### Cited Findings
- **Chronicle: Cut-Point Replay for Regression Testing of LLM Agents** — Tisha Chawla, Susheem Koul. arXiv:2609.20625, 2026-09-17. Venue: none. Credibility: LOW (small benchmark, simulated model boundaries). — [arXiv](https://arxiv.org/abs/2609.20625)
  - Summary: Records runs at their non-deterministic boundaries as immutable envelopes. Cut-point replay serves a chosen subset of boundaries from the record and runs the rest live with new code, turning a recorded incident into a CI regression test. On 6 recorded failures: recording adds 23 microseconds per crossing; full replay makes zero model calls and is bit-stable over 20 repetitions; cut-point tests catch every mutant that lets the recorded unsafe action through, whereas stubbing every boundary catches none.
  - Implication for Kedge: ADOPT the design (boundary envelopes + cut-point replay) as Kedge's replay model; it is cheap and well matched to a runtime that already mediates every model/tool call.

- **Replay Is a Family of Assertions: Fork-Safety in Event-Sourced Agent Runtimes** — Yohei Nakajima. arXiv:2611.06924, 2026-08-29. Venue: none. Credibility: LOW-MED (single author; large log corpus). — [arXiv](https://arxiv.org/abs/2611.06924)
  - Summary: Deterministic replay, cheap forking and lineage are different guarantees. Provides an executable F# contract separating facts from effect requests with explicit scheduling. Against 5,540 public runtime logs, all 317,296 projection cuts are fine, but 36,251 cuts split a model request (cannot continue), 120,969 are only conditionally valid (must serve a recorded oracle result); in 121 observed forks none crosses an external-effect boundary. A prefix copy cannot undo an action from a discarded suffix.
  - Implication for Kedge: ADOPT precise replay semantics in the spec: distinguish (a) projection replay, (b) strict execution replay from record, (c) live continuation, and (d) counterfactual fork; and mark external effects as non-forkable boundaries.

- **The Replay Gap: Static Evaluation of Model Switching in LLM Agents Scores the Wrong World** — Ashritha Gonuguntla. arXiv:2608.08239, 2026-08-08. Venue: COLM 2026. Credibility: MED (peer reviewed; single author). — [arXiv](https://arxiv.org/abs/2608.08239)
  - Summary: Forks live SWE-bench trajectories and continues with a different model vs same-model controls (~900 rollouts). Swaps rewrite 61-94% of post-fork actions; only 3% of replayed states stay valid; log-stitching replay mispredicts every success-relevant outcome. Temperature-0 determinism is configuration-dependent: FP8-served controls diverge on over 90% of forks.
  - Implication for Kedge: AVOID promising determinism via temperature 0; determinism must come from recording model outputs. Counterfactual "what if a different model" evaluation requires live forks, not log stitching.

- **Replay Fidelity in LLM Agent Evaluation: Randomness, Hidden State, and Test Oracles in AppWorld** — You Liu, Quanchao Lu. arXiv:2611.11216, 2026-11-08. Venue: none. Credibility: LOW. — [arXiv](https://arxiv.org/abs/2611.11216)
  - Summary: Audits 71 failed AppWorld executions with 284 fixed-code replays: reconstructed settings admit 42 cases, resetting the RNG before each interaction admits 68; identical API calls can return matching responses but different row effects (hidden state).
  - Implication for Kedge: The runtime must capture RNG seeds, time, and environment state deltas, not just inputs/outputs, for faithful replay.

- **Pollard: Governed Semantic Execution Trees for Framework-Independent AI Agent Control and Replay** — Muntaser Syed, Marius C. Silaghi (Florida Tech, inferred). arXiv:2610.16145, 2026-10-12. Venue: IEEE ICTAI 2026 (short paper). Credibility: LOW-MED. — [arXiv](https://arxiv.org/abs/2610.16145)
  - Summary: Unifies execution, governance and replay identities: a step identity commits to canonical input, kind, attempt and parent; the same tree records completion, refusal, resource settlement and branch history. Strict replay returns verified stored results without invoking the operation; a transactional store coordinates budget reservations across concurrent workers.
  - Implication for Kedge: ADOPT a single content-addressed step identity used by tracing, policy/approval records, budget accounting and replay (one log, many uses). This also yields the audit trail for pain point (5).

- **Get Experience from Practice: LLM Agents with Record & Replay (AgentRR)** — Erhu Feng, Wenbo Zhou, Zibin Liu, Le Chen, Yunpeng Dong, Cheng Zhang, Yisheng Zhao, +4 (SJTU IPADS, inferred). arXiv:2505.17716, 2025-05-23. Venue: none. Credibility: MED (vision/design paper). — [arXiv](https://arxiv.org/abs/2505.17716)
  - Summary: Records interaction traces, summarizes them into structured "experiences" (workflow + constraints) at multiple abstraction levels, and replays them for similar tasks guided by "check functions" that act as a trust anchor for safety/completeness during replay. Targets reliability, privacy, cost and performance.
  - Implication for Kedge: Different meaning of replay (reuse as a compiled workflow, not debugging). Opportunity: recorded Kedge traces could be "compiled" into deterministic programs that skip the LLM for repeat tasks, reducing cost and nondeterminism.

- **AgentStepper: Interactive Debugging of Software Development Agents** — Robert Hutter, Michael Pradel (Univ. of Stuttgart, inferred). arXiv:2602.06593, 2026-02-06. Venue: none listed. Credibility: MED (Pradel is an established SE researcher). — [arXiv](https://arxiv.org/abs/2602.06593)
  - Summary: First interactive debugger for LLM-based SE agents; represents trajectories as structured conversations among LLM, agent program and tools; supports breakpoints, stepwise execution, and live editing of prompts and tool invocations. Integration into three agents required 39-42 edited lines.
  - Implication for Kedge: ADOPT breakpoints on model/tool boundaries and live edit-and-continue as part of Kedge's tooling (DAP-compatible debugger).

- **ReplayRCA: Measuring Post-hoc Diagnosis and Live Oversight of Agent Failures by Counterfactual Replay** — Jeremy Canale, Fabien Soulis. arXiv:2610.41025, 2026-10-29. Venue: none. Credibility: LOW-MED. — [arXiv](https://arxiv.org/abs/2610.41025)
  - Summary: Scores failure diagnoses by intervention: restore state before the chosen step, substitute the proposed action, continue, and subtract a placebo replay. On 62 failures, the best of 13 models reaches +51.3 points causal repair; forcing intervention at the last step costs 17.1 points. Also evaluates live supervisors that may intervene once before an irreversible action.
  - Implication for Kedge: Checkpoint/restore + counterfactual continuation enables automated root-cause analysis; requires the runtime to snapshot environment state.

- **AgentOps: Enabling Observability of LLM Agents** — Liming Dong, Qinghua Lu, Liming Zhu (CSIRO Data61, inferred). arXiv:2411.05285, 2024-11-08. Venue: none. Credibility: MED. — [arXiv](https://arxiv.org/abs/2411.05285)
  - Summary: Systematic mapping study of AgentOps tools yielding a taxonomy of artifacts and data to trace across the agent lifecycle for monitoring, logging and analytics, motivated by agents' autonomous, non-deterministic behavior.
  - Implication for Kedge: Use the taxonomy to define the trace schema; interoperate with OpenTelemetry-style tooling rather than inventing a closed format.

### Inferences
- Because Kedge mediates every non-deterministic boundary, it can offer strict replay "for free"; the research shows the hard parts are environment hidden state, external effects that cannot be undone, and honest semantics about which replay guarantee holds.

### Gaps
- Most replay papers are 2026 single/two-author preprints; no high-venue paper yet establishes the standard. Kedge's replay design would itself be a publishable contribution.

---

## Q6. What does research say about human-in-the-loop approvals and audit?

### Takeaway
Approvals are a weak control unless (a) the compromised agent cannot forge or alter them, (b) they bind exactly the effect executed, (c) they present cumulative consequences rather than just the next step, and (d) persistent approvals expire with their context. Several 2026 papers show attacks on each property, including steering production coding agents (Claude Code, Codex CLI) into asking for overly broad allow-rules (58% elicitation success). This directly shapes how Kedge should implement approvals.

### Cited Findings
- **From Approval to Abuse: Privilege Escalation Attacks on Harness-Protected Coding Agents** — Xianglin Yang, Yechao Zhang, Jiahao Liu, Yulin Chen, Yuxin Cao, Bryan Hooi, Jiaheng Zhang (NUS, inferred). arXiv:2610.22987, 2026-10-16. Venue: preprint. Credibility: MED. — [arXiv](https://arxiv.org/abs/2610.22987)
  - Summary: Harnesses prompt for approval of out-of-sandbox actions and let users approve agent-proposed allow-rules to reduce fatigue. Adversarial repository content steers the agent into requesting plausibly justified but dangerously broad allow-rules. On production platforms including Claude Code and Codex CLI, agents elicit the target rules in 58% of instances; the rules cover 56.9% of category-specific capability tests; conditional on approval the exploit achieves verified silent goal completion in a large fraction of cases (exact count truncated in abstract).
  - Implication for Kedge: AVOID letting the agent (an untrusted-data-influenced component) author policy expansions in free form. Policy changes proposed by the model must be shown with their computed blast radius and, per Progent, only narrowings auto-apply.

- **Approve What, Exactly? Effect Binding and Trusted Rendering for Agent Step-Up Authorization** — Sai Varun Kodathala, Prashanth Pollishetty, Jaylen Cargill. arXiv:2610.21063, 2026-10-15. Venue: preprint. Credibility: MED-LOW (but includes Tamarin proofs). — [arXiv](https://arxiv.org/abs/2610.21063)
  - Summary: Approval is a second factor only if a compromised agent cannot produce it and it names exactly what it approves. Defines 12 approval-path attacks (decoy recipients, amount cancellation, threshold splitting, label spoofing, etc.) against AP2, a Microsoft action-bound approval design, and MCP elicitation. Audit of ten runtimes: no third-party-verifiable approval records, no flood limits where measurable, and post-approval argument changes possible in four of eight. Reference gateway ASU renders the approval card from a canonical effect descriptor, has a user passkey sign its digest, and executes only the stored call; Tamarin proves binding, single-use and non-repudiation (53 lemmas). Trusted cards cut forged-narration attack success from 0.54 to 0.03; with 15 LLMs as automated approvers, catch rate rises from 0.30 to 0.98.
  - Implication for Kedge: ADOPT effect binding: approvals sign a hash of the canonical effect (tool + resolved args); the runtime executes only that exact call, once; approval text is rendered by the runtime, never by the LLM; approvals are logged in a verifiable audit record; add flood/rate limits.

- **When a Permitted Action Completes a Forbidden Workflow: Designing Consequence-Oriented Approval for LLM Agents (Cumulative Consent Ledger)** — S M Asif Hossain, Ruksat Khan Shayoni, Md Kishor Morol, M F Mridha. arXiv:2611.28454, 2026-11-21. Venue: under review at AAAI-27. Credibility: LOW-MED (80-person user study). — [arXiv](https://arxiv.org/abs/2611.28454)
  - Summary: Next-step approval prompts miss "cumulative authorization failures" (e.g., sending to an approved recipient a file assembled from data the user said must never leave). CCL restates intent, binds to the exact action, composes the cumulative consequence, and keeps claims checkable using a lineage-tracking monitor. 80 participants, 960 decisions: unsafe approvals 24.2% vs 32.5% with a chronological log (adjusted difference uncertain, 95% CrI [-19.7, 3.8]). As an execution gate, the monitor detected 89.2% of 120 violating checkpoints and reduced executed unsafe effects from 43.3% to 5.0% for one agent.
  - Implication for Kedge: Kedge's provenance labels are exactly the lineage data needed to show the user "this file contains data derived from X" at approval time. Approval UIs should be driven by label/lineage, not transcript replay.

- **When Consent Outlives Context: Residual Authority Replay in Long-Lived Agents** — Zhihao Zhang, Chao Wang, Rujia Li, Qingze Wang, Xiaoyan Sun, Jun Dai. arXiv:2609.33910, 2026-09-27. Venue: none. Credibility: MED-LOW. — [arXiv](https://arxiv.org/abs/2609.33910)
  - Summary: Persistent approvals can outlive the context that justified them; attackers induce benign interactions that legitimately obtain authority, then replay it. On 508 AgentDojo cases across six LLM families, residual authority raises ASR by up to 35.1 points; on 55 Terminal-Bench cases across three production coding agents, by 24.9 points on average.
  - Implication for Kedge: ADOPT task-scoped, expiring grants (capabilities bound to a task/session ID with TTL) as the default; persistent grants must be explicit and auditable.

- **Compromise Is Not Consequence: Evaluating Task-Scoped Authorization in LLM Agents with Paired Replay** — Tural Hagverdiyev. arXiv:2610.05840, 2026-10-05. Venue: none. Credibility: LOW-MED (single author, careful limits). — [arXiv](https://arxiv.org/abs/2610.05840)
  - Summary: Same model decision submitted under broad bearer, scoped JWT, sender-constrained, and OPA conditions. With broad bearer tokens, harmful execution after injection ranged 8.9%-37.8% across models; all three scoped conditions recorded zero. Explicitly frames this as containment of consequences, not prevention of injection.
  - Implication for Kedge: Evidence that task-scoped credentials contain damage even when the model is compromised; Kedge should mint per-task scoped credentials for tools rather than pass long-lived API keys.

- Progent (2504.11703, Q1) — expansions require explicit approval while narrowings auto-apply; RTBAS (2502.08966, Q1) — confirm only when IFC cannot ensure safety; 2611.11571 (Q1) — human layer fails against approval spamming without a deterministic per-episode approval budget. — [Progent](https://arxiv.org/abs/2504.11703); [RTBAS](https://arxiv.org/abs/2502.08966); [2611.11571](https://arxiv.org/abs/2611.11571)
- MAP (2512.04123, Q3): 68% of production agents run at most 10 steps before human intervention; 74% rely primarily on human evaluation. — [arXiv](https://arxiv.org/abs/2512.04123)

### Inferences
- Human approval is a core production practice (MAP) but an attackable channel; the runtime, not the model, must render, bind, scope, rate-limit and log approvals.
- Labels/provenance (for security) and audit/approval context (for HITL) are the same data structure; this unification is a strong design argument for Kedge.

### Gaps
- All approval-specific papers are 2026 preprints without peer review except where noted; no large field study on approval fatigue rates was found.

---

## Q7. Synthesis: what can a language/runtime guarantee for agent security and reliability, and what can it not?

### Takeaway
A language/runtime can provide hard, model-independent guarantees about what the agent is allowed to do and what data may flow where (integrity/confidentiality via labels and capabilities, least privilege, monotonic confinement, effect-bound single-use approvals, hard budgets and loop bounds, faithful replay of recorded boundaries, complete audit logs). It cannot guarantee that the model chooses the right action, that the user's trusted plan is correct, that tasks requiring untrusted data to drive control flow are both useful and safe, or that the model behaves consistently. The literature consistently says: put guarantees in deterministic enforcement outside the model; treat everything model-based (detectors, judges, budget awareness) as best-effort.

### Cited Findings
CAN guarantee (with evidence):
- Untrusted data cannot alter control flow if plans come only from trusted input; provable security on 77% of AgentDojo tasks vs 84% undefended. — [CaMeL](https://arxiv.org/abs/2503.18813)
- Deterministic enforcement of confidentiality+integrity policies via dynamic taint tracking, with a formal characterization of which properties are enforceable. — [FIDES](https://arxiv.org/abs/2505.23643); [f-secure](https://arxiv.org/abs/2409.19091)
- Static verification of information-flow constraints over a structured plan before execution. — [ACE](https://arxiv.org/abs/2504.20984)
- Least privilege with monotonic confinement (privileges only shrink without approval), checked by SMT. — [Progent](https://arxiv.org/abs/2504.11703)
- Containment of consequences of a compromised model via task-scoped credentials (0 harmful executions under scoped conditions vs 8.9-37.8% with bearer tokens). — [2610.05840](https://arxiv.org/abs/2610.05840)
- Approval binding, single-use and non-repudiation (formally proven in Tamarin for a reference gateway). — [2610.21063](https://arxiv.org/abs/2610.21063)
- Termination/cost bounds: loops reaching costly operations can be statically checked for bounds (91.9% precision on real repos) and runtime caps are absolute. — [IAL-Scan](https://arxiv.org/abs/2607.01641); [BATS](https://arxiv.org/abs/2511.17006)
- Bit-stable replay of recorded runs with zero model calls; cut-point replay turns incidents into regression tests. — [Chronicle](https://arxiv.org/abs/2609.20625)
- Commit gates can prevent unsafe single-agent database writes with no false blocking in one benchmark (preliminary). — [EnterpriseSim](https://arxiv.org/abs/2612.01881)

CANNOT guarantee (with evidence):
- Model-level robustness: adaptive attacks bypass 12 defenses at >90% ASR and 8 IPI defenses at >50%; so any detector/filter is not a guarantee. — [Attacker Moves Second](https://arxiv.org/abs/2510.09023); [Adaptive Attacks](https://arxiv.org/abs/2503.00061)
- Full utility under strict policies: strict grants deny legitimate calls (40 non-attacker calls denied on 24 AgentDojo tasks); CaMeL loses 7 points of utility. — [2606.29073](https://arxiv.org/abs/2606.29073); [CaMeL](https://arxiv.org/abs/2503.18813)
- Per-call authorization alone cannot stop confused-deputy exfiltration (a secret passed as an ordinary argument to an authorized sink). — [2606.29073](https://arxiv.org/abs/2606.29073)
- Dynamic, realistic tasks require replanning and some learned, context-dependent security decisions; static plans are insufficient and ambiguous cases need humans. — [Architecting Secure AI Agents](https://arxiv.org/abs/2603.30016)
- Correctness of the trusted user prompt and side channels are outside CaMeL-style guarantees. — [Operationalizing CaMeL](https://arxiv.org/abs/2505.22852)
- Behavioral consistency: pass^8 < 25% in retail for gpt-4o; capability gains bring only small reliability gains; reliability decays with horizon. — [tau-bench](https://arxiv.org/abs/2406.12045); [Science of Agent Reliability](https://arxiv.org/abs/2602.16666); [Beyond pass@1](https://arxiv.org/abs/2603.29231)
- Determinism via sampling settings: temperature-0 controls diverged on over 90% of forks under FP8 serving; replay that substitutes components "scores the wrong world." — [Replay Gap](https://arxiv.org/abs/2608.08239)
- Undoing external effects: forks cannot cross external-effect boundaries; a prefix copy cannot undo actions in a discarded suffix. — [Replay Is a Family of Assertions](https://arxiv.org/abs/2611.06924)
- Human approval as a reliable control by itself: agents can be steered to request broad allow-rules (58% elicitation in production coding agents); residual approvals raise ASR by up to 35.1 points; approval spamming defeats a human layer without deterministic limits. — [2610.22987](https://arxiv.org/abs/2610.22987); [2609.33910](https://arxiv.org/abs/2609.33910); [2611.11571](https://arxiv.org/abs/2611.11571)
- Multi-agent failures from inter-agent misalignment and weak verification are partly semantic and not removable by enforcement alone. — [MAST](https://arxiv.org/abs/2503.13657)

### Inferences
- Recommended Kedge guarantee boundary (derived from the above): Kedge should promise (1) control-flow integrity against untrusted data, (2) label-based data-flow policy enforcement at every effect, (3) least-privilege, task-scoped, expiring capabilities with monotonic confinement, (4) effect-bound, runtime-rendered, single-use, rate-limited approvals with verifiable audit records, (5) hard budget and loop bounds with transactional reservation across sub-agents, and (6) strict replay of recorded non-deterministic boundaries plus cut-point replay. It should explicitly NOT promise prompt-injection immunity of the model, task success, consistency, or reversibility of external effects; it should instead measure them (pass^k, the four reliability dimensions, AgentDojo/MSB utility-under-attack).
- The strongest novelty claim available to Kedge: no verified paper offers all of IFC/capabilities, budgets, approvals and replay unified in one embeddable language with a single step identity/provenance log; research systems implement one or two pieces each (CaMeL/FIDES: IFC; Progent: privilege; Pollard/Chronicle: replay+budgets; ASU: approvals; Jac: language ergonomics without security claims).
- The main design risk documented by the literature is utility loss from strict policies (false denials) and policy-authoring burden; Progent's LLM-drafted, SMT-checked policies and RTBAS's escalate-only-when-needed approach are the best-evidenced mitigations.

### Gaps
- No verified study compares a full language-level approach against framework-level defenses on the same benchmarks; Kedge would need to produce this evidence.
- Citation counts and some venues (AgentDojo, MAST, tau-bench, AI Agents That Matter, TALE) were not verified from arXiv pages; they are flagged inline.
- arXiv export API was blocked (HTTP 403), so searches used arxiv.org title search only; abstract-keyword-only papers may have been missed.
