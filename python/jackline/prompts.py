"""Versioned prompt registry with tags and dataset prompt playground.

Prompts are stored in a JSON file as append-only versions. Each save creates a
new version (`v1`, `v2`, ...) with a content hash; tags map names such as
`production` or `staging` to a version. Rendering replaces `{{variable}}`
placeholders and fails closed on missing variables or malformed templates.
"""

from __future__ import annotations

import hashlib
import json
import os
import re
import tempfile
import time
from pathlib import Path
from typing import Any

from ._filelock import file_lock

__all__ = [
    "compare_prompts",
    "list_prompts",
    "load",
    "register",
    "render",
    "resolve",
    "tag",
]

_NAME_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9_.:-]{0,127}$")
_TAG_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9_.-]{0,63}$")
_VAR_RE = re.compile(r"\{\{\s*([A-Za-z_][A-Za-z0-9_]*)\s*\}\}")


def _clean_name(name: Any, what: str = "prompt name") -> str:
    if not isinstance(name, str) or not _NAME_RE.fullmatch(name):
        raise ValueError(f"{what} must match {_NAME_RE.pattern}")
    return name


def _clean_tag(value: Any) -> str:
    if not isinstance(value, str) or not _TAG_RE.fullmatch(value):
        raise ValueError(f"prompt tag must match {_TAG_RE.pattern}")
    return value


def _clean_template(template: Any) -> str:
    if not isinstance(template, str) or not template.strip():
        raise ValueError("prompt template must be a non-empty string")
    if len(template) > 200_000:
        raise ValueError("prompt template is too large")
    return template


def _template_hash(template: str) -> str:
    return hashlib.sha256(template.encode("utf-8")).hexdigest()


def _lock_path(path: Path) -> Path:
    return path.with_suffix(path.suffix + ".lock")


def _empty() -> dict[str, Any]:
    return {"type": "jackline-prompts/1", "prompts": {}}


def load(path: str | Path) -> dict[str, Any]:
    file = Path(path)
    if not file.is_file():
        return _empty()
    try:
        data = json.loads(file.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        raise ValueError(f"can't read prompt store `{file}`: {exc}") from None
    if not isinstance(data, dict) or data.get("type") != "jackline-prompts/1":
        raise ValueError(f"`{file}` is not a jackline-prompts/1 store")
    prompts = data.get("prompts")
    if not isinstance(prompts, dict):
        raise ValueError("prompt store is missing its prompts map")
    for name, entry in prompts.items():
        _clean_name(name)
        if not isinstance(entry, dict) or not isinstance(entry.get("versions"), list):
            raise ValueError(f"prompt `{name}` has no versions list")
        if not isinstance(entry.get("tags"), dict):
            raise ValueError(f"prompt `{name}` has no tags map")
    return data


def _save(path: Path, data: dict[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, temp = tempfile.mkstemp(prefix=path.name + ".", dir=str(path.parent))
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            json.dump(data, fh, indent=2, ensure_ascii=False)
            fh.write("\n")
        os.replace(temp, path)
    finally:
        try:
            os.unlink(temp)
        except OSError:
            pass


def _find_version(entry: dict[str, Any], name: str, selector: str) -> dict[str, Any]:
    versions = entry.get("versions", [])
    for version in versions:
        if version.get("id") == selector or version.get("number") == selector:
            return version
    if selector.isdigit():
        wanted = f"v{selector}"
        for version in versions:
            if version.get("id") == wanted:
                return version
    raise ValueError(f"unknown version `{selector}` for prompt `{name}`")


def register(
    path: str | Path,
    name: str,
    template: str,
    *,
    tags: list[str] | tuple[str, ...] = (),
    note: str = "",
    author: str = "local",
) -> dict[str, Any]:
    """Append a new prompt version and optionally point tags at it."""
    name = _clean_name(name)
    template = _clean_template(template)
    tag_names = [_clean_tag(t) for t in tags]
    if not isinstance(note, str) or len(note) > 2000:
        raise ValueError("prompt note must be a string up to 2000 characters")
    author_name = (author or "local").strip()[:128] or "local"
    file = Path(path)
    with file_lock(_lock_path(file)):
        data = load(file)
        entry = data["prompts"].setdefault(name, {"versions": [], "tags": {}})
        next_number = len(entry["versions"]) + 1
        record = {
            "id": f"v{next_number}",
            "number": f"v{next_number}",
            "template": template,
            "content_sha256": _template_hash(template),
            "tags": [],
            "note": note,
            "author": author_name,
            "created_at_ms": int(time.time() * 1000),
        }
        entry["versions"].append(record)
        for t in tag_names:
            entry["tags"][t] = record["id"]
            record["tags"].append(t)
        _save(file, data)
        return record


def tag(path: str | Path, name: str, version: str, value: str) -> dict[str, Any]:
    """Point a tag (for example `production`) at an existing version."""
    name = _clean_name(name)
    value = _clean_tag(value)
    file = Path(path)
    with file_lock(_lock_path(file)):
        data = load(file)
        entry = data["prompts"].get(name)
        if entry is None:
            raise ValueError(f"no prompt named `{name}`")
        record = _find_version(entry, name, version)
        for old_version in entry["versions"]:
            if value in (old_version.get("tags") or []):
                old_version["tags"] = [t for t in old_version["tags"] if t != value]
        if value not in record["tags"]:
            record["tags"].append(value)
        entry["tags"][value] = record["id"]
        _save(file, data)
        return {"name": name, "tag": value, "version": record["id"], "content_sha256": record["content_sha256"]}


def resolve(
    path: str | Path,
    name: str,
    *,
    tag: str | None = None,
    version: str | None = None,
) -> dict[str, Any]:
    """Resolve a prompt by version, tag, or latest (default tag `production` if present)."""
    name = _clean_name(name)
    if tag is not None and version is not None:
        raise ValueError("choose either tag or version, not both")
    data = load(path)
    entry = data["prompts"].get(name)
    if entry is None:
        raise ValueError(f"no prompt named `{name}`")
    versions = entry.get("versions") or []
    if not versions:
        raise ValueError(f"prompt `{name}` has no versions")
    if version is not None:
        record = _find_version(entry, name, version)
    elif tag is not None:
        tag = _clean_tag(tag)
        target = entry["tags"].get(tag)
        if target is None:
            raise ValueError(f"prompt `{name}` has no tag `{tag}`")
        record = _find_version(entry, name, target)
    elif "production" in entry["tags"]:
        record = _find_version(entry, name, entry["tags"]["production"])
    else:
        record = versions[-1]
    return {"name": name, "version": record["id"], **record}


def list_prompts(path: str | Path, name: str | None = None) -> dict[str, Any]:
    data = load(path)
    prompts = data["prompts"]
    if name is not None:
        name = _clean_name(name)
        if name not in prompts:
            raise ValueError(f"no prompt named `{name}`")
        prompts = {name: prompts[name]}
    out = {}
    for prompt_name, entry in sorted(prompts.items()):
        out[prompt_name] = {
            "versions": [
                {
                    "id": v.get("id"),
                    "content_sha256": v.get("content_sha256"),
                    "tags": list(v.get("tags") or []),
                    "note": v.get("note", ""),
                    "author": v.get("author", "local"),
                    "created_at_ms": v.get("created_at_ms"),
                }
                for v in entry.get("versions", [])
            ],
            "tags": dict(entry.get("tags") or {}),
            "latest": entry["versions"][-1]["id"] if entry.get("versions") else None,
        }
    return {"type": "jackline-prompts-list/1", "prompts": out}


def render(template: str, variables: dict[str, Any] | None = None, *, strict: bool = True) -> str:
    """Render `{{name}}` placeholders from variables.

    With `strict=True` (default), placeholders without a supplied variable are
    an error instead of being left literal; this prevents silently sending an
    unrendered prompt.
    """
    if not isinstance(template, str):
        raise ValueError("template must be a string")
    values = dict(variables or {})

    def replace(match: re.Match[str]) -> str:
        key = match.group(1)
        if key not in values:
            if strict:
                raise ValueError(f"missing prompt variable `{key}`")
            return match.group(0)
        value = values[key]
        return value if isinstance(value, str) else json.dumps(value, ensure_ascii=False, default=str)

    return _VAR_RE.sub(replace, template)


def _load_cases_for_prompt(dataset: str | Path) -> tuple[str, list[dict[str, Any]]]:
    from . import evals

    try:
        loaded = evals.load_dataset(dataset)
        return loaded["name"], list(loaded["cases"])
    except ValueError:
        name, cases = evals.load_cases(dataset)
        return name, cases


def compare_prompts(
    prompt_specs: list[dict[str, Any]],
    models: dict[str, Any],
    dataset: str | Path,
    *,
    journal: Any = "jackline.db",
    budget_usd: float = 0.25,
) -> dict[str, Any]:
    """Run prompt versions (and models) over dataset cases.

    `prompt_specs` entries have `name`, `template`, `version`, and optional
    `tags`. Variables available to templates: `run_id`, `case_json`,
    `expect_json`, `value`, and `annotation_json`. Useful for a side-by-side
    prompt playground over golden/holdout datasets without special tooling.
    """
    from . import evals
    from . import journal as _journal
    from ._run import Budget, start, system, user

    if not prompt_specs:
        raise ValueError("compare_prompts needs at least one prompt spec")
    if not models:
        raise ValueError("compare_prompts needs at least one model")
    if budget_usd <= 0:
        raise ValueError("budget_usd must be positive")
    dataset_name, cases = _load_cases_for_prompt(dataset)
    results: dict[str, Any] = {}
    for spec in prompt_specs:
        if not isinstance(spec, dict) or not isinstance(spec.get("template"), str):
            raise ValueError("each prompt spec needs a template")
        label = str(spec.get("label") or f"{spec.get('name', 'prompt')}@{spec.get('version', 'latest')}")
        prompt_results: list[dict[str, Any]] = []
        for case in cases:
            case_id = str(case.get("id") or case.get("run_id"))
            values: dict[str, Any] = {
                "run_id": str(case.get("run_id")),
                "case_json": json.dumps(case, ensure_ascii=False, sort_keys=True),
                "expect_json": json.dumps(case.get("expect") or {}, ensure_ascii=False, sort_keys=True),
                "annotation_json": json.dumps(case.get("annotation") or {}, ensure_ascii=False, sort_keys=True),
            }
            try:
                snap = evals._run_snapshot(str(case.get("run_id")), journal)
                values["value"] = evals._json_text(snap.get("value"))
                values["status"] = snap.get("status")
            except Exception as exc:
                prompt_results.append({"case": case_id, "outputs": {}, "error": f"{type(exc).__name__}: {exc}"})
                continue
            try:
                rendered = render(spec["template"], values)
            except ValueError as exc:
                prompt_results.append({"case": case_id, "outputs": {}, "error": str(exc)})
                continue
            outputs: dict[str, Any] = {}
            for model_label, model in models.items():

                async def agent(run: Any, rendered: str = rendered, model: Any = model) -> str:
                    handle = await run.llm(
                        model, [system("Follow the prompt using the provided inputs."), user(rendered)]
                    )
                    value = run.reveal(handle)
                    if isinstance(value, dict):
                        return str(value.get("text") or "")
                    return str(value or "")

                result = evals._run_sync(
                    lambda: start(
                        agent,
                        journal=_journal.memory(),
                        budget=Budget(usd=budget_usd, minutes=2, steps=2),
                    )
                )
                outputs[model_label] = {
                    "status": result.status,
                    "output": result.value,
                    "error": None if result.error is None else f"{type(result.error).__name__}: {result.error}",
                    "spent": result.spent,
                }
            prompt_results.append({"case": case_id, "inputs": values, "rendered": rendered, "outputs": outputs})
        results[label] = {
            "name": spec.get("name"),
            "version": spec.get("version"),
            "tags": spec.get("tags") or [],
            "cases": prompt_results,
        }
    return {
        "type": "jackline-prompt-playground/1",
        "dataset": {"name": dataset_name, "cases": len(cases)},
        "models": list(models),
        "prompts": results,
    }
