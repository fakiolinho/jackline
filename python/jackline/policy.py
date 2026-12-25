"""Labels, policies and capability constraints (spec G3, G4).

Everything here builds plain data that the Rust kernel enforces. Policies are
declarative, so they can be exported for review and loaded back identically.
"""

from __future__ import annotations

import json
from collections.abc import Iterable
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, ClassVar, Literal

__all__ = [
    "LabelSpec",
    "Policy",
    "approve_if_untrusted",
    "at_least",
    "at_most",
    "block_source",
    "document",
    "equals",
    "fields",
    "no_flow",
    "one_of",
    "prefix",
    "readers",
    "requires_trusted",
    "source_tag",
    "trusted",
    "untrusted",
]


# ---------------------------------------------------------------- readers and labels


class readers:
    """Who may receive a value."""

    public: ClassVar[dict[str, Any]] = {"kind": "public"}
    private: ClassVar[dict[str, Any]] = {"kind": "only", "principals": []}

    @staticmethod
    def only(*principals: str) -> dict[str, Any]:
        return {"kind": "only", "principals": sorted(set(principals))}


def _label(integrity: str, readers_: dict[str, Any], tags: Iterable[str]) -> dict[str, Any]:
    return {"integrity": integrity, "readers": readers_, "tags": sorted(set(tags)), "sources": []}


@dataclass(frozen=True)
class LabelSpec:
    """What a tool declares about its output. Trusted configuration (spec N10)."""

    base: dict[str, Any]
    fields: dict[str, dict[str, Any]] = field(default_factory=dict)
    independent_of_args: bool = False

    def to_kernel(self) -> dict[str, Any]:
        return {"base": self.base, "fields": self.fields, "independent_of_args": self.independent_of_args}


def trusted(
    readers: dict[str, Any] = readers.public, tags: Iterable[str] = (), independent_of_args: bool = False
) -> LabelSpec:
    """Output the agent may act on: from your own systems, or a verifier.

    A result is never more trusted than the call that produced it: if the tool
    is called with untrusted arguments, its result is untrusted too. Set
    ``independent_of_args=True`` only for tools whose answer is reliable
    whatever input they get, such as a check that an order belongs to a customer.
    """
    return LabelSpec(_label("trusted", readers, tags), independent_of_args=independent_of_args)


def untrusted(readers: dict[str, Any] = readers.private, tags: Iterable[str] = ()) -> LabelSpec:
    """Output from the outside world. The default for every tool."""
    return LabelSpec(_label("untrusted", readers, tags))


def source_tag(source: str) -> str:
    """Normalize a document provenance source name to the tag ``source:<name>``.

    Source names are labels, not instructions: keep them short, printable and
    free of quotes/control characters. Glob wildcards (for example ``web*``)
    are allowed for policy block patterns.
    """
    if not isinstance(source, str):
        raise ValueError("document source must be a string")
    name = source.strip()
    if name.startswith("source:"):
        name = name[len("source:") :]
    name = name.strip()
    if not name or len(name) > 128 or any(ord(c) < 33 or c in ',"' for c in name):
        raise ValueError("document source must be 1..128 printable characters without spaces, quotes or commas")
    return f"source:{name}"


def document(
    source: str,
    *,
    trust: Literal["trusted", "untrusted"] = "untrusted",
    readers: dict[str, Any] | None = None,
    tags: Iterable[str] = (),
    independent_of_args: bool = False,
) -> LabelSpec:
    """Label a retrieved document with its provenance and trust level.

    Use this as a tool's ``output=`` label, for example
    ``@jl.tool(effect="read_only", output=jl.document("wiki.internal", trust="trusted"))``.
    Every label carries the normalized tag ``source:<source>`` so ``no_flow``
    rules (or :func:`block_source`) can constrain where documents from a given
    source may flow. Allowed/internal sources can be marked ``trusted`` while
    arbitrary web/external sources stay ``untrusted``; decide trust in trusted
    code, never from text in the document or model output.
    """
    tag = source_tag(source)
    all_tags = [tag, *[str(t) for t in tags if str(t).strip()]]
    if trust == "trusted":
        return trusted(
            readers if readers is not None else globals()["readers"].public,
            tags=all_tags,
            independent_of_args=independent_of_args,
        )
    if trust == "untrusted":
        return untrusted(
            readers if readers is not None else globals()["readers"].private,
            tags=all_tags,
        )
    raise ValueError("document trust must be 'trusted' or 'untrusted'")


def block_source(
    source: str,
    into: list[str],
    destination: str | None = None,
) -> dict[str, Any]:
    """Build a ``no_flow`` rule blocking a source's tagged data from selectors.

    Example: ``jl.block_source("public-web", into=["send_email.*", "http_post.*"])``.
    ``source`` may be a wildcard pattern (``"source:"`` is accepted/optional).
    """
    tag = source_tag(source)
    if not isinstance(into, list) or not into or not all(isinstance(x, str) and x for x in into):
        raise ValueError("block_source needs a non-empty list of tool.arg selectors")
    return no_flow(tag, into, destination)


def fields(default: LabelSpec | None = None, **per_field: LabelSpec) -> LabelSpec:
    """Different labels for different top-level fields of a structured result,
    e.g. ``fields(customer_id=trusted(), body=untrusted())``."""
    base = default or untrusted()
    return LabelSpec(base.base, {k: v.base for k, v in per_field.items()}, base.independent_of_args)


# ---------------------------------------------------------------- policies


def requires_trusted(
    *tools: str,
    args: list[str] | None = None,
    otherwise: Literal["refuse", "approve"] = "refuse",
    allow_untrusted_typed: bool = False,
) -> dict[str, Any]:
    """These tools may only be called from a trusted context. With ``args``,
    those arguments must come from trusted data instead.

    ``otherwise="approve"`` asks a human instead of refusing, through the
    run's ``approver``. Without an approver, the call is refused with
    ``ApprovalRequired``.

    ``allow_untrusted_typed=True`` also accepts fields produced by quarantined
    extraction (``run.extract``) whose labels are ``untrusted_typed``. Raw
    ``untrusted`` data is still refused.
    Tool names may use ``*`` wildcards.
    """
    rule: dict[str, Any] = {
        "rule": "requires_trusted",
        "tools": list(tools),
        "args": args,
        "otherwise": otherwise,
    }
    if allow_untrusted_typed:
        rule["allow_untrusted_typed"] = True
    return rule


def no_flow(tags: str, into: list[str], destination: str | None = None) -> dict[str, Any]:
    """Values tagged ``tags`` (wildcards allowed, e.g. ``secret:*``) may not
    flow into these ``tool.arg`` selectors, unless the value of the
    ``destination`` argument is one of the value's permitted readers."""
    return {"rule": "no_flow", "tags": tags, "into": list(into), "destination_arg": destination}


def approve_if_untrusted(*tools: str) -> dict[str, Any]:
    """Calls to these tools from an untrusted context need a human's approval."""
    return {"rule": "approve_if_untrusted", "tools": list(tools)}


@dataclass
class Policy:
    """A list of rules, evaluated by the kernel on every tool call.

    Every rule is checked and the strictest outcome wins: refuse, then ask for
    approval, then allow.
    """

    rules: list[dict[str, Any]] = field(default_factory=list)

    def to_dict(self) -> dict[str, Any]:
        return {"rules": self.rules}

    def export(self, path: str | Path) -> None:
        """Write the policy for review. ``.yaml``/``.yml`` uses PyYAML if it is
        installed; otherwise the file is JSON (which is also valid YAML)."""
        path = Path(path)
        if path.suffix in (".yaml", ".yml"):
            try:
                import yaml  # type: ignore[import-untyped]

                path.write_text(yaml.safe_dump(self.to_dict(), sort_keys=False))
                return
            except ImportError:
                pass
        path.write_text(json.dumps(self.to_dict(), indent=2) + "\n")

    @classmethod
    def load(cls, path: str | Path) -> Policy:
        file = Path(path)
        text = file.read_text()
        if file.suffix.lower() == ".toml":
            from .gateway_config import load as load_gateway_config

            return load_gateway_config(file).policy
        try:
            data = json.loads(text)
        except json.JSONDecodeError:
            import yaml  # type: ignore[import-untyped]

            data = yaml.safe_load(text)
        return cls(list(data.get("rules", [])))


# ---------------------------------------------------------------- capability constraints


def at_most(value: float) -> dict[str, Any]:
    return {"op": "at_most", "value": value}


def at_least(value: float) -> dict[str, Any]:
    return {"op": "at_least", "value": value}


def one_of(values: Iterable[Any]) -> dict[str, Any]:
    return {"op": "one_of", "values": list(values)}


def equals(value: Any) -> dict[str, Any]:
    return {"op": "equals", "value": value}


def prefix(value: str) -> dict[str, Any]:
    return {"op": "prefix", "value": value}
