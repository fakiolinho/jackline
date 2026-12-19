"""Personal Agent Protocol (Poppy) adapter.

Poppy defines how a personal agent discovers a company, signs a user in, and
works through its APIs, website, and company agent. This module maps a
company's published scopes and ``scope_hints`` onto Jackline tools, labels,
policy and approvals; it does not implement Poppy's OAuth or Session JWTs, so
the caller keeps its Poppy session/client inside the tool handlers.

- every tool result is untrusted and tagged with its company;
- ``changes = "irreversible"`` or ``personal_data = true`` scopes ask a human
  when called from an untrusted context;
- tool effects follow ``changes`` (``none`` -> read_only, ``reversible`` ->
  idempotent, ``irreversible`` -> irreversible);
- advertised channel rules are checked when tools are registered
  (``web.disabled``, missing APIs/company agent, ``auth.disabled``).
"""

from __future__ import annotations

import inspect
import json
import re
from collections.abc import Callable, Mapping
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Literal

from ._run import EffectClass, EffectContext, Tool
from .policy import LabelSpec, Policy, readers, requires_trusted, untrusted

__all__ = ["Company", "Discovery", "ScopeHint", "policy", "tool_name"]

_VERSION = re.compile(r"^(\d+)\.(\d+)$")
_DOMAIN = re.compile(
    r"^[A-Za-z0-9]([A-Za-z0-9-]*[A-Za-z0-9])?(\.[A-Za-z0-9]([A-Za-z0-9-]*[A-Za-z0-9])?)+(:[1-9][0-9]{0,4})?$"
)
_HTTPS = re.compile(r"^https://[^\s/?#]+")
_SLUG = re.compile(r"[^A-Za-z0-9_]+")


@dataclass(frozen=True)
class ScopeHint:
    """What a Poppy scope allows, from ``poppy.json``'s ``auth.scope_hints``."""

    changes: Literal["none", "reversible", "irreversible"]
    personal_data: bool


@dataclass(frozen=True)
class AgentProtocol:
    type: str
    endpoint: str
    description: str
    access: str | None = None


@dataclass(frozen=True)
class Api:
    type: str
    url: str
    description: str


@dataclass(frozen=True)
class Discovery:
    """The parts of ``poppy.json`` a personal agent needs to route tools."""

    protocol_version: str
    name: str
    domain: str
    logo_uri: str | None = None
    issuer: str | None = None
    auth_disabled: bool = False
    scopes: dict[str, str] = field(default_factory=dict)
    scope_hints: dict[str, ScopeHint] = field(default_factory=dict)
    agent_protocols: tuple[AgentProtocol, ...] = ()
    apis: tuple[Api, ...] = ()
    web_present: bool = False
    web_disabled: bool = False
    web_unscoped: bool = False
    browser_session_endpoint: str | None = None
    tasks_endpoint: str | None = None
    extensions: dict[str, list[dict[str, Any]]] = field(default_factory=dict)
    raw: dict[str, Any] = field(default_factory=dict)

    @property
    def has_apis(self) -> bool:
        return bool(self.apis)

    @property
    def has_company_agent(self) -> bool:
        return bool(self.agent_protocols)

    @property
    def has_web(self) -> bool:
        return self.web_present and not self.web_disabled

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> Discovery:
        """Parse a ``poppy.json`` document, with the field checks a personal
        agent needs before trusting it (Poppy 1.0 section 3)."""
        if not isinstance(data, Mapping):
            raise ValueError("poppy.json must be a JSON object")
        raw = dict(data)
        version = raw.get("protocol_version")
        if not isinstance(version, str) or not _VERSION.match(version):
            raise ValueError("poppy.json: protocol_version must be major.minor, like '1.0'")
        major = int(version.split(".", 1)[0])
        if major != 1:
            raise ValueError(f"poppy.json: unsupported protocol_version {version!r}; this adapter implements 1.x")

        org = raw.get("organization")
        if not isinstance(org, Mapping):
            raise ValueError("poppy.json: organization is required")
        name = org.get("name")
        if not isinstance(name, str) or not name:
            raise ValueError("poppy.json: organization.name is required")
        domain = org.get("domain")
        if not isinstance(domain, str) or not _DOMAIN.match(domain):
            raise ValueError("poppy.json: organization.domain is missing or invalid")
        logo_uri = org.get("logo_uri")
        if logo_uri is not None:
            _check_https("organization.logo_uri", logo_uri)

        if not any(key in raw for key in ("agent", "apis", "web")):
            raise ValueError("poppy.json: at least one of agent, apis or web is required")

        auth = raw.get("auth")
        if auth is not None and not isinstance(auth, Mapping):
            raise ValueError("poppy.json: auth must be an object")
        auth = auth or {}
        issuer = auth.get("issuer")
        if issuer is not None:
            _check_https("auth.issuer", issuer)
        auth_disabled = auth.get("disabled", False)
        if not isinstance(auth_disabled, bool):
            raise ValueError("poppy.json: auth.disabled must be a boolean")
        scopes_raw = auth.get("scopes") or {}
        if not isinstance(scopes_raw, Mapping):
            raise ValueError("poppy.json: auth.scopes must be an object")
        scopes: dict[str, str] = {}
        for scope, description in scopes_raw.items():
            if not isinstance(scope, str) or not isinstance(description, str) or not description:
                raise ValueError("poppy.json: auth.scopes maps scope names to non-empty descriptions")
            scopes[scope] = description
        hints_raw = auth.get("scope_hints") or {}
        if not isinstance(hints_raw, Mapping):
            raise ValueError("poppy.json: auth.scope_hints must be an object")
        hints: dict[str, ScopeHint] = {}
        for scope, hint in hints_raw.items():
            if not isinstance(hint, Mapping):
                raise ValueError(f"poppy.json: scope_hints[{scope!r}] must be an object")
            changes = hint.get("changes")
            if changes not in ("none", "reversible", "irreversible"):
                raise ValueError(f"poppy.json: scope_hints[{scope!r}].changes is invalid")
            personal_data = hint.get("personal_data")
            if not isinstance(personal_data, bool):
                raise ValueError(f"poppy.json: scope_hints[{scope!r}].personal_data must be a boolean")
            hints[str(scope)] = ScopeHint(changes, personal_data)

        protocols: list[AgentProtocol] = []
        if "agent" in raw:
            agent = raw.get("agent")
            if not isinstance(agent, Mapping):
                raise ValueError("poppy.json: agent must be an object")
            entries = agent.get("protocols")
            if not isinstance(entries, list) or not entries:
                raise ValueError("poppy.json: agent.protocols must be a non-empty list")
            for entry in entries:
                if not isinstance(entry, Mapping):
                    raise ValueError("poppy.json: agent.protocols entries must be objects")
                ptype = entry.get("type")
                endpoint = entry.get("endpoint")
                description = entry.get("description")
                if not isinstance(ptype, str) or not ptype:
                    raise ValueError("poppy.json: agent.protocols[].type is required")
                _check_https("agent.protocols[].endpoint", endpoint)
                if not isinstance(description, str) or not description:
                    raise ValueError("poppy.json: agent.protocols[].description is required")
                access = entry.get("access")
                if access is not None and not isinstance(access, str):
                    raise ValueError("poppy.json: agent.protocols[].access must be a string")
                if access == "signed_in" and auth_disabled:
                    raise ValueError("poppy.json: auth.disabled conflicts with access = 'signed_in'")
                protocols.append(AgentProtocol(ptype, endpoint, description, access))

        apis: list[Api] = []
        if "apis" in raw:
            entries = raw.get("apis")
            if not isinstance(entries, list):
                raise ValueError("poppy.json: apis must be a list")
            for entry in entries:
                if not isinstance(entry, Mapping):
                    raise ValueError("poppy.json: apis entries must be objects")
                atype = entry.get("type")
                url = entry.get("url")
                description = entry.get("description")
                if not isinstance(atype, str) or not atype:
                    raise ValueError("poppy.json: apis[].type is required")
                _check_https("apis[].url", url)
                if not isinstance(description, str) or not description:
                    raise ValueError("poppy.json: apis[].description is required")
                apis.append(Api(atype, url, description))

        web_present = "web" in raw
        web_disabled = False
        web_unscoped = False
        browser_session_endpoint = None
        if web_present:
            web = raw.get("web")
            if not isinstance(web, Mapping):
                raise ValueError("poppy.json: web must be an object")
            if "disabled" in web and not isinstance(web["disabled"], bool):
                raise ValueError("poppy.json: web.disabled must be a boolean")
            if "unscoped" in web and not isinstance(web["unscoped"], bool):
                raise ValueError("poppy.json: web.unscoped must be a boolean")
            web_disabled = bool(web.get("disabled", False))
            web_unscoped = bool(web.get("unscoped", False))
            browser_session_endpoint = web.get("browser_session_endpoint")
            if browser_session_endpoint is not None:
                _check_https("web.browser_session_endpoint", browser_session_endpoint)
            if web_disabled and browser_session_endpoint is not None:
                raise ValueError("poppy.json: web.disabled conflicts with web.browser_session_endpoint")
            if web_unscoped and browser_session_endpoint is None:
                raise ValueError("poppy.json: web.unscoped needs web.browser_session_endpoint")

        tasks_endpoint = None
        if "tasks" in raw:
            tasks = raw.get("tasks")
            if not isinstance(tasks, Mapping):
                raise ValueError("poppy.json: tasks must be an object")
            tasks_endpoint = tasks.get("endpoint")
            _check_https("tasks.endpoint", tasks_endpoint)

        extensions_raw = raw.get("extensions") or {}
        if not isinstance(extensions_raw, Mapping):
            raise ValueError("poppy.json: extensions must be an object")
        if auth_disabled and "mediated-sign-in" in extensions_raw:
            raise ValueError("poppy.json: auth.disabled conflicts with the mediated-sign-in extension")
        extensions: dict[str, list[dict[str, Any]]] = {}
        for ext_name, versions in extensions_raw.items():
            if not isinstance(versions, list) or not versions:
                raise ValueError(f"poppy.json: extensions.{ext_name} must be a non-empty list")
            for ver in versions:
                if not isinstance(ver, Mapping) or not isinstance(ver.get("version"), str):
                    raise ValueError(f"poppy.json: extensions.{ext_name} entries need a version")
            extensions[str(ext_name)] = [dict(v) for v in versions]

        return cls(
            protocol_version=version,
            name=name,
            domain=domain,
            logo_uri=logo_uri,
            issuer=issuer,
            auth_disabled=auth_disabled,
            scopes=scopes,
            scope_hints=hints,
            agent_protocols=tuple(protocols),
            apis=tuple(apis),
            web_present=web_present,
            web_disabled=web_disabled,
            web_unscoped=web_unscoped,
            browser_session_endpoint=browser_session_endpoint,
            tasks_endpoint=tasks_endpoint,
            extensions=extensions,
            raw=raw,
        )

    @classmethod
    def from_json(cls, text: str) -> Discovery:
        return cls.from_dict(json.loads(text))

    @classmethod
    def load(cls, path: str | Path) -> Discovery:
        return cls.from_json(Path(path).read_text())


def _check_https(name: str, value: Any) -> None:
    if not isinstance(value, str) or not _HTTPS.match(value):
        raise ValueError(f"poppy.json: {name} must be an https:// URL")


def tool_name(domain: str, operation: str) -> str:
    """The stable Jackline/gateway tool name for a Poppy company operation.

    Kept within 64 characters and ``[A-Za-z0-9_]`` so model APIs and the
    gateway see the same name as the kernel.
    """
    slug = f"poppy_{_SLUG.sub('_', domain).strip('_')}__{_SLUG.sub('_', operation).strip('_')}"
    if len(slug) <= 64:
        return slug
    import hashlib

    digest = hashlib.sha256(slug.encode()).hexdigest()[:8]
    return f"{slug[:55].rstrip('_')}_{digest}"


def _ctx_param(fn: Callable[..., Any]) -> str | None:
    for pname, param in inspect.signature(fn).parameters.items():
        ann = param.annotation
        if ann is EffectContext or ann in ("EffectContext", "jl.EffectContext", "jackline.EffectContext"):
            return pname
    return None


class Company:
    """One Poppy company, with its scoped operations registered as Jackline tools.

    ``session`` is kept for the caller's transport (a Poppy client, signed
    session, access token); it is never returned to the model. Build handlers
    with whatever HTTP/MCP/conversation client your agent already uses.
    """

    def __init__(self, discovery: Discovery | Mapping[str, Any], *, session: Any = None):
        if isinstance(discovery, Discovery):
            self.discovery = discovery
        elif isinstance(discovery, Mapping):
            self.discovery = Discovery.from_dict(discovery)
        else:
            raise TypeError("Company needs a Discovery or a poppy.json mapping")
        self.session = session
        self._tools: dict[str, Tool] = {}
        self._approval_tools: list[str] = []

    @property
    def domain(self) -> str:
        return self.discovery.domain

    @property
    def name(self) -> str:
        return self.discovery.name

    @property
    def tools(self) -> list[Tool]:
        return list(self._tools.values())

    @property
    def tool_names(self) -> list[str]:
        return sorted(self._tools)

    def operation(
        self,
        operation: str,
        fn: Callable[..., Any],
        *,
        scope: str | None = None,
        effect: EffectClass | None = None,
        channel: Literal["api", "company_agent", "agent", "web"] = "api",
        description: str | None = None,
        requires_sign_in: bool = False,
        require_approval: bool = False,
        output: LabelSpec | None = None,
    ) -> Tool:
        """Register one company operation as a Jackline tool.

        ``channel`` must be one the company advertises in ``poppy.json``.
        ``scope_hints`` choose the default effect and whether an untrusted
        context needs a human's approval; ``require_approval=True`` adds that
        approval even for a scope without an irreversible/personal-data hint.
        """
        if not operation or not operation.strip():
            raise ValueError("operation name is required")
        if channel == "agent":
            channel = "company_agent"
        if channel == "api":
            if not self.discovery.has_apis:
                raise ValueError(f"{self.domain} publishes no APIs in poppy.json")
        elif channel == "company_agent":
            if not self.discovery.has_company_agent:
                raise ValueError(f"{self.domain} publishes no company agent in poppy.json")
        elif channel == "web":
            if not self.discovery.web_present:
                raise ValueError(f"{self.domain} publishes no web channel in poppy.json")
            if self.discovery.web_disabled:
                raise ValueError(f"{self.domain} asks personal agents not to browse its website (web.disabled)")
        else:
            raise ValueError("channel must be api, company_agent or web")

        if requires_sign_in and self.discovery.auth_disabled:
            raise ValueError(f"{self.domain} disables sign-in (auth.disabled)")
        if scope == "poppy:browser-sign-in":
            if channel != "web":
                raise ValueError("poppy:browser-sign-in applies to the web channel")
            if self.discovery.web_disabled:
                raise ValueError(f"{self.domain} disables browser sign-in (web.disabled)")

        hint = self.discovery.scope_hints.get(scope) if scope is not None else None
        if effect is None:
            if hint is None:
                effect = "irreversible"
            else:
                effect = {
                    "none": "read_only",
                    "reversible": "idempotent",
                    "irreversible": "irreversible",
                }[hint.changes]
        if effect not in ("read_only", "idempotent", "irreversible"):
            raise ValueError("effect must be read_only, idempotent or irreversible")

        name = tool_name(self.domain, operation)
        if name in self._tools:
            raise ValueError(f"operation {operation!r} is already registered for {self.domain}")

        label = output or untrusted(readers=readers.private, tags=(f"company:{self.domain}",))
        desc = description or inspect.getdoc(fn) or f"{operation} at {self.name}"
        if scope is not None and scope not in desc:
            desc = f"{desc}\nPoppy scope: {scope}"
        tool = Tool(
            fn=fn,
            name=name,
            description=desc,
            effect=effect,
            ctx_param=_ctx_param(fn),
            output=label,
        )
        self._tools[name] = tool
        needs_approval = (
            require_approval
            or (hint is not None and (hint.changes == "irreversible" or hint.personal_data))
            or (scope == "poppy:browser-sign-in" and self.discovery.web_unscoped)
        )
        if needs_approval:
            self._approval_tools.append(name)
        return tool

    def policy(self) -> Policy:
        """Approval rules for this company's consequential scopes."""
        return Policy([requires_trusted(name, otherwise="approve") for name in self._approval_tools])


def policy(*companies: Company) -> Policy:
    """Combine the approval rules of several Poppy companies into one policy."""
    rules: list[dict[str, Any]] = []
    for company in companies:
        rules.extend(company.policy().rules)
    return Policy(rules)
