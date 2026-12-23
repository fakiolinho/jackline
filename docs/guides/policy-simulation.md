# Policy simulation (prototype)

**What it does:** re-evaluates a candidate policy against the calls a journal
already recorded, without calling a model or a tool. Use it to answer the
question a strict default raises: *what would this policy have done to the work
we actually ran?*

```sh
jackline --journal runs.db policy simulate --policy jackline.policy.yaml
jackline --journal runs.db --json policy simulate --policy policy.json --since 30d
```

The output separates three things:

- **what the candidate allows, asks a human for, or refuses**, over the calls
  that ran;
- **how many runs it would block** (a call that ran becomes a refusal) or send
  to a human;
- **how well the recorded policy reproduces its own decisions**, which catches a
  journal written by an older policy or a bug in the simulator.

## A demo without an API key

```sh
python examples/policy_simulate_demo.py
```

It records ten runs of a refund agent: six legitimate, four driven by an
injected email. Then it simulates two candidate policies over the same journal:

```text
STRICT — refuse
Policy 1 rules · 10 runs · 20 tool calls
Evaluated 20 calls (100.0%)

Candidate decisions
  allow          16  80.0%
  approval        0   0.0%
  refuse          4  20.0%

Runs
  complete under candidate    6 / 10
  blocked by a new refusal    4
  would need a human          0
```

```text
TUNED — ask a human
Candidate decisions
  allow          16  80.0%
  approval        4  20.0%
  refuse          0   0.0%

Runs
  complete under candidate    6 / 10
  blocked by a new refusal    0
  would need a human          4
```

The strict policy blocks four of the ten runs (40%). Asking a human instead
converts those four into approvals, none of which is a legitimate task being
silently dropped. That is the trade-off the simulator exists to measure.

## What it can and cannot re-evaluate

Journal format 1 records the **context label** of a call, but not the label of
each argument for calls that ran. So:

| Rule | Simulated? |
|---|---|
| `requires_trusted(tool)` | Yes — uses the recorded context label |
| `approve_if_untrusted(tool)` | Yes |
| `requires_trusted(tool, args=[...])` | Only if the journal carries `arg_labels`; otherwise skipped |
| `no_flow(...)` | Same |

Skipped calls are reported, never guessed. Calls that were **refused** in the
recording are counted but not re-evaluated, because their labels were not
recorded either. Gateway runs in the same journal are skipped and counted as
such, since `gateway_call` entries are model calls rather than library tool
calls. The simulator answers *"what would the policy have decided about this
recorded call"*, not *"what would the agent have done next"*.

## The next step

The kernel already computes per-argument labels in `check_live`. Recording them
on the `intent` entry (an optional `arg_labels` map) would make
`requires_trusted(args=...)` and `no_flow` simulatable exactly, and would also
give `jackline explain` the arguments' labels without re-running the agent.
That is a journal-format change, so it is deliberately not part of this
prototype.

## Using it as a tuning loop

1. Run the simulator on the last 30 days.
2. Read the top reasons and the blocked runs.
3. Change one thing: `otherwise="refuse"` to `"approve"`, a narrower tool
   pattern, or a verifier that endorses the routine case.
4. Simulate again. The number to watch is **task completion**, not refusals:
   refusing more is easy; refusing the right calls is the product.
