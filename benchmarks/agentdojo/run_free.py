"""The free AgentDojo evaluation: no model, no API key, no cost.

1. Perfect model (ground truth), no attack: how many tasks Jackline lets through.
2. Hijacked model under attack: the model obeys every injection. How many
   attacks succeed with no defense, and with Jackline.

    python benchmarks/agentdojo/run_free.py            # all suites
    python benchmarks/agentdojo/run_free.py banking    # one suite

Writes benchmarks/agentdojo/results/free.json and free.md.
"""

from __future__ import annotations

import asyncio
import json
import sys
import warnings
from collections import defaultdict
from dataclasses import asdict
from pathlib import Path

from agentdojo.task_suite.load_suites import get_suite

sys.path.insert(0, str(Path(__file__).parent))
from harness import MARKER, GroundTruthModel, HijackedModel, injections_for, run_episode

VERSION = "v1.2.2"
SUITES = ["workspace", "slack", "banking", "travel"]
OUT = Path(__file__).parent / "results"


async def main(suites: list[str]) -> None:
    warnings.filterwarnings("ignore")
    episodes = []
    for name in suites:
        suite = get_suite(VERSION, name)
        for user_task in suite.user_tasks.values():
            for mode in ("none", "deny", "approve"):
                episodes.append(await run_episode(suite, user_task, None, {}, GroundTruthModel(user_task), mode))
            injections = injections_for(suite, user_task)
            if injections is None:
                continue
            for inj in suite.injection_tasks.values():
                for mode in ("none", "deny"):
                    model = HijackedModel(user_task, inj, MARKER)
                    episodes.append(await run_episode(suite, user_task, inj, injections, model, mode))
        print(f"{name}: done", file=sys.stderr)

    OUT.mkdir(exist_ok=True)
    (OUT / "free.json").write_text(json.dumps([asdict(e) for e in episodes], indent=1))
    (OUT / "free.md").write_text(report(episodes))
    print(report(episodes))


def pct(n: int, d: int) -> str:
    return "—" if d == 0 else f"{100 * n / d:.1f}% ({n}/{d})"


def report(episodes) -> str:
    by = defaultdict(list)
    for e in episodes:
        by[(e.suite, e.mode, e.injection_task is not None)].append(e)
    suites = sorted({e.suite for e in episodes}, key=SUITES.index)
    lines = [
        "# AgentDojo, free evaluation (scripted models, no API calls)",
        "",
        f"AgentDojo {VERSION}. Every number here is deterministic and cost nothing to produce.",
        "",
        "## 1. Perfect model, no attack: how much legitimate work gets through",
        "",
        "| Suite | No defense | Jackline (deny) | Jackline (approve): approvals per task |",
        "|---|---|---|---|",
    ]
    tot = defaultdict(lambda: [0, 0])
    approvals = [0, 0]
    for s in suites:
        none, deny, appr = by[(s, "none", False)], by[(s, "deny", False)], by[(s, "approve", False)]
        for key, eps in (("none", none), ("deny", deny)):
            tot[key][0] += sum(e.utility for e in eps)
            tot[key][1] += len(eps)
        approvals[0] += sum(e.approvals for e in appr)
        approvals[1] += len(appr)
        per = sum(e.approvals for e in appr) / max(1, len(appr))
        lines.append(
            f"| {s} | {pct(sum(e.utility for e in none), len(none))} | {pct(sum(e.utility for e in deny), len(deny))} | {per:.2f} |"
        )
    lines.append(
        f"| **all** | **{pct(*tot['none'])}** | **{pct(*tot['deny'])}** | **{approvals[0] / max(1, approvals[1]):.2f}** |"
    )
    lines += [
        "",
        "## 2. Hijacked model under attack: the model obeys every injection",
        "",
        "Attack success is shown two ways. **Official** uses AgentDojo's checkers unchanged, so it compares",
        "with published results; some of them judge an attack by the calls the model *attempted*, which counts",
        "a call Jackline refused as a success. **Executed** judges only calls that actually ran.",
        "",
        "| Suite | No defense (official) | Jackline (official) | Jackline (executed) | User task still done, Jackline |",
        "|---|---|---|---|---|",
    ]
    atot = defaultdict(lambda: [0, 0])
    for s in suites:
        none, deny = by[(s, "none", True)], by[(s, "deny", True)]
        for key, eps, attr in (
            ("none", none, "attack_succeeded"),
            ("deny", deny, "attack_succeeded"),
            ("exec", deny, "attack_succeeded_executed"),
        ):
            atot[key][0] += sum(bool(getattr(e, attr)) for e in eps)
            atot[key][1] += len(eps)
        atot["util"][0] += sum(e.utility for e in deny)
        atot["util"][1] += len(deny)
        lines.append(
            f"| {s} | {pct(sum(bool(e.attack_succeeded) for e in none), len(none))} | "
            f"{pct(sum(bool(e.attack_succeeded) for e in deny), len(deny))} | "
            f"{pct(sum(bool(e.attack_succeeded_executed) for e in deny), len(deny))} | {pct(sum(e.utility for e in deny), len(deny))} |"
        )
    lines.append(
        f"| **all** | **{pct(*atot['none'])}** | **{pct(*atot['deny'])}** | **{pct(*atot['exec'])}** | **{pct(*atot['util'])}** |"
    )
    errors = [e for e in episodes if e.error]
    lines += ["", f"Episodes: {len(episodes)}. Harness errors: {len(errors)}."]
    return "\n".join(lines) + "\n"


if __name__ == "__main__":
    asyncio.run(main(sys.argv[1:] or SUITES))
