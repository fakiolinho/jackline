#!/usr/bin/env python3
"""Release preflight checks for a Jackline version tag.

Checks the version in Cargo.toml, the internal workspace dependency pins and
typescript/package.json agree, that CHANGELOG.md has the release section and an
empty Unreleased section, and that a 1.0.0 release follows the versioning
policy's "no Breaking entry for two minor versions before 1.0" rule.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
import tomllib
from pathlib import Path

HEADING = re.compile(r"^## \[(?P<name>[^\]]+)\](?: - (?P<date>\d{4}-\d{2}-\d{2}))?$")
BREAKING = re.compile(r"^### Breaking\s*$", re.MULTILINE)
ENTRY = re.compile(r"^- ", re.MULTILINE)


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--version", help="version being released (from the tag)")
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parent.parent)
    return parser.parse_args(argv)


def version_key(name: str) -> tuple[int, int, int] | None:
    match = re.match(r"^(\d+)\.(\d+)\.(\d+)(?:[-+].*)?$", name)
    if not match:
        return None
    return tuple(int(x) for x in match.groups())  # type: ignore[return-value]


def changelog_sections(text: str) -> list[tuple[str, str, str | None, str]]:
    """(name, raw_heading, date, body) in file order."""
    lines = text.splitlines(keepends=True)
    headings: list[tuple[int, str, str | None]] = []
    for i, line in enumerate(lines):
        stripped = line.rstrip("\r\n")
        if stripped.startswith("## "):
            match = HEADING.match(stripped)
            if not match:
                raise ValueError(f"malformed changelog heading on line {i + 1}: {stripped!r}")
            headings.append((i, match.group("name"), match.group("date")))
    sections: list[tuple[str, str, str | None, str]] = []
    for n, (i, name, date) in enumerate(headings):
        end = headings[n + 1][0] if n + 1 < len(headings) else len(lines)
        body = "".join(lines[i + 1 : end])
        sections.append((name, lines[i].rstrip("\r\n"), date, body))
    return sections


def check(root: Path, released: str | None = None) -> list[str]:
    problems: list[str] = []
    cargo = tomllib.loads((root / "Cargo.toml").read_text())
    version = cargo["workspace"]["package"]["version"]
    if released is not None and released != version:
        problems.append(f"tag version {released!r} doesn't match Cargo.toml version {version!r}")
    package = json.loads((root / "typescript" / "package.json").read_text())
    if package.get("version") != version:
        problems.append(
            f"typescript/package.json version {package.get('version')!r} doesn't match Cargo.toml {version!r}"
        )
    deps = cargo.get("workspace", {}).get("dependencies", {})
    want = f"={version}"
    for name, dep in deps.items():
        if name.startswith("jackline-") and isinstance(dep, dict) and dep.get("version") != want:
            problems.append(f"[workspace.dependencies] {name} is {dep.get('version')!r}, expected {want!r}")

    changelog = (root / "CHANGELOG.md").read_text()
    try:
        sections = changelog_sections(changelog)
    except ValueError as exc:
        return [*problems, str(exc)]
    names = [s[0] for s in sections]
    if "Unreleased" not in names:
        problems.append("CHANGELOG.md has no [Unreleased] section")
    if version not in names:
        problems.append(f"CHANGELOG.md has no [{version}] release section")
    else:
        index = names.index(version)
        name, _heading, date, _body = sections[index]
        if version == "Unreleased":
            problems.append("the release version can't be Unreleased")
        if date is None:
            problems.append(f"CHANGELOG.md section [{name}] has no `- YYYY-MM-DD` date")
        if names.count(version) > 1:
            problems.append(f"CHANGELOG.md has more than one [{version}] section")
        if "Unreleased" in names:
            unreleased = sections[names.index("Unreleased")][3]
            if ENTRY.search(unreleased):
                problems.append("CHANGELOG.md [Unreleased] has entries; move them into the release section")
        if version_key(version) == (1, 0, 0):
            minors: list[tuple[int, int]] = []
            for name, _heading, _date, body in sections[index + 1 :]:
                key = version_key(name)
                if key is None or key >= (1, 0, 0):
                    continue
                minor = (key[0], key[1])
                if minor not in minors:
                    minors.append(minor)
                if minor in minors[:2] and BREAKING.search(body):
                    problems.append(
                        f"1.0.0 requires no Breaking entry in the two previous minor versions; {name} has one"
                    )
                if len(minors) >= 2 and minor not in minors[:2]:
                    break
    return problems


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    try:
        problems = check(args.root, args.version)
    except (OSError, KeyError, ValueError, json.JSONDecodeError) as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2
    if problems:
        for problem in problems:
            print(f"error: {problem}", file=sys.stderr)
        return 1
    print("release preflight ok")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
