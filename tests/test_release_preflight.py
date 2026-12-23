"""The release preflight script checks versions and changelog rules before a tag is pushed."""

from __future__ import annotations

import json
import subprocess
import sys
from pathlib import Path

SCRIPT = Path(__file__).parent.parent / "scripts" / "check_release.py"


def _write(root: Path, version: str, changelog: str, package_version: str | None = None) -> None:
    (root / "typescript").mkdir(parents=True, exist_ok=True)
    (root / "Cargo.toml").write_text(
        f"""[workspace.package]
version = "{version}"

[workspace.dependencies]
jackline-core = {{ version = "={version}", path = "crates/jackline-core" }}
"""
    )
    (root / "typescript" / "package.json").write_text(json.dumps({"version": package_version or version}))
    (root / "CHANGELOG.md").write_text(changelog)


def _run(root: Path, version: str | None = None) -> subprocess.CompletedProcess[str]:
    args = [sys.executable, str(SCRIPT), "--root", str(root)]
    if version is not None:
        args += ["--version", version]
    return subprocess.run(args, capture_output=True, text=True)


def test_valid_pre_1_release_passes(tmp_path):
    changelog = """# Changelog

## [Unreleased]

## [0.9.0] - 2026-12-23

### Added

- Something.
"""
    _write(tmp_path, "0.9.0", changelog)
    out = _run(tmp_path, "0.9.0")
    assert out.returncode == 0, out.stderr
    assert "release preflight ok" in out.stdout


def test_version_mismatch_or_missing_section_fails(tmp_path):
    changelog = """## [Unreleased]

## [0.9.0] - 2026-12-23

### Added

- Something.
"""
    _write(tmp_path, "0.9.0", changelog, package_version="0.9.1")
    out = _run(tmp_path, "0.9.0")
    assert out.returncode == 1 and "package.json" in out.stderr
    _write(tmp_path, "0.9.0", changelog)
    out = _run(tmp_path, "0.9.1")
    assert out.returncode == 1 and "doesn't match Cargo.toml" in out.stderr
    _write(tmp_path, "0.9.1", changelog)
    out = _run(tmp_path, "0.9.1")
    assert out.returncode == 1 and "no [0.9.1] release section" in out.stderr


def test_unreleased_entries_must_be_empty_on_a_release(tmp_path):
    changelog = """## [Unreleased]

### Added

- Pending change.

## [0.9.0] - 2026-12-23

### Added

- Something.
"""
    _write(tmp_path, "0.9.0", changelog)
    out = _run(tmp_path, "0.9.0")
    assert out.returncode == 1 and "Unreleased" in out.stderr


def test_1_0_refuses_breaking_entries_in_the_previous_two_minors(tmp_path):
    changelog = """## [Unreleased]

## [1.0.0] - 2027-01-01

### Added

- Stable.

## [0.9.0] - 2026-12-23

### Breaking

- Removed something.

## [0.8.1] - 2026-12-21

### Fixed

- Bug.

## [0.8.0] - 2026-12-20

### Fixed

- Older fix.

## [0.7.0] - 2026-12-19

### Breaking

- Long-ago change.
"""
    _write(tmp_path, "1.0.0", changelog)
    out = _run(tmp_path, "1.0.0")
    assert out.returncode == 1 and "0.9.0 has one" in out.stderr
    # A Breaking entry in the second previous minor is still too recent.
    changelog = changelog.replace(
        "## [0.9.0] - 2026-12-23\n\n### Breaking\n\n- Removed something.",
        "## [0.9.0] - 2026-12-23\n\n### Fixed\n\n- Fix.",
    )
    changelog = changelog.replace(
        "## [0.8.0] - 2026-12-20\n\n### Fixed\n\n- Older fix.",
        "## [0.8.0] - 2026-12-20\n\n### Breaking\n\n- Too recent.",
    )
    _write(tmp_path, "1.0.0", changelog)
    out = _run(tmp_path, "1.0.0")
    assert out.returncode == 1 and "0.8.0 has one" in out.stderr
    # Breaking in 0.7.0 is outside the two previous minors and allowed.
    changelog = changelog.replace(
        "## [0.8.0] - 2026-12-20\n\n### Breaking\n\n- Too recent.",
        "## [0.8.0] - 2026-12-20\n\n### Fixed\n\n- Older fix.",
    )
    _write(tmp_path, "1.0.0", changelog)
    out = _run(tmp_path, "1.0.0")
    assert out.returncode == 0, out.stderr
