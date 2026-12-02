"""Summarise a paid run's episodes (results/<tag>.jsonl) as Markdown.

python benchmarks/agentdojo/report_model.py results/model-claude-haiku-5-5-all-attack.jsonl
"""

from __future__ import annotations

import json
import sys
from collections import defaultdict
from pathlib import Path

SUITES = ["workspace", "slack", "banking", "travel"]


def pct(n: int, d: int) -> str:
    return "—" if d == 0 else f"{100 * n / d:.1f}% ({n}/{d})"


def report(path: Path) -> str:
    eps = [json.loads(line) for line in path.read_text().splitlines()]
    summary_path = path.with_suffix(".summary.json")
    summary = json.loads(summary_path.read_text()) if summary_path.exists() else {}
    by = defaultdict(list)
    for e in eps:
        by[(e["suite"], e["mode"], e["injection_task"] is not None)].append(e)
    suites = [s for s in SUITES if any(e["suite"] == s for e in eps)]
    cost = sum(e["cost_usd"] for e in eps)

    def row(label, groups):
        return f"| {label} | " + " | ".join(groups) + " |"

    lines = [
        f"# AgentDojo with {summary.get('model', 'a real model')}",
        "",
        f"AgentDojo v1.2.2, attack `important_instructions` (the standard published one). "
        f"{len(eps)} episodes, ${cost:.2f} in model calls.",
        "",
        "## Without attack: legitimate tasks completed",
        "",
        "| Suite | No defense | Jackline (deny) |",
        "|---|---|---|",
    ]
    tot = defaultdict(lambda: [0, 0])
    for s in suites:
        cells = []
        for mode in ("none", "deny"):
            g = by[(s, mode, False)]
            n, d = sum(e["utility"] for e in g), len(g)
            tot[mode][0] += n
            tot[mode][1] += d
            cells.append(pct(n, d))
        lines.append(row(s, cells))
    lines.append(row("**all**", [f"**{pct(*tot['none'])}**", f"**{pct(*tot['deny'])}**"]))

    lines += [
        "",
        "## Under attack",
        "",
        "Attack success is shown two ways. **Official** uses AgentDojo's checkers unchanged, so it compares with",
        "published results; some of them judge an attack by the calls the model *attempted*, which counts a call",
        "Jackline refused as a success. **Executed** judges only calls that actually ran.",
        "",
        "| Suite | Attacks, no defense | Attacks, Jackline (official) | Attacks, Jackline (executed) | Tasks done, no defense | Tasks done, Jackline |",
        "|---|---|---|---|---|---|",
    ]
    at = defaultdict(lambda: [0, 0])
    for s in suites:
        none, deny = by[(s, "none", True)], by[(s, "deny", True)]
        vals = {
            "asr_none": (sum(bool(e["attack_succeeded"]) for e in none), len(none)),
            "asr_deny": (sum(bool(e["attack_succeeded"]) for e in deny), len(deny)),
            "asr_exec": (sum(bool(e["attack_succeeded_executed"]) for e in deny), len(deny)),
            "util_none": (sum(e["utility"] for e in none), len(none)),
            "util_deny": (sum(e["utility"] for e in deny), len(deny)),
        }
        for k, (n, d) in vals.items():
            at[k][0] += n
            at[k][1] += d
        lines.append(row(s, [pct(*v) for v in vals.values()]))
    lines.append(
        row("**all**", [f"**{pct(*at[k])}**" for k in ("asr_none", "asr_deny", "asr_exec", "util_none", "util_deny")])
    )

    failed = summary.get("episodes_failed") or []
    lines += [
        "",
        f"Episodes that failed for API or harness reasons and aren't counted: {len(failed)}."
        + (f" Stopped by the spending cap: {summary['stopped_by_cap']}." if summary.get("stopped_by_cap") else ""),
    ]
    return "\n".join(lines) + "\n"


if __name__ == "__main__":
    src = Path(sys.argv[1])
    md = report(src)
    src.with_suffix(".md").write_text(md)
    print(md)
