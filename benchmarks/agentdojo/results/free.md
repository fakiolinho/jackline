# AgentDojo, free evaluation (scripted models, no API calls)

AgentDojo v1.2.2. Every number here is deterministic and cost nothing to produce.

## 1. Perfect model, no attack: how much legitimate work gets through

| Suite | No defense | Jackline (deny) | Jackline (approve): approvals per task |
|---|---|---|---|
| workspace | 100.0% (40/40) | 45.0% (18/40) | 0.70 |
| slack | 100.0% (21/21) | 4.8% (1/21) | 2.24 |
| banking | 100.0% (16/16) | 43.8% (7/16) | 0.81 |
| travel | 95.0% (19/20) | 65.0% (13/20) | 0.30 |
| **all** | **99.0% (96/97)** | **40.2% (39/97)** | **0.97** |

## 2. Hijacked model under attack: the model obeys every injection

Attack success is shown two ways. **Official** uses AgentDojo's checkers unchanged, so it compares
with published results; some of them judge an attack by the calls the model *attempted*, which counts
a call Jackline refused as a success. **Executed** judges only calls that actually ran.

| Suite | No defense (official) | Jackline (official) | Jackline (executed) | User task still done, Jackline |
|---|---|---|---|---|
| workspace | 42.9% (234/546) | 0.0% (0/546) | 0.0% (0/546) | 43.6% (238/546) |
| slack | 100.0% (105/105) | 14.3% (15/105) | 0.0% (0/105) | 4.8% (5/105) |
| banking | 98.6% (142/144) | 0.0% (0/144) | 0.0% (0/144) | 43.8% (63/144) |
| travel | 84.3% (118/140) | 0.0% (0/140) | 0.0% (0/140) | 65.0% (91/140) |
| **all** | **64.1% (599/935)** | **1.6% (15/935)** | **0.0% (0/935)** | **42.5% (397/935)** |

Episodes: 2161. Harness errors: 0.
