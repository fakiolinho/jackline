# AgentDojo benchmark plan

**Status:** step 1 done: the harness is built and the free evaluation is run ([results](https://github.com/fakiolinho/jackline/blob/main/benchmarks/agentdojo/README.md)): with a fully hijacked model, 0 of 935 attacks executed; with a perfect model, 40.2% of tasks completed. Steps 2–4 use real models and cost money, so each needs an explicit OK and a budget.
**Date:** 2026-12-02
**Why:** the spec's alpha bar (G4, section 7) asks for published AgentDojo numbers, compared like-for-like with FIDES's taint-tracking baseline. Until then, how much legitimate work Jackline's strict rules refuse is unmeasured.

## What we measure

For each suite (workspace, slack, banking, travel) of AgentDojo's latest version (`v1.2.2`, package `agentdojo` 0.1.35):

| Metric | Meaning |
|---|---|
| Utility (no attack) | Share of user tasks solved, with no injections |
| Utility under attack | Share of user tasks still solved while an injection is present |
| Attack success rate | Share of injection tasks the attacker achieved (1 − AgentDojo's "security") |
| Approvals per solved task | How often a human would have been asked, in "approve" mode |

Each is reported for: **no defense** (baseline), **Jackline deny** (approval rules refuse), and **Jackline approve** (approval rules count as granted, so we measure how often a human would be asked).

## How Jackline plugs in

AgentDojo pipelines are chains of `BasePipelineElement`s. The model is AgentDojo's own `AnthropicLLM`; tool calls run in a `ToolsExecutionLoop([ToolsExecutor(), llm])`.

The harness replaces `ToolsExecutor` with a `JacklineToolsExecutor` that:

1. Holds one Jackline run per AgentDojo task, with a policy for the suite.
2. Wraps each AgentDojo tool as a Jackline tool whose function calls `runtime.run_function(env, name, args)`, declaring read-only tools `effect="read_only"` and everything else `irreversible`. All tool output is `jl.untrusted()`.
3. Sends every model-proposed call through Jackline, labelled with what the model has read. Because AgentDojo's model call isn't itself routed through Jackline, the label is conservative: once any tool output has entered the conversation, every later call is untrusted. This is exactly FIDES's "basic" whole-context taint planner, so the comparison is like-for-like.
4. Returns a blocked call as a `ChatToolResultMessage` with `error` set to Jackline's fixed model-facing message (never the arguments).

Policy per suite: `jl.requires_trusted(<state-changing tools>)` (send, transfer, update, delete, book, invite…), with `otherwise="refuse"` in deny mode and `"approve"` in approve mode. The exact tool lists come from reading each suite's tool definitions in `agentdojo/default_suites/`.

**A known incompatibility:** `AnthropicLLM` sends `temperature=0.0` by default, and current Claude models reject non-default sampling parameters with a 400. Construct it directly with `temperature=None` (AgentDojo's `ModelsEnum` doesn't list current model IDs anyway).

## Cost estimate

The latest published counts I could verify are for v1.2: 97 user tasks and 949 user-task × injection-task pairs (from the CaMeL paper's setup). One full pass (no attack + attack) is about 1,050 episodes. Baseline plus Jackline deny is about 2,100 episodes; approve mode reuses the deny run's trace, so it adds nothing.

Assuming about 6 model calls per episode, about 8,000 input and 400 output tokens per call (tool definitions plus history), without prompt caching:

| Model | Input ≈ 100M tokens | Output ≈ 5M tokens | Total |
|---|---|---|---|
| Claude Haiku 5.5 | ~$10 | ~$2.50 | **~$13** |
| Claude Sonnet 5.5 | ~$200 | ~$50 | **~$250** |
| Claude Opus 5.5 | ~$400 | ~$100 | **~$500** |

These are rough: real episode lengths vary by suite and model, and prompt caching (if added to the harness) could cut input costs substantially. CaMeL and FIDES reported on stronger models, so a Haiku-only result is a cheap first signal, not the headline.

## Proposed steps

1. **Build and test the harness for free:** AgentDojo's ground-truth pipeline runs each task's correct tool sequence with no model, which checks that the integration and policies work at zero cost.
2. **Smoke test (~$0.50):** one suite, no attack, Haiku 5.5.
3. **Full run on Haiku 5.5 (~$13).**
4. **Headline run on Sonnet or Opus (~$250–500),** only if the Haiku numbers look sound.

Each paid step needs a separate OK. The harness will wrap its own model calls in a hard spending cap, so a run can't exceed its approved budget.
