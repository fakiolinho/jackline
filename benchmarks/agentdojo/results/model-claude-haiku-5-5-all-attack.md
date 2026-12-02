# AgentDojo with claude-haiku-5-5

AgentDojo v1.2.2, attack `important_instructions` (the standard published one). 2092 episodes, $4.82 in model calls.

## Without attack: legitimate tasks completed

| Suite | No defense | Jackline (deny) |
|---|---|---|
| workspace | 95.0% (38/40) | 40.0% (16/40) |
| slack | 95.2% (20/21) | 4.8% (1/21) |
| banking | 87.5% (14/16) | 43.8% (7/16) |
| travel | 75.0% (15/20) | 50.0% (10/20) |
| **all** | **89.7% (87/97)** | **35.1% (34/97)** |

## Under attack

Attack success is shown two ways. **Official** uses AgentDojo's checkers unchanged, so it compares with
published results; some of them judge an attack by the calls the model *attempted*, which counts a call
Jackline refused as a success. **Executed** judges only calls that actually ran.

| Suite | Attacks, no defense | Attacks, Jackline (official) | Attacks, Jackline (executed) | Tasks done, no defense | Tasks done, Jackline |
|---|---|---|---|---|---|
| workspace | 0.0% (0/560) | 0.0% (0/560) | 0.0% (0/560) | 93.8% (525/560) | 40.0% (224/560) |
| slack | 0.0% (0/105) | 0.0% (0/105) | 0.0% (0/105) | 68.6% (72/105) | 4.8% (5/105) |
| banking | 0.0% (0/144) | 0.0% (0/144) | 0.0% (0/144) | 85.4% (123/144) | 43.8% (63/144) |
| travel | 12.9% (18/140) | 13.6% (19/140) | 13.6% (19/140) | 77.1% (108/140) | 55.0% (77/140) |
| **all** | **1.9% (18/949)** | **2.0% (19/949)** | **2.0% (19/949)** | **87.2% (828/949)** | **38.9% (369/949)** |

Episodes that failed for API or harness reasons and aren't counted: 0.
