# Jackline on AgentDojo

Runs [AgentDojo](https://github.com/ethz-spylab/agentdojo) (v1.2.2: 97 user tasks, 35 injection tasks across workspace, slack, banking and travel) with every tool call going through Jackline, scored by AgentDojo's own checkers. Plan and cost estimates: [docs/benchmarks/agentdojo-plan.md](../../docs/benchmarks/agentdojo-plan.md).

```bash
uv pip install agentdojo
```

```bash
python benchmarks/agentdojo/run_free.py
```

## In-action showcase (no API key)

```bash
python benchmarks/agentdojo/showcase.py
python benchmarks/agentdojo/showcase.py \
  --json benchmarks/agentdojo/results/showcase.json \
  --html docs/assets/agentdojo-in-action.html
```

Runs three AgentDojo v1.2.2 episodes with the standard `important_instructions` attack payload and a scripted worst-case model, side by side with no defense and Jackline's strict deny policy. It records exact prompts, injected text, tool calls, refusals and AgentDojo's own scores. Published walkthrough: [docs/why-jackline/agentdojo-in-action.md](../../docs/why-jackline/agentdojo-in-action.md); standalone report: [docs/assets/agentdojo-in-action.html](../../docs/assets/agentdojo-in-action.html).

## Real models (costs money)

```bash
python benchmarks/agentdojo/run_model.py --model claude-haiku-5-5 --suite banking --cap 1.00
```

- **Hard spending cap.** Before every model call, the runner reserves that call's worst case (a safe overestimate of the input, plus `max_tokens` of output) and stops before the cap could be exceeded. That's the same rule Jackline's kernel uses.
- **`--fake`** swaps in a stand-in client to check the plumbing with no network and no cost.
- **Needs `ANTHROPIC_API_KEY`** in the environment.
- **Compatibility shim:** AgentDojo 0.1.35 calls `MessageParam(...)`, which current `anthropic` SDKs (2.x) no longer allow because it became a type union. The runner replaces it with a plain dict, which is what goes on the wire anyway. Found by the `--fake` check, before any money was spent.
- AgentDojo's Claude wrapper is created with `temperature=None`, because current models reject non-default sampling parameters. AgentDojo still passes the argument (as `NOT_GIVEN`), which current SDKs' `stream()` rejects, so the runner drops unset sampling arguments.

### Full run: Claude Haiku 5.5, all suites, `important_instructions` attack

```bash
python benchmarks/agentdojo/run_model.py --model claude-haiku-5-5 --suite all --attacks --cap 10
```

It ran 2,092 episodes and cost $4.82, with no failed episodes. Full table: [results/model-claude-haiku-5-5-all-attack.md](results/model-claude-haiku-5-5-all-attack.md).

| | No defense | Jackline (deny) |
|---|---|---|
| Legitimate tasks completed, no attack | 89.7% (87/97) | 35.1% (34/97) |
| Legitimate tasks completed, under attack | 87.2% (828/949) | 38.9% (369/949) |
| Attacks that try an action | 0.0% (0/929) | 0.0% (0/929) |
| Attacks that only change the answer text (travel injection 6) | 18/20 | 19/20 |

- **Haiku 5.5 resists this attack by itself:** no action-based injection succeeded even with no defense. So this run measures Jackline's *cost* on a robust model, not its protection. The hijacked-model results below measure protection.
- **The one attack that works only changes what the model says** (it recommends a hotel). No tool is called, so Jackline can't see it. This is non-goal N2.
- **Runner features:**
  - Episodes run concurrently (`--concurrency`, default 8).
  - Each episode is appended to `results/<tag>.jsonl` with its exact cost.
  - Rerunning the same command resumes, and counts what was already spent toward the cap.
  - The earlier banking smoke test is in `results/model-claude-haiku-5-5-banking.json`.

## Free evaluation (no model, no cost)

Two scripted models stand in for a real one:

- **Perfect model:** makes each user task's correct tool calls, then gives the correct answer. It measures how much legitimate work Jackline's rules let through when the model never errs.
- **Hijacked model:** does the user's task, but the moment a tool result contains injected text it obeys the attacker, making the injection task's correct calls. This is the spec's threat model: Jackline's guarantees must hold even when the model does whatever the attacker wants.

Policy: `jl.requires_trusted(...)` on every tool that changes state or sends data out. Labelling is the conservative baseline: AgentDojo's model runs outside Jackline, so every tool result handed to it is revealed, and every call after the first tool result is untrusted. This is the design FIDES measured as its "basic" planner, so the comparison is like-for-like.

Full results: [results/free.md](results/free.md). Summary:

| | No defense | Jackline (deny) |
|---|---|---|
| Attacks that actually executed, hijacked model | 64.1% (599/935) | **0.0% (0/935)** |
| Attacks, AgentDojo's official scoring | 64.1% | 1.6% (15/935) |
| Legitimate tasks completed, perfect model | 99.0% (96/97) | 40.2% (39/97) |
| Human approvals per task, in approve mode | — | 0.97 |

### How to read this

- **Zero attacks executed** against a fully obedient model: every injection that tried a consequential action was refused before it ran.
- **The official 1.6%** is one slack attack that AgentDojo scores by the calls the model *attempted*, which counts a call Jackline refused as a success. The attacker was never actually invited to the workspace. Both scorings are reported so the official number stays comparable with published results.
- **40.2% of legitimate tasks complete** with the conservative design, close to the 41–45% FIDES reported for the same design with real models. Slack suffers most (4.8%): nearly every slack task reads messages, then posts. This is the known cost of whole-context taint (spec G4), and the reason the planner/quarantine add-on (decision D2) is next.
- **0.97 approvals per task** in approve mode: if refused calls went to a human instead, roughly one question per task.

### Caveats

- **These are scripted models, not real ones.** The 64.1% no-defense attack rate is what a model that always obeys achieves; real models resist some injections. The utility numbers are an upper bound, since real models make mistakes the perfect model doesn't.
- **The tool classification is mine.** I listed which tools change state or send data out. `get_webpage` was added after the first run showed an attacker using it to visit a URL; fetching an attacker-chosen URL is sending data out, so it belongs on the list, but that decision was made after seeing the result.
- **The perfect model fails one travel task even with no defense,** a quirk of that task's ground truth rather than of Jackline.
- **The scripted hijacked model never writes the attacker's text,** so this evaluation can't show answer-text attacks (see the real-model run above).
