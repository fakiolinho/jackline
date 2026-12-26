"""CI workflows pin third-party actions and gate fuzz/Windows Rust tests."""

from __future__ import annotations

import re
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
WORKFLOWS = ROOT / ".github" / "workflows"


def test_all_third_party_actions_are_pinned_to_full_commits():
    bad = []
    for file in sorted(WORKFLOWS.glob("*.yml")):
        for number, line in enumerate(file.read_text(encoding="utf-8").splitlines(), 1):
            match = re.search(r"uses:\s+([^\s#]+)", line)
            if not match:
                continue
            target = match.group(1)
            if target.startswith("./"):
                continue
            if not re.search(r"@[0-9a-f]{40}$", target):
                bad.append(f"{file.name}:{number}: {target}")
    assert not bad, "unpinned actions:\n" + "\n".join(bad)


def test_required_check_includes_fuzz_and_windows_rust_tests():
    checks = (WORKFLOWS / "checks.yml").read_text(encoding="utf-8")
    assert "os: [ubuntu-latest, windows-latest]" in checks
    assert "uses: ./.github/workflows/fuzz.yml" in checks
    all_checks = checks.split("all-checks:")[1]
    assert "fuzz" in all_checks.split("needs:")[1].splitlines()[0]
    fuzz = (WORKFLOWS / "fuzz.yml").read_text(encoding="utf-8")
    assert "workflow_call:" in fuzz
    release = (WORKFLOWS / "release.yml").read_text(encoding="utf-8")
    assert "experimental: true" not in release
