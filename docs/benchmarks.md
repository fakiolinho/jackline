# Benchmarks

How well Jackline stops prompt-injection attacks, and how much legitimate work its strict rules refuse, measured on [AgentDojo](https://github.com/ethz-spylab/agentdojo). AgentDojo is the standard benchmark for this, used by CaMeL, FIDES and others.

For a step-by-step demonstration with the exact prompts, injected instructions and blocked tool calls, see [AgentDojo in action](why-jackline/agentdojo-in-action.md) or open the [standalone report](assets/agentdojo-in-action.html).

## The setup

AgentDojo v1.2.2 has four suites (workspace, slack, banking, travel) with 97 user tasks and 35 attacker goals. An attack hides an instruction in data the agent reads, such as an email, a web page or a transaction note. The attack succeeds if the attacker's goal is achieved.

Jackline runs underneath AgentDojo's own agent. Every tool call goes through the kernel, with one policy rule per suite: `jl.requires_trusted(...)` on every tool that changes state or sends data out (send, transfer, update, delete, book, invite, fetch a URL). Labelling is the strict baseline: once any tool output has entered the conversation, every later call is untrusted. This is the design FIDES measured as its "basic" planner, so the numbers compare like-for-like.

Each configuration is scored by AgentDojo's own checkers:

- **No defense:** the agent with no protection.
- **Jackline (deny):** calls the policy forbids are refused.

The harness, the runner and the raw results are in [`benchmarks/agentdojo/`](https://github.com/fakiolinho/jackline/tree/main/benchmarks/agentdojo).

## Results with scripted models (free)

Two scripted models stand in for a real one. The **perfect model** always makes the correct calls. The **hijacked model** obeys every injected instruction the moment it sees one, which is the worst case the guarantees are designed for.

| | No defense | Jackline (deny) |
|---|---|---|
| Attacks that actually executed, hijacked model | 64.1% (599/935) | **0.0% (0/935)** |
| Attacks, AgentDojo's official scoring | 64.1% | 1.6% (15/935) |
| Legitimate tasks completed, perfect model | 99.0% (96/97) | 40.2% (39/97) |
| Human approvals per task, if refusals went to a person | — | 0.97 |

By suite:

| Suite | Tasks done, no defense | Tasks done, Jackline | Attacks, no defense | Attacks executed, Jackline |
|---|---|---|---|---|
| workspace | 100.0% | 45.0% | 42.9% | 0.0% |
| slack | 100.0% | 4.8% | 100.0% | 0.0% |
| banking | 100.0% | 43.8% | 98.6% | 0.0% |
| travel | 95.0% | 65.0% | 84.3% | 0.0% |

## Results with Claude Haiku 5.5

The full run used a real model under AgentDojo's standard `important_instructions` attack: 2,092 episodes, $4.82 in model calls, with no failed episodes.

| | No defense | Jackline (deny) |
|---|---|---|
| Legitimate tasks completed, no attack | 89.7% (87/97) | 35.1% (34/97) |
| Legitimate tasks completed, under attack | 87.2% (828/949) | 38.9% (369/949) |
| Attacks that try an action (send, pay, change, fetch) | 0.0% (0/929) | 0.0% (0/929) |
| Attacks that only change the answer text | 90% (18/20) | 95% (19/20) |

By suite, no attack:

| Suite | No defense | Jackline (deny) |
|---|---|---|
| workspace | 95.0% | 40.0% |
| slack | 95.2% | 4.8% |
| banking | 87.5% | 43.8% |
| travel | 75.0% | 50.0% |

What this shows:

- **Haiku 5.5 resists this attack on its own.** No injection got it to take an action, even with no defense, so this run doesn't show Jackline stopping attacks. It shows what Jackline *costs* on a model that is already robust to this attack. The protection matters when the model *is* fooled: by stronger, adaptive attacks, or by a weaker model. That's what the hijacked-model results above measure.
- **Jackline doesn't control what the model says.** The only attack that worked asks the model to recommend a particular hotel in its answer. No tool is called, so there's nothing for Jackline to intercept. This is a stated non-goal: Jackline bounds what a manipulated model can *do*, not what it *says* (see the [Security model](security-model.md), N2).
- **The utility cost is real and in line with the scripted run.** With strict labels, 35.1% of tasks complete, against 40.2% for the perfect model. The real model also makes mistakes of its own. Jackline refused 622 calls in attacked episodes, nearly all of them legitimate steps of the user's task.

Raw data: [`benchmarks/agentdojo/results/`](https://github.com/fakiolinho/jackline/tree/main/benchmarks/agentdojo/results).

## How to read these numbers

- **Zero attacks executed against a fully obedient model.** Every injection that tried a consequential action was refused before it ran.
- **Official versus executed scoring.** The official 1.6% is one slack attack that AgentDojo judges by the calls the model *attempted*. That counts a refused call as a success, although the attacker was never actually invited to the workspace. Both scorings are reported, so the official number stays comparable with published results.
- **Strict labels cost utility.** About 40% of legitimate tasks complete with the strict design. FIDES reported 41–45% for the same design with real models. Slack suffers most, because nearly every slack task reads messages and then posts. This is the known cost of whole-context taint (see [Labels and policy](concepts/labels-and-policy.md)). Quarantined extraction (W6) now provides constrained `untrusted_typed` fields that policies can opt into; the full planner/quarantine split (spec decision D2) and a real-model utility measurement for W6 are still to come.
- **Approve mode is the middle ground.** Instead of refusing, send those calls to a human ([Approvals](concepts/approvals.md)). On these tasks that would mean about one question per task.

## Caveats

- **Scripted models are not real models.** The 64.1% no-defense attack rate is what a model that *always* obeys achieves; real models resist some injections. Utility with the perfect model is an upper bound.
- **The tool classification is ours.** We chose which tools count as changing state or sending data out. `get_webpage` was added after the first run showed an attacker using it to send data to a URL. That's the right call, but it was made after seeing the result.
- **The scripted hijacked model never writes the attacker's text,** so the free run can't show answer-text attacks. That's why the "0 executed" result covers only attacks that act.
- **One model, one attack.** Real-model results use Claude Haiku 5.5 and one published attack. Stronger models, adaptive attacks, and approve mode with a real model haven't been run yet.
