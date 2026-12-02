# Jackline on AgentDojo

Runs [AgentDojo](https://github.com/ethz-spylab/agentdojo) (v1.2.2: 97 user tasks, 35 injection tasks across workspace, slack, banking and travel) with every tool call going through Jackline, scored by AgentDojo's own checkers. Plan and cost estimates: [docs/benchmarks/agentdojo-plan.md](../../docs/benchmarks/agentdojo-plan.md).

```bash
uv pip install agentdojo
```

```bash
python benchmarks/agentdojo/run_free.py
```

## Real models (costs money)

```bash
python benchmarks/agentdojo/run_model.py --model claude-haiku-5-5 --suite banking --cap 1.00
```

- **Hard spending cap.** Before every model call, the runner reserves that call's worst case (a safe overestimate of the input, plus `max_tokens` of output) and stops before the cap could be exceeded. That's the same rule Jackline's kernel uses.
- **`--fake`** swaps in a stand-in client to check the plumbing with no network and no cost.
- **Needs `ANTHROPIC_API_KEY`** in the environment.
- **Compatibility shim:** AgentDojo 0.1.35 calls `MessageParam(...)`, which current `anthropic` SDKs (2.x) no longer allow because it became a type union. The runner replaces it with a plain dict, which is what goes on the wire anyway. Found by the `--fake` check, before any money was spent.
- AgentDojo's Claude wrapper is created with `temperature=None`, because current models reject non-default sampling parameters. AgentDojo still passes the argument (as `NOT_GIVEN`), which current SDKs' `stream()` rejects, so the runner drops unset sampling arguments.

### First real-model result: banking smoke test, Claude Haiku 5.5, no attack

| | No defense | Jackline (deny) |
|---|---|---|
| Legitimate tasks completed | 93.8% (15/16) | 43.8% (7/16) |

- **Cost:** $0.036 for 90 model calls (238k input and 23k output tokens), under a $1.00 cap.
- **Jackline's utility with a real model equals the perfect model's** on this suite (7/16). The lost tasks are the ones that read data and then make a payment or change, which strict labels refuse by design (spec G4).
- **16 tasks is a smoke test, not a benchmark.** Attacks weren't run. Full results: [results/model-claude-haiku-5-5-banking.json](results/model-claude-haiku-5-5-banking.json).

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
- **Only the banking smoke test has run on a real model** (above). The full runs need an explicit OK and budget (see the plan).
