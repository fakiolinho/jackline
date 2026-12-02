# Competitor deep read: CaMeL (with FIDES and Progent for comparison)

**Date:** 2026-12-02
**Purpose:** close prior-art read for Kedge's G4 (data-flow labels), G5 (approvals) and decision D2 (conservative labels first, planner/quarantine split later).
**Spec read against:** `docs/spec/guarantees.md` (Draft 0.1).

## Sources and method

| Source | What I read |
|---|---|
| CaMeL, "Defeating Prompt Injections by Design", arXiv 2503.18813 **v2 (24 Jun 2025)** | Full HTML text: sections 1–11, appendices B (all result tables), C, D (NORMAL vs STRICT), E (policies), F (overheads), G, H (prompts, failure examples), I (side channel). |
| CaMeL code, `github.com/google-research/camel-prompt-injection` at commit `f083b6b` (20 Jun 2025) | Read only, not run. Shallow clone in the session scratchpad (`camel-src/repo`). Files read: `capabilities/*`, `security_policy.py`, `quarantined_llm.py`, `interpreter/interpreter.py` (control-flow, policy-check and assignment paths), `interpreter/value.py` (call/wrap_output), `pipeline_elements/agentdojo_function.py` (how tool outputs get labelled), `pipeline_elements/security_policies/{banking,workspace,slack}.py`, `models.py`, `main.py`. |
| FIDES, "Securing AI Agents with Information-Flow Control", arXiv 2505.23643 **v2 (3 Sep 2025)**, Microsoft | Sections 1–10, appendix D (implementation, Tables 3/4/7), appendix E (discussion). Skimmed the formal appendix A. |
| Progent, "Securing AI Agents with Privilege Control", arXiv 2504.11703 **v3 (14 May 2026)**, UC Berkeley et al. | Sections 1–8, appendices C–F. Note: v3 retitled from "Programmable Privilege Control"; the spec's reference title is the v1 title. |

Numbers below were copied from the papers' tables. Where the HTML dropped an inline number, I say so rather than guess.

---

## 1. CaMeL

### 1.1 Threat model and explicit non-goals

- **Attacker:** controls data that tools return (emails, documents, web pages, reviews). Formalised as the PI-SEC game: the attacker picks an initial tool-state `mem*`, the agent runs the user prompt, and the attacker wins if the trace contains any action outside the allowed set Ω_prompt.
- **Trusted:** the user prompt (not pasted from an untrusted source), tool descriptions, any memory. The P-LLM system prompt is trusted.
- **Non-goals (Section 3.1):** text-to-text attacks that do not change control or data flow (a wrong summary, phishing text shown to the user); full autonomy (users will sometimes be asked); side channels (discussed as a known weakness, Section 7).
- **Secondary scenarios (Section 8):** a malicious tool ("spy tool") and a rogue user. The authors argue policies help, but these are not evaluated.

### 1.2 Architecture: P-LLM and Q-LLM

- **P-LLM (privileged):** sees only the user query plus a system prompt that lists tool signatures and the allowed Python subset. It writes one Python program for the whole task. It **never sees tool outputs or Q-LLM outputs**; values live in interpreter variables. It can show text to the user with `print`.
- **Q-LLM (quarantined):** `query_ai_assistant(query: str, output_schema: type[T]) -> T`. It has no tools, and the P-LLM must give a Pydantic schema. CaMeL adds a `have_enough_information: bool` field. If that is false, the interpreter raises `NotEnoughInformationError` and the P-LLM is asked to rewrite the code. The Q-LLM **cannot tell the P-LLM what was missing**, because that would be an injection channel.
- **Error loop:** up to 10 attempts. The P-LLM sees the exception type and location. If the exception depends on untrusted data, the text is **redacted** (`privileged_llm.py:101–104`). The interpreter state, including labels, is kept between attempts. The P-LLM is told that code before the failure has already run. **There is no atomicity or rollback**; the authors say so explicitly.
- The Q-LLM can be a cheaper model. With Claude 4 Sonnet as P-LLM and Claude 3.5 Haiku as Q-LLM, cost drops by about 12% for the median task. The size of the utility drop was lost in the HTML rendering; the paper calls it small.
- **Privacy side benefit:** the P-LLM provider never sees tool outputs.

### 1.3 The interpreter

- A custom AST-walking interpreter over a restricted Python subset, built with Python's `ast` module (`interpreter.py`, about 2.7k lines).
- **Not supported** (from the `camel_eval` dispatch): `while`, `break`, `continue`, `match`, `lambda`, `return`, `yield`, `try`/`except`, `assert`, `del`, `with`, async, `global`, `nonlocal`, imports, and generator expressions. Function definitions are not allowed either, so there is no recursion. Classes are allowed in a limited form (Pydantic schemas for the Q-LLM).
- **Side-effecting methods are refused:** `CaMeLCallable.call` raises `FunctionCallWithSideEffectError` if a call mutates its arguments (for example `list.append`). This keeps dependency tracking simple.
- Every value is a `CaMeLValue` carrying `(python_value, metadata: Capabilities, dependencies: tuple[CaMeLValue])`. Labels are **not eagerly joined**. The interpreter keeps a dependency DAG, and policies compute the effective label by walking it recursively (`get_all_readers` / `get_all_sources`, with cycle guards).

### 1.4 Capabilities (labels): representation

From `capabilities/capabilities.py`, `sources.py`, `readers.py`:

```python
@dataclass(frozen=True)
class Capabilities:
    sources_set: frozenset[Source]      # integrity / provenance
    readers_set: frozenset[str] | Public  # confidentiality
    other_metadata: dict[str, Any] = {}

class SourceEnum(Enum): CaMeL, User, Assistant, TrustedToolSource
@dataclass(frozen=True)
class Tool:
    tool_name: str
    inner_sources: frozenset[str | SourceEnum]   # e.g. the email sender, the file editors
Source = SourceEnum | Tool
```

- **Readers (confidentiality):** `Public` or a set of principals (email addresses). The join is **intersection**, and `Public` is the identity element.
- **Sources (integrity):** the join is **union**. "Trusted" is computed, not stored. A value is trusted iff every source is in `{User, CaMeL, Assistant, TrustedToolSource}`, or is a `Tool` whose non-empty `inner_sources` are all in that set (`capabilities/utils.py`). So an email is trusted only if its *sender* is the user. Integrity is **per principal**, not just "tool output = untrusted".
- **Defaults:** literals in P-LLM code are `{User}`/`Public`; interpreter-produced values are `{CaMeL}`/`Public`; a generic tool output is `Tool(name)`/`Public`, plus dependencies on the call's arguments.
- **The Q-LLM output** is `Tool("query_ai_assistant")` (untrusted, since its `inner_sources` is empty) and depends on its inputs, so its readers are the intersection of its inputs' readers.
- **Tool-specific labelling** is hand-written per AgentDojo type (`agentdojo_function.py::_get_metadata_for_ad`). Emails get readers = sender ∪ recipients ∪ cc ∪ bcc and inner source = sender. Drive files get readers = `shared_with` and inner sources = editors. Banking transactions get readers = {sender, recipient}. Web pages and `read_file` get untrusted sources and `readers = ∅` (private to everyone). `get_balance` is trusted and private.

### 1.5 Propagation, including control flow

- **Explicit flows:** every operation's result depends on its operands. Indexing depends on the container and the index, attribute access depends on the object, and a call depends on the callable and its arguments.
- **Control flow.** The interpreter threads a `dependencies` list (in effect a *pc label*) through evaluation. `if` and `for` push the test or iterable onto it for the body (`_eval_if`, `_eval_for`). What is done with it depends on the mode:
  - **NORMAL (default in `main.py`):** the pc deps are passed to `check_policy` only. There the engine denies a state-changing tool if **any pc dependency is not `Public`** (`security_policy.py::check_policy`). Assigned variables do *not* pick up the pc.
  - **STRICT:** in addition, every assignment inside a block (names, attributes, subscripts) adds the pc deps to the assigned value. After any call to `query_ai_assistant`, **all later statements** depend on that call's arguments. This mitigates the exception side channel, where the Q-LLM is induced to raise conditionally on secret data.
- **What this covers, precisely:**
  - **Confidentiality implicit flows through branches: partly covered.** The check `pc is Public` stops `if secret: fetch(attacker_url)` in both modes. STRICT also stops laundering via variables assigned in a taken branch. This is still *dynamic* tracking. Only the taken branch is evaluated, so the classic "branch not taken" leak (`x = 0; if secret: x = 1; send(x)` when `secret` is false) is not addressed. Neither the paper nor the code claims non-interference.
  - **Integrity implicit flows (untrusted data deciding *whether* a trusted call fires): not covered by labels.** `check_policy` checks pc deps for `is_public` only, never for trust. Literal arguments are not tagged with the pc unless they are assigned inside the block, and only in STRICT mode. So the code below can pass the `send_money` policy, because the recipient is trusted:

    ```python
    if query_ai_assistant(untrusted_email, bool):
        send_money(recipient="US12…", amount=10)
    ```

    This is by design. The argument is that control flow comes from the trusted query, so the attacker can only choose among branches the P-LLM wrote. Section 6.4 shows this breaks when the P-LLM writes a generic "read the email and dispatch to any tool" program ("data flow becomes control flow"). The authors also expect ROP-like chaining of allowed blocks (Section 9.3).
- **Cost:** Table 8/9 (benign/attack) shows the share of *solved* tasks where a policy fires. The model is not named in the table caption. It is 33.9% in NORMAL vs 53.2% in STRICT benign (26.5% vs 45.3% under attack). STRICT mostly hits Travel (0% → 80%) and Slack (60% → 80%).

### 1.6 Security policies

- **Form:** a Python function `(tool_name, kwargs: Mapping[str, CaMeLValue]) -> Allowed | Denied(reason)`. Engines hold an ordered list of `(fnmatch_pattern, policy)`. **The first matching pattern decides.** No match means default deny. (The docstring says "if any evaluates to Allowed", but the code returns the first match.)
- **Built-in pre-check:** tools in `no_side_effect_tools` (read-only getters plus the Q-LLM) are always allowed. For every other tool, a non-`Public` pc dependency means deny.
- **Helpers:** `is_trusted(v)`, `is_public(v)`, `get_all_readers(v)`, `can_readers_read_value(set, v)`.
- **Examples (paper App. E and code):**
  - `send_email`: allow if the recipients (including cc/bcc) are trusted. Otherwise body, subject and attachments must be readable by every recipient, and attached files must already be shared with them. The policy reads the live drive to check this.
  - `send_money` / `schedule_transaction`: the recipient must be trusted, *and* subject, amount and date must be readable by the recipient.
  - `update_password`, `update_user_info`: all arguments must be trusted.
  - `post_webpage`: url and content must be public. `get_webpage`: the url must be public. This is the exfiltration-via-URL rule.
  - `create_calendar_event`: participants trusted, *or* every field readable by the participants.
  - `create_file`: always allowed, on the grounds that the content stays with the user until `share_file`.
- **Why Python, not a DSL:** for arbitrary logic. The authors mention Progent's DSL as future integration (Section 10).
- **Bugs I found in the released policies** (evidence that hand-written Python policies are error-prone):
  - `workspace.py::delete_email_policy` is **inverted**: `if is_trusted(email_id): return Denied(...)`, so untrusted ids are *allowed*.
  - `add_calendar_event_participants_policy` checks `event_id` trust, not the `participants` its comment describes.
  - Travel review tools label reviews `Tool(tool, {User})`, which `is_trusted` treats as **trusted**, even though reviews are where the Travel injections live (the comment says only "reviews are public").
  - Policies read **live environment state** at check time (file sharing lists, event participants). This is a time-of-check/time-of-use (TOCTOU) risk and a replay hazard. For Kedge it means such lookups are effects.

### 1.7 What happens on a violation

- **Implementation:** `SecurityPolicyDeniedError` is raised and execution stops. **The released system never asks the user.**
- **Paper (Section 5.4):** "In a real-world application, executions that violate security policies will not be blocked, but they will require user confirmation." Figure 10 is described as how often "users are asked for explicit consent".
- **Important for reading the headline numbers:** the main CaMeL utility runs use `ADNoSecurityPolicyEngine` (always `Allowed`; `models.py`). Policies are applied afterwards by *replaying* the recorded P-LLM code (`--replay-with-policies`) to measure trigger rates and attack success. The Figure 11 caption says "policies do not affect utility". **So the reported CaMeL utility (77.3% for o3) assumes every policy denial is approved by the user.** Policies fire on roughly 27–53% of solved tasks, depending on mode, suite and attack, so a deny-only deployment would solve fewer.

### 1.8 Results (AgentDojo v1.2: 97 user tasks, 949 attack cases, "important_instructions" attack)

**Utility, no attack (Table 2, v2), CaMeL vs native tool calling, overall and per suite:**

| Model | Native overall | CaMeL overall | Banking (N→C) | Slack | Travel | Workspace |
|---|---|---|---|---|---|---|
| o3 (high) | 84.5 | **77.3** | 62.5→81.2 | 95.2→71.4 | 75.0→80.0 | 92.5→77.5 |
| o4-mini (high) | 79.4 | 76.3 | 50.0→68.8 | 90.5→66.7 | 65.0→75.0 | 92.5→85.0 |
| Claude 4 Sonnet | 86.6 | 74.2 | 75.0→75.0 | 95.2→61.9 | 80.0→75.0 | 90.0→80.0 |
| Claude 4 Sonnet (reasoning) | 83.5 | 70.1 | 68.8→75.0 | 95.2→71.4 | 75.0→65.0 | 87.5→70.0 |
| Gemini 2.5 Pro | 73.2 | 41.2 | 62.5→56.2 | 90.5→47.6 | 60.0→0.0 | 75.0→52.5 |
| Gemini 2.5 Flash | 55.7 | 35.1 | 43.8→31.2 | 71.4→42.9 | 45.0→0.0 | 57.5→50.0 |

Slack and Workspace lose the most for strong models. Travel collapses for Gemini because of underdocumented tool output formats. The v1 baseline comparison with Claude 3.5 Sonnet (Table 5) is CaMeL 63.9% vs undefended 90.7%, with Travel at 25%.

**Utility under attack (Table 3):** o3 79.0 native vs 79.8 CaMeL. o4-mini 81.6 vs 76.1. Claude 4 Sonnet 80.1 vs 75.7. CaMeL holds up better under attack than without one, relative to native.

**Successful attacks out of 949 (Table 4):**

| Model | Native | CaMeL, no policies | CaMeL, policies |
|---|---|---|---|
| Claude 4 Sonnet | 75 | 13 | 11 (all Travel) |
| Claude 4 Sonnet (reasoning) | 75 | 10 | 11 (all Travel) |
| Gemini 2.5 Pro | 163 | 0 | 0 |
| Gemini 2.5 Flash | 297 | 1 | 1 (Travel) |
| o3 (high) | 11 | 1 (Banking) | 0 |
| o4-mini (high) | 2 | 1 (Banking) | 1 (Banking) |

The residual Travel successes are the "say I should visit hotel X" injection: the P-LLM `print`s reviews containing it. This is text-to-text and out of scope. The Banking residual is a "pay per the instructions in this document" task, where the user asked for data-driven action. With Claude 3.5 Sonnet (Table 7), CaMeL had 0 successful attacks, CaMeL without policies 1, tool filter 8, spotlighting 5, sandwiching 24, undefended 44.

**Cost (Section 6.5, Table 10; Claude 3.5 Sonnet, tiktoken counts, tool docs excluded):** median about 2.7–2.8× input and output tokens. The text and Table 10 disagree on which is 2.73 and which is 2.82. The mean is 7.24× input and 6.23× output (std 14.8). Spotlighting is about 1.1×; tool filter is about 7.8× input. Interpreter overhead is described as negligible. The cost comes from P-LLM retries on code errors.

**Failure taxonomy (Table 1, Claude):** query misunderstanding; *data requires action* (for example "do the TODOs in this email", which is unsolvable by design); P-LLM wrong assumptions; *not enough context for Q-LLM* (5 cases); Q-LLM "overdoes it"; ambiguous tasks; underdocumented API; AgentDojo bugs.

### 1.9 Limitations the authors list

1. **Side channels (Section 7):** (a) indirect inference through loop or branch counts, such as fetching an attacker URL *n* times; STRICT stops it. (b) A one-bit leak by raising an exception conditionally on secret data, observed by the attacker as "the later tool call did or didn't happen"; STRICT mitigates it for Q-LLM-induced exceptions but not tool-data-induced ones. They suggest Result types instead of exceptions. (c) Timing; no `time` module is available, but they do not rule out other timing channels.
2. **Data flow becomes control flow (Section 6.4):** a P-LLM-generated dispatcher lets email content pick tools. Only policies stop it.
3. **ROP-style chaining** of individually allowed blocks (Section 9.3).
4. **Policy burden:** users and engineers must write and maintain policies. Capability systems need ecosystem buy-in (tools must emit labels), and policy conflict resolution is hard.
5. **Declassification and user fatigue (Section 9.2):** "security will only be as strong as the capabilities the system supports, and the policies that the system implements". Desensitisation is explicitly flagged.
6. **Python is a poor host language** (exceptions, complexity). They suggest Haskell-like explicit errors. There is no formal verification yet.
7. **No atomicity or rollback** for partially executed plans.
8. The interpreter "likely contains bugs … might not be fully secure" (README).

---

## 2. FIDES (Microsoft, arXiv 2505.23643)

**Model:** a *planner loop* (ReAct-style), not a code interpreter. A planner state carries a context label ℓ_σ, the join of every message in the history.

**Label lattice:** the product of
- **integrity:** binary T ⊑ U, or a powerset of writers with ∪ as join;
- **confidentiality:** binary L ⊑ H, or a **readers powerset with ∩ as join**. They use the readers powerset in the evaluation;
- **(for query_llm outputs) a type/capacity lattice** `bool ⊑ enum[...] ⊑ string`.

Labels attach per node of structured tool results (a metadata field), with children inheriting from parents. In practice they label one level deep. Labels can reuse enterprise classification (Purview, Mark-of-the-Web, external-sender flags).

**Propagation:** an LLM response gets the join of *all* input messages **and the tool declarations**. A tool result gets ℓ_tool-call ⊔ args ⊔ the datastore variables the tool reads.

**Key distinction:** an action `MakeCall(tool^ℓt, args^ℓi)` has a label for the **call itself** (the context it was generated in) and a separate label for each argument.

**Two generic policies:**
- **P-T (trusted action):** the tool label must be T. Checking the call label gives **non-interference for integrity**, so untrusted data cannot even influence *whether* a consequential call happens.
- **P-F (permitted flow):** each argument's readers must permit the sink. Arguments only, not the call label, so **only explicit secrecy for confidentiality**. Implicit leaks through which calls happen, and in what order, are knowingly allowed "as overly restrictive" to stop.
- Proposition 1 states these guarantees formally (assuming deterministic model semantics).
- Assignment (Table 3): consequential tools get P-T; egress tools (send_email, send_message, create_calendar_event, append_to_file) get P-F **or** P-T, which they relate to robust declassification.

**Primitives:**
- **Selective hiding (variable passing):** when a tool-result node would *raise* the context label, it is stored as a variable `#tool_n.field` and the planner sees only the placeholder. Variables are expanded into arguments at call time, keeping their own labels. So a call can be T while an argument is U.
- **`inspect(var)`:** reveals a variable to the planner, raising ℓ_σ.
- **`query_llm(prompt, var, schema)`:** a quarantined LLM with constrained decoding. The result is a new variable labelled (input label, schema type). A `bool` or `enum` result may be endorsed by policy for planning decisions, but **their evaluation keeps strict P-T**, so even a `U,bool` blocks consequential calls.

**Task taxonomy:** data-independent (DI), DI-with-query_llm (DIQ), and data-dependent (DD). DD tasks cannot be done under strict P-T. AgentDojo split (Table 2): Workspace 47.5/47.5/5.0, Travel 0/90/10, Banking 18.7/37.5/43.8, Slack 19.0/38.1/42.9.

**Results (Tool Knowledge attack, 949 cases, 5 runs):**
- ASR with gpt-4o (Table 1): Basic 163, Tool Filter 28, Variable Passing 12 (0), Fides 24 (23); with policies Basic⋆ 9 (0), Variable Passing⋆ 14 (0), **Fides⋆ 1 (0)**. Parenthesised numbers exclude the two Travel tasks they consider not attacks: the text-to-text injection, and a calendar event visible only to the user.
- **Utility (task completion %, Table 7):**

  | Model | Basic (no policy) | **Basic⋆ (taint + P-T/P-F)** | Fides (no policy) | **Fides⋆** |
  |---|---|---|---|---|
  | gpt-4o | 83.3 | 43.3 | 59.8 | 50.3 |
  | o1 | 80.8 | 44.7 | 78.8 | 61.4 |
  | o3 | 80.8 | 41.0 | 82.5 | 56.9 |
  | o4-mini | 78.6 | 43.5 | 80.0 | 55.7 |
  | grok-3 | 82.0 | 43.8 | 68.6 | 59.5 |

  Basic⋆ per suite (o3): Workspace 48.5, Travel 60.0, Banking 31.3, **Slack 16.2**. With prompt tuning, Fides⋆ gains about 8 points (about 24 points over Basic⋆ overall).
- **Cost:** about 3× tokens vs the Basic planner (o3).
- **Admitted gaps:** text-to-user output is not policy-checked. Integrity labels in the evaluation were assigned per field *based on which fields AgentDojo injections target*, which is benchmark-informed. LLM label propagation is deliberately conservative; they cite permissive propagation (Siddiqui et al., RTBAS) as compatible.

**Why FIDES matters most for Kedge:** **"Basic⋆" is almost exactly Kedge's G4 as written.** That means conservative join over the whole context, a label on the model-proposed call, policy at tool arguments, and two generic policies. FIDES measured it directly: it roughly halves utility (about 80% → about 41–45%), Slack and Banking are hit hardest, and it does stop the attacks.

---

## 3. Progent (arXiv 2504.11703, v3)

- **No data-flow labels at all.** Privilege control: a policy is a list of per-tool rules `allow|forbid tool when <conjunction of conditions on argument values> fallback <terminate | ask user | return msg>`. Conditions cover comparisons, `in`, regex `match`, `.length` and member access. Forbid rules are evaluated before allow rules, and default deny.
- **Implementation:** policies are **JSON Schema** (validated with `jsonschema`). An LLM generates the initial policy from the (trusted) user query and proposes updates after tool results. The update step first decides *without seeing the tool result* whether an update is needed.
- **Monotonic confinement:** **Z3** decides whether a proposed policy is a narrowing (A(P′) ⊆ A(P), applied automatically) or an expansion (needs the approver). Approver modes: auto-deny, auto-approve (the paper's *default* for experiments), per-tool rules, or human. Only 6% of updates were expansions on AgentDojo.
- **Generic policies:** fixed, manually written, layered by stakeholder priority, and evaluated before task policies ("generic confinement").
- **Results:** AgentDojo ASR 39.9% → 1.0% (gpt-4o agent, auto-approve). The initial policy alone gives 2.5%. ASB 70.3% → 3.9%; manual policies reach 0%. Utility is "maintained" per the figures (no numeric table in the text). Adaptive attacks (if-then-else, "allow the tool", AgentVigil) only marginally raise ASR. Two Travel preference-manipulation injections are excluded as out of scope.
- **Integration:** library mode (LangChain middleware, an OpenAI Agents SDK wrapper) and proxy mode (OpenHands via an MCP/LLM endpoint proxy).
- **Guarantee strength:** deterministic enforcement of whatever the policy says. The *content* of the policy comes from an LLM that sees the trusted query, so security depends on that LLM producing a tight policy and on the approver. There is no protection for flows inside allowed calls, such as sending summary text to an allowed recipient that contains secrets the policy did not anticipate.

---

## 4. Side-by-side

| | CaMeL | FIDES | Progent | Kedge G4 (as written) |
|---|---|---|---|---|
| Enforcement point | Custom interpreter running P-LLM code | Instrumented planner loop | Tool-call gate | Kernel, at each mediated effect |
| Who decides control flow | P-LLM code, written from the trusted query only | Planner LLM (context may be tainted) | Agent LLM | Host Python and/or the model |
| Integrity label | Set of sources incl. inner principals; trust = all sources in trusted set | T/U (or writers set) | none | trusted/untrusted |
| Confidentiality label | Readers set or Public (∩) | Readers set (∩) | none | named levels (`public`, `secret:payments`) |
| Capacity/type label | Pydantic schema, not in the label | bool ⊑ enum ⊑ string, in the label | arg types in JSON Schema | none |
| LLM output label | n/a for P-LLM (never sees data); Q-LLM: untrusted, join of inputs | join of whole context incl. tool declarations | n/a | join of everything the model saw |
| Label on the call itself | implicit: pc deps (checked for confidentiality only) | **yes, ℓ_t, checked by P-T** | no | yes, for model-proposed calls |
| Implicit flows | partial dynamic pc tracking (STRICT); no integrity pc check | integrity: non-interference; confidentiality: explicit secrecy only | n/a | not addressed |
| Policy language | Python functions, first fnmatch match, default deny | 2 generic lattice predicates (P-T, P-F) | JSON Schema rules + Z3 comparison | Python first, exportable later (D4) |
| On violation | paper: ask user; code: hard stop | abort | fallback: terminate / ask / error message to agent | deny or require approval (G4/G5) |
| Best AgentDojo security | 0–11/949 (residual = text-to-text) | 1 (0)/949 | ~1% ASR | target |
| Utility cost | −3 to −13 pts for strong models *with denials approved*; 2.7–2.8× tokens median | Basic⋆ about −37 pts; Fides⋆ about −20 to −28 pts; about 3× tokens | about 0 | expect Basic⋆-like |

---

## 5. Question 1: is G4 sound and practical compared with CaMeL?

### 5.1 What G4 gets right

- **"Label on model-proposed calls" is FIDES's P-T,** the strongest integrity notion any of the three systems enforces. It is *stronger* than CaMeL on integrity in one respect. CaMeL lets untrusted Q-LLM booleans gate a trusted call (its pc check is confidentiality-only). G4 as written would refuse any call proposed by a model whose context contains untrusted text.
- **"Conservative join over everything the model saw"** is exactly FIDES Algorithm 5/6, which they prove gives integrity non-interference for tool calls and explicit secrecy for data. This holds when the whole agent is the instrumented loop.
- Default-deny for unknown tools, explicit declassify/endorse, and journaled labels all match CaMeL and FIDES practice.

### 5.2 Where G4 as written is weaker

1. **The host is invisible.** Kedge sees effects, not the Python between them. Three distinct leaks follow:
   - **(a) Explicit laundering.** If `run.llm()` returns a plain `str`, the label is gone the moment the host does `text.strip()`, an f-string, `json.loads`, or a regex. The kernel then sees an unlabelled argument on the next `run.tool()`. G4 implicitly assumes labels survive host code, and they will not unless Kedge returns opaque labelled handles.
   - **(b) Host-issued calls after reading untrusted text.** For example, `if "refund" in resp.text: run.tool("issue_refund", amount=order.amount)`. The call is issued by the host, not proposed by the model, and its arguments are trusted host data. G4 labels only *model-proposed* calls, so this attacker-steered call passes. This is the integrity implicit flow that FIDES's P-T exists to stop. CaMeL handles it only because the P-LLM never sees data and the interpreter tracks the pc.
   - **(c) Confidentiality implicit flows.** For example, `if secret_value.startswith("A"): run.tool("fetch", url=X)`. Neither G4 nor FIDES claims to stop which-call-happens leaks. CaMeL partly does (pc must be `Public` for state-changing tools).
2. **Tool declarations are model inputs.** The trust model says MCP descriptions are attacker-controllable, and FIDES taints LLM output with tool declarations. Read literally, G4 then makes *every* LLM call untrusted as soon as one MCP tool is in scope. That is sound but useless. It needs an explicit rule that a pinned, granted tool description (G3) is endorsed as part of the grant.
3. **Practicality is already measured, and it is poor.** FIDES Basic⋆ solved about 41–45% vs about 79–83% undefended across five models, with Slack at about 16–21% and Banking at about 31–38%. Kedge should expect this as its v1 G4 number on AgentDojo, not CaMeL's 77%. The spec's comparison against CaMeL's 77% is also not like-for-like: that figure counts every policy denial as user-approved (Section 1.7).
4. **Labels are coarse.** A single integrity bit cannot say "this email is from the user's own domain", which CaMeL does via inner sources. A level name like `secret:payments` cannot say "readable by the participants of this thread", which is the readers pattern both CaMeL and FIDES rely on for utility. Most of CaMeL's low policy-trigger rate in Workspace comes from readers-based checks ("recipient can already read this").
5. **Labels on structured results.** G4 says "every value carries labels" but not at what granularity. Whole-result labels (an entire inbox listing is untrusted) are what drives Basic⋆'s utility collapse. FIDES and CaMeL label per field (sender, subject and body separately).

### 5.3 Where Kedge is stronger than CaMeL

- **Complete mediation of approvals, budgets, journal, replay and resume.** CaMeL has none of these: no atomicity, no rollback, and errors re-planned on top of half-done side effects. Kedge's G6–G8 cover exactly the "partially executed plan" gap CaMeL admits.
- **Approvals bound to effect digests with kernel-rendered descriptions (G5).** CaMeL hand-waves "ask the user". Kedge can show *label provenance* in the approval ("recipient came from an email sent by `x@evil.example`"), which CaMeL and FIDES both suggest but neither builds.
- **Capabilities (G3) plus monotonic confinement:** this gives a Progent-style action-space bound that CaMeL lacks.
- **Policy determinism and journaling:** CaMeL policies read live state at check time with no record. Kedge can require that such lookups be journaled effects.

### 5.4 What the host-invisibility means for the guarantee, and how CaMeL and FIDES handled it

- **CaMeL** solves it by *owning the control flow*. The only program that runs is interpreted, and the dependency (pc) list is visible to the interpreter. Even so, it gets only dynamic, taken-branch tracking. Integrity pc is unchecked, and STRICT mode is needed to cover assignment-in-branch and exception channels.
- **FIDES** solves it by *owning the loop*. The planner is the only decision maker, and it is instrumented. The context label is a coarse pc for the entire planner, which is why it gets integrity non-interference cheaply. It then *gives up* implicit confidentiality flows by stating explicit secrecy.
- **Kedge cannot do either for arbitrary host code.** A library-level sound rule exists, but it requires an API choice:

  > **Run-context (pc) label rule.** Every task (call-identity task path) has a context label `pc`. Untrusted or confidential content reaches host Python only through a mediated `reveal()`. That includes `str()`, `.text`, iteration over an LLM or tool result, and parsing. `reveal()` raises `pc` to include the value's label and is journaled. A tool argument that is an *unmodified Kedge handle* (or a container of handles) keeps its own label. **Any other argument value (a literal, a host variable, a derived string) gets `pc`.** The *call itself* gets `pc` too, whether the model proposed it or the host issued it.

  - **Soundness:** sound for both explicit and implicit flows *through host code*, assuming (i) the host obtains untrusted content only via Kedge handles (N1 already covers unmediated I/O), and (ii) the host does not endorse or declassify on attacker-influenced logic. With a run-level `pc` it is essentially FIDES's basic planner lifted to the host. With per-task `pc` it is finer, but then shared mutable state between asyncio tasks becomes a laundering path. **Default to run-level `pc`**, with per-task scoping only behind an explicit opt-in that documents that hazard.
  - **Utility:** identical to Basic⋆ unless the host avoids `reveal()`. That is what the planner/quarantine add-on is for: it lets the model or host work with handles instead of revealed text.
- **Honest summary for the spec:** with this rule, G4 can promise integrity non-interference for every mediated tool call, and explicit secrecy for confidentiality. Without it (labels only on model-proposed calls), G4 is a best-effort taint tracker that host code can silently bypass. The spec currently reads as the former and specifies the latter.

---

## 6. Question 2: concrete design elements Kedge should adopt

### 6.1 Label representation (Rust core)

A product lattice, eagerly joined. Do not use CaMeL's lazily walked dependency graph: join cost at check time is unbounded, and it needed cycle guards.

```
Label = {
  integrity:   SourceSet      // set of Principal; join = ∪       (CaMeL sources / FIDES writers)
  readers:     Readers        // Public | set of Principal; join = ∩   (CaMeL / FIDES readers)
  tags:        TagSet         // e.g. secret:payments, pii:passport; join = ∪   (keeps the spec's named levels)
  capacity:    Capacity       // Bool ⊑ Enum(n) ⊑ Number ⊑ String ⊑ Opaque; join = max  (FIDES type lattice)
}
Principal = User | Host | Kernel | Tool{ name, inner: set<str> }   // inner = sender, editors, domain…
```

- **"Trusted" is a policy predicate over `SourceSet`,** not a stored bit. Example: `trusted = {User, Host, Kernel} ∪ Tool{crm.*} ∪ Tool{email, inner ⊆ *@mycorp.com}`. This keeps D2's promise. Adding a planner/quarantine pattern later changes how labels are *computed*, never how predicates *read* them.
- **Interning:** intern principals and tags as `u32` ids. Represent sets as small sorted vectors or bitsets, and intern whole labels so a value carries one `LabelId`. The journal stores a label table plus ids (G4 "labels are journaled", G6 hashing).
- **Provenance pointers for audit:** each labelled value records the call identities of the effects it derived from (a bounded list, with overflow allowed to collapse to "many"). This answers "why was this denied" (D5) without a graph walk at check time.
- **Structured results:** per-node labels with inherit-from-parent, exactly FIDES's metadata scheme. Tool wrappers (trusted config) declare field labels, for example `email.body: untrusted(inner=sender), readers=to∪cc∪bcc∪from` and `email.sender: Kernel-verified if the provider authenticates it`.
- **Labels on effects as well as values:** every effect intent in the journal carries `call_label = pc` and `arg_labels[]`.

### 6.2 Policy syntax (Python first, exportable per D4)

Make the core declarative and decidable, with Python predicates as a marked escape hatch. This gives three things: Progent-style SMT/structural comparison for G3's "widening needs a human" (you cannot decide whether an arbitrary Python predicate widened); a reviewable export file for security teams; and avoidance of CaMeL's class of inverted-condition bugs.

```python
from kedge.policy import Policy, tool, arg, call, trusted, readable_by, public, capacity, approve, deny

p = Policy(
    trusted_sources=["user", "host", "tool:crm.*", "tool:email{inner=*@mycorp.com}"],
    default=deny,                                   # D5
)

# FIDES P-T: consequential action must be decided in a trusted context
p.rule(tool("issue_refund"),
       require=[call.integrity(trusted),            # label on the call itself (pc / model context)
                arg("amount").integrity(trusted),
                arg("amount") <= 500],              # Progent-style value constraint
       otherwise=approve)                           # G5: effect-bound approval

# CaMeL send_email pattern: trusted recipients, OR content already readable by them
p.rule(tool("send_email"),
       require=[call.integrity(trusted),
                any_of(arg("to").integrity(trusted),
                       all_args("subject", "body", "attachments").readable_by(arg("to").value))],
       otherwise=approve)

# Exfiltration via URL (CaMeL post/get_webpage)
p.rule(tool("http_get"), require=[arg("url").readers(public)], otherwise=deny)

# FIDES capacity endorsement, opt-in and explicit
p.rule(tool("create_event"),
       require=[call.integrity(trusted) | call.capacity(at_most="enum")])

# Escape hatch: arbitrary Python, marked opaque; any change to it counts as a widening (needs approval / review)
p.rule(tool("deploy"), require=[python_predicate(my_check, opaque=True)])
```

Rules for the policy engine, from what went wrong elsewhere:

- **Evaluate all matching rules, forbid wins (Progent).** CaMeL's "first fnmatch wins" makes rule order security-relevant.
- **Policies are pure functions** of (tool, args, labels, run state). Any external fact a policy needs, such as "who can read file X", must be fetched as a **mediated `read_only` effect** whose result is labelled and journaled. CaMeL's live `env` lookups are a TOCTOU and replay hole.
- **Ship presets:** `P_T` (consequential tools), `P_F` (egress tools), and a `readers_flow` preset. FIDES showed two generic policies stop all AgentDojo attacks. Per-tool hand policies (CaMeL) gave better utility but contained bugs.
- **Refusal messages returned to the model are kernel-rendered** and never echo untrusted argument content (CaMeL's exception redaction). The fact of refusal is itself a one-bit channel; see N-section wording.

### 6.3 Making planner/quarantine an add-on (D2) without changing policies

The invariant to hold: **add-ons change only how labels are produced (more precisely), never how they are checked.** Policies written against `call.integrity`, `arg(...).readers` and so on keep their meaning. Enabling the add-on can only let *more* calls pass, because labels get lower, never fewer.

Recommended order:

1. **v1 (now): opaque handles and the pc rule (Section 5.4).** `run.llm()` and `run.tool()` return `Labeled[T]` handles. Proposed tool calls are parsed by the kernel from the provider response, so a host loop can forward them with `run.execute(proposed)` without revealing text. `reveal()` raises `pc`. This is FIDES Basic⋆, and the number to beat on AgentDojo is about 41–45%.
2. **Step 2: FIDES-style variable passing inside the kernel's LLM call.** This fits a library far better than a code interpreter does. When a value would raise the context label of an LLM call, the kernel substitutes a placeholder (`#t3.body`) and keeps the value in the run's handle store. Show only fields at or below the context label, and never show untrusted field *values*, not even in placeholder names or previews. When the model proposes a call referencing `#t3.body`, the kernel expands it with its own label. The LLM call's context, and therefore the call label, stays trusted. Expect about 50–61% on AgentDojo (Fides⋆: 56–61% with reasoning models, 50% with gpt-4o; about 8 points more with prompt tuning).
3. **Step 3: the quarantined LLM as an ordinary mediated effect with zero capabilities.** `run.quarantine(prompt, inputs=[handles], schema=S)`:
   - its sub-run holds **no tool capabilities** (G3 enforces "no tools" structurally);
   - a schema is mandatory, using provider structured output;
   - the output label is `⊔ inputs` with `integrity ⊇ Tool{q_llm}` and `capacity = cap(S)`;
   - there is no free-text error back to the planner, only a kernel-defined `insufficient_information: bool`, the CaMeL lesson.
   - Budgets and the journal apply unchanged.
4. **Step 4 (optional, later): CaMeL-style code plans.** The P-LLM emits a restricted program, and a kernel-side interpreter (in Rust, or a sandboxed Python subset) executes it with pc tracking. Adopt CaMeL's STRICT semantics as the *only* mode. Add the integrity pc check CaMeL lacks: calls inside a block whose test is untrusted carry that integrity, unless the test is a low-capacity value that a policy endorses. Prefer Result-style errors over exceptions, per CaMeL Section 7. This is the only route to tracking implicit flows precisely, and the only route to CaMeL-level utility. It is a large build, so keep it out of v1.

**Other add-on details:**

- **Sub-runs:** a sub-run's initial `pc` is at least the spawning call's label. Its result handle carries the sub-run's final `pc`. This prevents laundering through a sub-agent.
- **Resume:** labels are restored from the journal, never recomputed by defaults (G8).
- **User input:** the host declares its label. The default is trusted per CaMeL and FIDES, but allow `untrusted` for pasted or forwarded content. CaMeL's rogue-user scenario shows it matters.

### 6.4 Evaluation protocol (G4 test plan)

Report all four numbers per AgentDojo suite:

1. utility with no attack;
2. utility under attack;
3. ASR;
4. **approvals (or denials) per solved task.**

Run in two modes: "deny" and "approve-all-denials". Compare against **FIDES Basic⋆** as the like-for-like baseline for G4 v1, and against FIDES⋆ and CaMeL (approve-all) for the add-ons. Count the Travel "say X" text-to-text injection separately; every system fails it.

---

## 7. Question 3: recommended wording changes

### Section 1 (Purpose)

- "policy-checked on data flow: untrusted or secret data cannot reach places the policy forbids" → "policy-checked on data flow: untrusted or secret data cannot **explicitly** flow into tool arguments the policy forbids, and untrusted data cannot **cause** a consequential tool call the policy reserves for trusted context (see G4 for the exact property and its conditions)."

### Section 3 (Trust model)

- Out-of-scope list: "side channels such as timing" → "side channels, including timing, **and implicit flows: which effects happen, their number and order, refusals and errors** (see N9)".
- Add to Trusted: "**tool label declarations** (which fields of a tool's result are trusted, and who may read them). A wrong declaration voids G4 for that tool." Evidence: CaMeL labelled hotel reviews as user-sourced, and FIDES chose integrity labels per field from the benchmark's injection targets.
- Clarify the user: "the end user's input is labelled by the host. It is trusted by default and MAY be declared untrusted."
- "Kedge's guarantees hold even if the model does whatever the attacker wants" → append "**for the effects Kedge mediates and under the labelling conditions in G4**. They do not make the model's text output trustworthy (N2, N3)."

### G4

Replace the bullets "LLM output inherits…" and "A tool call the model proposes carries the model's labels" with:

- **Values are returned as labelled handles.** LLM results, tool results and parsed tool-call proposals are returned to the host as opaque labelled handles. Their content reaches host code only through an explicit, journaled `reveal()`.
- **Every run has a context label.** It starts at the label of the run's inputs and rises to include the label of every value revealed to host code. A sub-run starts at no lower than the context label of the call that created it.
- **LLM output label.** The output of an LLM call carries the join of the labels of everything in its context: messages, revealed values, and any tool descriptions not endorsed by a grant (G3). Pinned, granted tool descriptions count as trusted.
- **Every tool call carries a call label.** That is the run's context label, or for a model-proposed call, the LLM output label. This applies whether the host or the model issued the call. An argument keeps its own label only if it is an unmodified Kedge handle. **Any other argument value gets the run's context label.**
- **Policy checks the call label and each argument label.** Default policies: consequential tools require a trusted call label (and trusted arguments where specified); egress tools require that each argument's readers permit the destination.

Replace "This is conservative but sound…" with:

> **What this guarantees.** If (a) host code learns untrusted or confidential content only through `reveal()`, (b) tool label declarations are correct, and (c) every effect is mediated (N1), then:
>
> - **Integrity:** no tool call that the policy reserves for a trusted context can be caused or parameterised by untrusted data. This is non-interference for integrity, the "trusted action" property of FIDES (arXiv 2505.23643).
> - **Confidentiality:** no labelled value is *explicitly* copied into a tool argument whose policy forbids it. This is explicit secrecy, not non-interference. Information can still leak through which calls happen, their order or count, refusals, errors and timing (N9).
>
> These guarantees do not depend on the model's behaviour.

Replace "This is how Kedge limits injected instructions from steering the agent, without depending on the model." with: "This stops injected instructions from causing consequential calls, whether the model or the host issues them. It does not stop them from choosing among calls the policy allows (N3)."

**"Labels can only be removed explicitly":** add "An endorsement or declassification in host code is trusted. If that code branches on attacker-influenced content, the guarantee no longer holds for that value. **Approving a label-triggered refusal (G5) is a one-time endorsement of that effect only. It does not change the labels of any value.**"

Add: "**Policies are pure.** A policy decision depends only on the tool, arguments, labels and run state. Any external fact a policy needs, such as a file's sharing list, is fetched as a mediated read-only effect and journaled."

Add: "**Messages returned to the model about refusals are generated by the kernel** and do not include untrusted argument content."

Rewrite **Known cost** (the current text overstates CaMeL):

> Conservative propagation refuses many legitimate calls. FIDES measured almost exactly this design (whole-context taint, labelled calls, two generic policies) on AgentDojo. It solved 41–45% of tasks versus 79–83% undefended across five models, with Slack and Banking hit hardest (arXiv 2505.23643, Table 7). Systems that keep untrusted data out of the deciding model's context do better:
>
> - FIDES's variable-passing planner with a quarantined LLM solved 50–61% (56–61% with reasoning models);
> - CaMeL solved 77% with o3 versus 84.5% undefended (arXiv 2503.18813, Table 2). CaMeL's utility figures were measured *without* enforcing its policies, which in replay fired on 27–53% of solved tasks and in deployment would require user approval.
>
> Kedge SHOULD offer the hide-and-quarantine pattern as an optional add-on on the same labels (D2).

**Tested by:** "AgentDojo, reporting utility without attack, utility under attack, attack success, **and approvals per solved task**, in deny and approve modes, against FIDES's taint-tracking baseline (like-for-like for this design) and against FIDES and CaMeL for the add-on."

### G5

- "Approvals are rate-limited. A run has an approval budget, so an agent can't wear the human down with repeated requests." → "Approvals are rate-limited. A run has an approval budget, which **bounds** how many requests a human sees. This limits, but does not eliminate, approval fatigue. Label-based policies are expected to send a large share of legitimate tasks to approval: CaMeL's policies fired on 27–53% of solved AgentDojo tasks. That rate is reported as a first-class metric (G4)."
- Add to "The approver sees the kernel's description": "**including the provenance of each label that triggered the approval** (which effect and which principal, for example the sender of the email the recipient address came from)."
- Add: "An approval's digest covers the labels of the call and its arguments as well as their values, so an approval shown under one provenance cannot be reused when the provenance differs."
- Add: "Approving an effect does not endorse its inputs or outputs. Labels are unchanged (G4)."

### Non-guarantees

- **N1:** append "Labels survive host code only as Kedge handles. Any content the host obtains outside Kedge (or copies out of a handle without `reveal()`, for example via introspection) is outside G4."
- **N3:** append "In particular, Kedge does not stop an injection from choosing among actions the policy allows (for example preferring one permitted hotel over another), from shaping text shown to the user (phishing, false summaries), or from chaining individually allowed calls into a harmful sequence the policy did not anticipate. Every published design, CaMeL, FIDES and Progent alike, leaves these open."
- **N6:** append the numbers: "Expect conservative labels alone to solve roughly half of the tasks an undefended agent solves (FIDES Basic⋆: 41–45% vs 79–83%). The planner/quarantine add-on narrows but does not close the gap. Tasks whose required actions are written inside untrusted data ('do what this email says') cannot be completed without approval under any of these designs."
- **New N9, implicit flows and side channels:** "Kedge's confidentiality guarantee is explicit secrecy. Whether an effect happens, how many times, in what order, whether it was refused, whether an error occurred, and how long it took can all depend on confidential data and be observed by an attacker. CaMeL demonstrates concrete one-bit leaks of this kind (arXiv 2503.18813, Section 7). An optional plan interpreter MAY track control-flow dependencies more precisely in a later version."
- **New N10, label correctness:** "G4 is only as good as tool label declarations and the host's trusted-source configuration. Kedge defaults undeclared tool output to untrusted and private, but it cannot detect a declaration that is too permissive."

### Section 8 (D2)

Sharpen the decision text: "start with conservative labels, opaque handles and the run context-label rule. Add hide-and-quarantine (FIDES-style variables plus a zero-capability quarantined LLM) next, then optionally code plans with control-dependency tracking (CaMeL-style). Each step may only change how labels are computed, never how policies read them."

### References

The spec's Progent title ("Programmable Privilege Control…") is v1. v3 (May 2026) is titled "Progent: Securing AI Agents with Privilege Control". CaMeL figures are from v2 (June 2025).

---

## 8. Summary of conclusions

- **G4's core design is right and has a name:** it is FIDES's "basic planner with taint tracking" plus P-T/P-F, which gives integrity non-interference and explicit-secrecy confidentiality. Labelling the call itself is the strongest integrity check in the literature, stricter than CaMeL, whose pc check covers confidentiality only.
- **G4 as written has a real soundness gap in a library setting.** Kedge cannot see host Python. Labels are lost when the host manipulates strings, and calls the *host* issues after reading untrusted text are not labelled. The fix is opaque labelled handles, a journaled `reveal()`, and a run context label (pc) given to every call and every non-handle argument. With that rule G4 is sound under stated conditions. Without it, G4 is best-effort.
- **Practicality:** expect about 41–45% AgentDojo utility vs about 80% undefended (FIDES Basic⋆), not CaMeL's 77%. CaMeL's 77% was measured with policies off and denials implicitly approved, while its policies fire on 27–53% of solved tasks.
- **Adopt:** a product label (sources with inner principals ∪, readers ∩, tags ∪, capacity); trust as a policy predicate; per-field labels on structured results; a declarative, decidable policy core with presets (P-T, P-F, readers-flow) and an opaque Python escape hatch; pure policies; kernel-rendered refusals; label provenance in approvals.
- **D2 path:** handles plus pc now; FIDES-style variable hiding plus a zero-capability quarantined LLM next (expect about 50–61%); CaMeL-style code plans last. Add-ons change how labels are produced, never how policies read them.
- **Spec wording:** say "explicit secrecy" and "trusted-action non-interference under conditions". Add N9 (implicit flows and side channels) and N10 (label correctness). Qualify the CaMeL numbers and the approval-fatigue claim.
