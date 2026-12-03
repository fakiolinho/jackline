"""Build a pip-compatible package index (PEP 503) from the repo's GitHub Releases.

GitHub Packages has no Python registry, so Jackline's wheels are attached to
GitHub Releases and this script writes a static "simple" index that points at
them. It's published with the docs site, so users can run:

    pip install jackline --index-url https://fakiolinho.github.io/jackline/simple/

Every link carries the file's sha256, so pip checks each download.

    python scripts/build_index.py --repo fakiolinho/jackline --out site/simple

Needs a token in GITHUB_TOKEN (or GH_TOKEN) to avoid API rate limits.
Uses only the standard library.
"""

from __future__ import annotations

import argparse
import hashlib
import html
import json
import os
import re
import urllib.request
from pathlib import Path

PROJECT = "jackline"
REQUIRES_PYTHON = ">=3.11"
API = "https://api.github.com"


def _get(url: str, token: str | None, accept: str = "application/vnd.github+json") -> bytes:
    req = urllib.request.Request(url, headers={"Accept": accept, "User-Agent": "jackline-index-builder"})
    if token:
        req.add_header("Authorization", f"Bearer {token}")
    with urllib.request.urlopen(req, timeout=60) as resp:
        return resp.read()


def releases(repo: str, token: str | None) -> list[dict]:
    out, page = [], 1
    while True:
        batch = json.loads(_get(f"{API}/repos/{repo}/releases?per_page=100&page={page}", token))
        if not batch:
            return out
        out += [r for r in batch if not r.get("draft")]
        page += 1


def sha256_of(asset: dict, token: str | None) -> str:
    digest = asset.get("digest") or ""
    if digest.startswith("sha256:"):
        return digest.split(":", 1)[1]
    # Older assets have no digest in the API: download and hash.
    data = _get(asset["url"], token, accept="application/octet-stream")
    return hashlib.sha256(data).hexdigest()


def is_python_dist(name: str) -> bool:
    """A wheel or Jackline's source archive (`jackline-0.2.0.tar.gz`), not the
    other release files such as `jackline-gateway-0.2.0-<target>.tar.gz`."""
    if name.endswith(".whl"):
        return name.startswith(f"{PROJECT}-")
    return re.fullmatch(rf"{PROJECT}-\d[^-/]*\.tar\.gz", name) is not None


def build(repo: str, out: Path, token: str | None) -> int:
    files = []
    for rel in releases(repo, token):
        for asset in rel.get("assets", []):
            name = asset["name"]
            if not is_python_dist(name):
                continue
            files.append((name, asset["browser_download_url"], sha256_of(asset, token)))
    write_index(out, files)
    return len(files)


def write_index(out: Path, files: list[tuple[str, str, str]]) -> None:
    """Write the index for (filename, url, sha256) entries."""
    files = sorted(files)
    pkg = out / PROJECT
    pkg.mkdir(parents=True, exist_ok=True)
    rp = html.escape(REQUIRES_PYTHON)
    links = "\n".join(
        f'    <a href="{html.escape(url)}#sha256={sha}" data-requires-python="{rp}">{html.escape(name)}</a><br>'
        for name, url, sha in files
    )
    (pkg / "index.html").write_text(
        f'<!DOCTYPE html>\n<html>\n  <head><meta name="pypi:repository-version" content="1.0">'
        f"<title>Links for {PROJECT}</title></head>\n  <body>\n    <h1>Links for {PROJECT}</h1>\n{links}\n  </body>\n</html>\n"
    )
    (out / "index.html").write_text(
        f'<!DOCTYPE html>\n<html>\n  <head><meta name="pypi:repository-version" content="1.0">'
        f"<title>Simple index</title></head>\n  <body>\n"
        f'    <a href="{PROJECT}/">{PROJECT}</a>\n  </body>\n</html>\n'
    )


if __name__ == "__main__":
    p = argparse.ArgumentParser()
    p.add_argument("--repo", default=os.environ.get("GITHUB_REPOSITORY", "fakiolinho/jackline"))
    p.add_argument("--out", type=Path, default=Path("site/simple"))
    a = p.parse_args()
    n = build(a.repo, a.out, os.environ.get("GITHUB_TOKEN") or os.environ.get("GH_TOKEN"))
    print(f"wrote {a.out}/ with {n} files")
