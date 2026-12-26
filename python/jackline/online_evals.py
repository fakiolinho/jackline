"""Online eval guardrails over live journals.

Watches finished runs in a journal, samples them according to rule settings,
runs code checks and/or a budgeted judge out of band, records results as JSONL
and optionally posts signed quality alerts to a webhook. It never executes the
agent or changes a recorded run.
"""

from __future__ import annotations

import hashlib
import hmac
import json
import time
import urllib.request
from collections.abc import Callable
from pathlib import Path
from typing import Any

from . import evals as _evals
from . import journal as _journal
from ._filelock import file_lock
from .errors import Divergence, JacklineError

__all__ = ["load_rules", "run_once"]

_RECORD_TYPE = "jackline.online_eval/1"
_WHEN_KEYS = {
    "status",
    "refused",
    "tools_include",
    "tools_exclude",
    "min_effects",
    "max_effects",
    "min_cost_usd",
    "max_cost_usd",
}


def _now_ms() -> int:
    return int(time.time() * 1000)


def _as_bool(value: Any, name: str) -> bool:
    if not isinstance(value, bool):
        raise ValueError(f"{name} must be true or false")
    return value


def _as_number(value: Any, name: str) -> float:
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        raise ValueError(f"{name} must be a number")
    return float(value)


def load_rules(path: str | Path) -> dict[str, Any]:
    """Load and validate an online-eval rules JSON file."""
    try:
        raw = json.loads(Path(path).read_text(encoding="utf-8"))
    except json.JSONDecodeError as exc:
        raise ValueError(f"online-eval rules aren't valid JSON: {exc}") from None
    return _normalize_rules(raw)


def _normalize_rules(raw: Any) -> dict[str, Any]:
    if not isinstance(raw, dict):
        raise ValueError("online-eval rules must be a JSON object with a `rules` list")
    rules_raw = raw.get("rules")
    if not isinstance(rules_raw, list) or not rules_raw:
        raise ValueError("online-eval rules need a non-empty `rules` list")
    name = str(raw.get("name") or "online-evals").strip() or "online-evals"
    alerts_raw = raw.get("alerts") or {}
    if not isinstance(alerts_raw, dict):
        raise ValueError("online-eval `alerts` must be an object")
    alert_window = int(_as_number(alerts_raw.get("window", 20), "alerts.window"))
    alert_min_samples = int(_as_number(alerts_raw.get("min_samples", 5), "alerts.min_samples"))
    alert_max_rate = _as_number(alerts_raw.get("max_failure_rate", 0.25), "alerts.max_failure_rate")
    if alert_window < 1:
        raise ValueError("alerts.window must be at least 1")
    if alert_min_samples < 1:
        raise ValueError("alerts.min_samples must be at least 1")
    if not 0.0 <= alert_max_rate <= 1.0:
        raise ValueError("alerts.max_failure_rate must be between 0 and 1")
    on_failure_default = _as_bool(alerts_raw.get("on_failure", True), "alerts.on_failure")

    rules: list[dict[str, Any]] = []
    seen: set[str] = set()
    for index, raw_rule in enumerate(rules_raw):
        if not isinstance(raw_rule, dict):
            raise ValueError(f"rule {index} must be an object")
        rule_id = str(raw_rule.get("id") or f"rule-{index + 1}").strip()
        if not rule_id or len(rule_id) > 128 or any(ord(c) < 32 for c in rule_id):
            raise ValueError(f"rule {index} id must be 1..128 printable characters")
        if rule_id in seen:
            raise ValueError(f"duplicate online-eval rule id `{rule_id}`")
        seen.add(rule_id)
        sample_rate = _as_number(raw_rule.get("sample_rate", 1.0), f"rule {rule_id} sample_rate")
        if not 0.0 <= sample_rate <= 1.0:
            raise ValueError(f"rule {rule_id} sample_rate must be between 0 and 1")
        when = raw_rule.get("when") or {}
        expect = raw_rule.get("expect") or {}
        if not isinstance(when, dict):
            raise ValueError(f"rule {rule_id} `when` must be an object")
        if not isinstance(expect, dict) or not expect:
            raise ValueError(f"rule {rule_id} needs a non-empty `expect` object")
        unknown_when = set(when) - _WHEN_KEYS
        if unknown_when:
            raise ValueError(f"rule {rule_id} has unknown `when` fields: {', '.join(sorted(unknown_when))}")
        if "status" in when:
            status = when["status"]
            if isinstance(status, str):
                when["status"] = [status]
            elif not isinstance(status, list) or not all(isinstance(s, str) for s in status):
                raise ValueError(f"rule {rule_id} when.status must be a string or list of strings")
        for key in ("refused",):
            if key in when:
                when[key] = _as_bool(when[key], f"rule {rule_id} when.{key}")
        for key in ("tools_include", "tools_exclude"):
            if key in when and (not isinstance(when[key], list) or not all(isinstance(t, str) for t in when[key])):
                raise ValueError(f"rule {rule_id} when.{key} must be a list of strings")
        for key in ("min_effects", "max_effects"):
            if key in when:
                when[key] = int(_as_number(when[key], f"rule {rule_id} when.{key}"))
        for key in ("min_cost_usd", "max_cost_usd"):
            if key in when:
                when[key] = _as_number(when[key], f"rule {rule_id} when.{key}")
        rules.append(
            {
                "id": rule_id,
                "sample_rate": sample_rate,
                "when": when,
                "expect": expect,
                "judge": _as_bool(raw_rule.get("judge", True), f"rule {rule_id} judge"),
                "alert_on_failure": _as_bool(
                    raw_rule.get("alert_on_failure", on_failure_default),
                    f"rule {rule_id} alert_on_failure",
                ),
            }
        )
    return {
        "name": name,
        "rules": rules,
        "alerts": {
            "on_failure": on_failure_default,
            "window": alert_window,
            "min_samples": alert_min_samples,
            "max_failure_rate": alert_max_rate,
        },
    }


def _sample_decision(rule_set: str, rule_id: str, run_id: str, rate: float) -> bool:
    if rate <= 0.0:
        return False
    if rate >= 1.0:
        return True
    digest = hashlib.sha256(f"{rule_set}\0{rule_id}\0{run_id}".encode()).digest()
    fraction = int.from_bytes(digest[:8], "big") / float(1 << 64)
    return fraction < rate


def _matches_when(snapshot: dict[str, Any], when: dict[str, Any]) -> bool:
    if not when:
        return True
    if "status" in when and snapshot.get("status") not in when["status"]:
        return False
    if "refused" in when and bool(snapshot.get("refused")) != when["refused"]:
        return False
    tools = list(snapshot.get("tools") or [])
    if "tools_include" in when and any(t not in tools for t in when["tools_include"]):
        return False
    if "tools_exclude" in when and any(t in tools for t in when["tools_exclude"]):
        return False
    effects = int(snapshot.get("effects") or 0)
    if "min_effects" in when and effects < when["min_effects"]:
        return False
    if "max_effects" in when and effects > when["max_effects"]:
        return False
    usd_micros = snapshot.get("usd_micros")
    if "min_cost_usd" in when:
        if usd_micros is None or usd_micros < round(when["min_cost_usd"] * 1_000_000):
            return False
    if "max_cost_usd" in when:
        if usd_micros is None or usd_micros > round(when["max_cost_usd"] * 1_000_000):
            return False
    return True


def _read_records(path: Path | None) -> list[dict[str, Any]]:
    if path is None or not path.is_file():
        return []
    out: list[dict[str, Any]] = []
    for line in path.read_text(encoding="utf-8", errors="replace").splitlines():
        line = line.strip()
        if not line:
            continue
        try:
            record = json.loads(line)
        except json.JSONDecodeError:
            continue
        if isinstance(record, dict) and record.get("type") == _RECORD_TYPE:
            out.append(record)
    return out


def _append_record(path: Path | None, record: dict[str, Any]) -> None:
    if path is None:
        return
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("a", encoding="utf-8") as fh:
        fh.write(json.dumps(record, ensure_ascii=False, default=str) + "\n")


def _post_alert(url: str, secret: str | None, payload: dict[str, Any]) -> None:
    body = json.dumps(payload, ensure_ascii=False, separators=(",", ":"), default=str).encode("utf-8")
    headers = {"content-type": "application/json"}
    if secret:
        signature = hmac.new(secret.encode("utf-8"), body, hashlib.sha256).hexdigest()
        headers["x-jackline-signature"] = f"sha256={signature}"
    request = urllib.request.Request(url, data=body, headers=headers, method="POST")
    try:
        with urllib.request.urlopen(request, timeout=5):
            pass
    except Exception:
        # Alerts are best effort and never change eval results.
        pass


def _window(records: list[bool], size: int) -> list[bool]:
    return records[-size:] if size > 0 else []


def run_once(
    rules: dict[str, Any] | str | Path,
    *,
    journal: Any,
    out: str | Path | None = None,
    judge: Callable[..., Any] | None = None,
    alert_url: str | None = None,
    alert_secret: str | None = None,
    run_ids: list[str] | None = None,
) -> list[dict[str, Any]]:
    """Run one online-eval pass, serialized per output store.

    The lock covers reading existing records, judging and appending, so two
    workers can't both evaluate the same ``(rule_id, run_id)`` and double-spend
    judge budget or send duplicate alerts.
    """
    if out is None:
        return _run_once(
            rules,
            journal=journal,
            out=None,
            judge=judge,
            alert_url=alert_url,
            alert_secret=alert_secret,
            run_ids=run_ids,
        )
    out_path = Path(out)
    with file_lock(out_path.with_suffix(out_path.suffix + ".lock")):
        return _run_once(
            rules,
            journal=journal,
            out=out_path,
            judge=judge,
            alert_url=alert_url,
            alert_secret=alert_secret,
            run_ids=run_ids,
        )


def _run_once(
    rules: dict[str, Any] | str | Path,
    *,
    journal: Any,
    out: str | Path | None = None,
    judge: Callable[..., Any] | None = None,
    alert_url: str | None = None,
    alert_secret: str | None = None,
    run_ids: list[str] | None = None,
) -> list[dict[str, Any]]:
    """Evaluate new finished runs once and return the new online-eval records.

    Rules are loaded from a path or passed as the normalized dict returned by
    ``load_rules``. ``out`` is a JSONL result store; existing records there make
    evaluation idempotent per ``(rule_id, run_id)``. Results are returned even
    when ``out`` is omitted. ``judge`` is called only for rules with
    ``judge: true`` (the default) and is expected to be a callable accepted by
    ``jl.evals.run_eval`` (for example ``jl.evals.llm_judge(...)``).
    """
    spec = load_rules(rules) if isinstance(rules, (str, Path)) else _normalize_rules(rules)
    out_path = Path(out) if out is not None else None
    prior_records = _read_records(out_path)
    evaluated = {(str(r.get("rule_id")), str(r.get("run_id"))) for r in prior_records}
    history: dict[str, list[bool]] = {}
    for record in prior_records:
        history.setdefault(str(record.get("rule_id")), []).append(bool(record.get("passed")))
    alert_cfg = spec["alerts"]
    all_runs = list(run_ids) if run_ids is not None else list(_journal.runs(journal=journal))
    new_records: list[dict[str, Any]] = []
    for run_id in all_runs:
        if all((rule["id"], str(run_id)) in evaluated for rule in spec["rules"]):
            continue
        try:
            snapshot = _evals._run_snapshot(str(run_id), journal)
        except (JacklineError, Divergence):
            continue
        if snapshot.get("status") == "running":
            continue
        for rule in spec["rules"]:
            key = (rule["id"], str(run_id))
            if key in evaluated:
                continue
            if not _sample_decision(spec["name"], rule["id"], str(run_id), rule["sample_rate"]):
                continue
            if not _matches_when(snapshot, rule["when"]):
                continue
            case = {
                "id": f"{rule['id']}:{run_id}",
                "run_id": str(run_id),
                "expect": rule["expect"],
                "annotation": {"source": "online_eval", "rule_set": spec["name"], "rule_id": rule["id"]},
            }
            result = _evals.evaluate_case(case, journal=journal, judge=judge if rule["judge"] else None)
            at_ms = _now_ms()
            record = {
                "type": _RECORD_TYPE,
                "version": 1,
                "rule_set": spec["name"],
                "rule_id": rule["id"],
                "run_id": str(run_id),
                "at_ms": at_ms,
                **result,
            }
            record["id"] = case["id"]
            _append_record(out_path, record)
            evaluated.add(key)
            new_records.append(record)

            passed = bool(result.get("passed"))
            previous = history.setdefault(rule["id"], [])
            failed_checks = [str(c.get("name")) for c in result.get("checks", []) if not c.get("passed")]
            if not passed and rule["alert_on_failure"] and alert_url:
                _post_alert(
                    alert_url,
                    alert_secret,
                    {
                        "type": "jackline.alert",
                        "event": "quality_eval_failed",
                        "at_ms": at_ms,
                        "rule_set": spec["name"],
                        "rule_id": rule["id"],
                        "run_id": str(run_id),
                        "status": result.get("status"),
                        "failed_checks": failed_checks,
                    },
                )
            if alert_url:
                window = int(alert_cfg["window"])
                min_samples = int(alert_cfg["min_samples"])
                threshold = float(alert_cfg["max_failure_rate"])
                before = _window(previous, window)
                after = _window([*previous, passed], window)
                before_failed = sum(1 for ok in before if not ok)
                after_failed = sum(1 for ok in after if not ok)
                before_rate = before_failed / len(before) if before else 0.0
                after_rate = after_failed / len(after) if after else 0.0
                if len(before) >= min_samples and len(after) >= min_samples and before_rate <= threshold < after_rate:
                    _post_alert(
                        alert_url,
                        alert_secret,
                        {
                            "type": "jackline.alert",
                            "event": "quality_regression",
                            "at_ms": at_ms,
                            "rule_set": spec["name"],
                            "rule_id": rule["id"],
                            "run_id": str(run_id),
                            "samples": len(after),
                            "failed": after_failed,
                            "failure_rate": round(after_rate, 4),
                            "max_failure_rate": threshold,
                        },
                    )
            previous.append(passed)
    return new_records
