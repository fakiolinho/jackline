"""Runs, handles, tools and the effect protocol (M1).

Every interaction with the outside world goes through ``Run``. Each one is
proposed to the kernel, executed only if allowed, and its outcome recorded.
In replay, nothing is executed: recorded outcomes are returned instead.
"""

from __future__ import annotations

import asyncio
import contextvars
import dataclasses
import inspect
import random as _random
import subprocess
import time
import uuid as _uuid
from dataclasses import dataclass
from typing import Any, Awaitable, Callable, Literal, TypeVar

from . import _jackline
from .errors import Divergence, EffectFailed, HandleMisuse

EffectClass = Literal["read_only", "idempotent", "irreversible"]
T = TypeVar("T")

# The current task path, e.g. "root" or "root/0/1". Asyncio tasks inherit it.
_task_path: contextvars.ContextVar[str] = contextvars.ContextVar("jackline_task_path", default="root")


# ---------------------------------------------------------------- values


def _to_data(value: Any, run: Run | None = None) -> Any:
    """Convert a value to plain recordable data."""
    if isinstance(value, Handle):
        if run is None or value._run is not run:
            raise HandleMisuse("a handle can only be used inside the run that produced it")
        return value._resolve()
    if value is None or isinstance(value, (bool, int, float, str)):
        return value
    if isinstance(value, dict):
        return {str(k): _to_data(v, run) for k, v in value.items()}
    if isinstance(value, (list, tuple)):
        return [_to_data(v, run) for v in value]
    if hasattr(value, "model_dump"):  # pydantic
        return _to_data(value.model_dump(mode="json"), run)
    if dataclasses.is_dataclass(value) and not isinstance(value, type):
        return _to_data(dataclasses.asdict(value), run)
    raise TypeError(
        f"can't record a value of type {type(value).__name__}; return plain data, "
        "a pydantic model or a dataclass"
    )


class Handle:
    """A value from the outside world, held by the kernel.

    Read it with ``run.reveal(handle)``. Pass it into prompts and tool
    arguments without revealing it. Take parts of it with ``handle.field("x")``,
    ``handle["x"]`` or ``handle.x``.
    """

    __slots__ = ("_run", "_value_id", "_path")

    def __init__(self, run: Run, value_id: int, path: tuple[Any, ...] = ()):
        self._run = run
        self._value_id = value_id
        self._path = path

    def field(self, key: str | int) -> Handle:
        return Handle(self._run, self._value_id, self._path + (key,))

    def __getitem__(self, key: str | int) -> Handle:
        return self.field(key)

    def __getattr__(self, name: str) -> Handle:
        if name.startswith("_"):
            raise AttributeError(name)
        return self.field(name)

    def _resolve(self) -> Any:
        value = self._run._kernel.reveal(self._run._key, self._value_id)
        for key in self._path:
            value = value[key]
        return value

    def __repr__(self) -> str:
        path = "".join(f"[{k!r}]" for k in self._path)
        return f"<jackline.Handle value#{self._value_id}{path} (use run.reveal() to read)>"

    def _misuse(self, *_: Any) -> Any:
        raise HandleMisuse("this is a jackline Handle, not a plain value; read it with run.reveal(handle)")

    __str__ = __bool__ = __format__ = __len__ = __iter__ = __int__ = __float__ = _misuse  # type: ignore[assignment]


@dataclass(frozen=True)
class EffectContext:
    """Passed to tools that declare a parameter of this type."""

    identity: str
    idempotency_key: str
    effect_id: int


# ---------------------------------------------------------------- tools


@dataclass
class Tool:
    fn: Callable[..., Any]
    name: str
    description: str
    effect: EffectClass
    ctx_param: str | None

    async def _invoke(self, kwargs: dict[str, Any], ctx: EffectContext) -> Any:
        if self.ctx_param:
            kwargs = {**kwargs, self.ctx_param: ctx}
        result = self.fn(**kwargs)
        if inspect.isawaitable(result):
            result = await result
        return result


def tool(fn: Callable[..., Any] | None = None, *, name: str | None = None, effect: EffectClass = "irreversible"):
    """Declare a function as a tool.

    ``effect`` says what happens if the call has to be repeated (spec G8):
    ``read_only`` (safe to repeat), ``idempotent`` (safe with the same key) or
    ``irreversible`` (the default, and the safe assumption).
    """

    if effect not in ("read_only", "idempotent", "irreversible"):
        raise ValueError("effect must be read_only, idempotent or irreversible")

    def wrap(f: Callable[..., Any]) -> Tool:
        ctx_param = None
        for pname, param in inspect.signature(f).parameters.items():
            ann = param.annotation
            if ann is EffectContext or ann in ("EffectContext", "jl.EffectContext", "jackline.EffectContext"):
                ctx_param = pname
        return Tool(f, name or f.__name__, inspect.getdoc(f) or "", effect, ctx_param)

    return wrap(fn) if fn is not None else wrap


# ---------------------------------------------------------------- models


class Model:
    """Base class for model adapters.

    ``request`` turns messages and options into the plain data that gets
    recorded and hashed. ``execute`` sends it and returns plain data.
    """

    target: str = "model"
    mocked: bool = False

    def request(self, messages: list[dict[str, Any]], options: dict[str, Any]) -> dict[str, Any]:
        return {"messages": messages, **options}

    async def execute(self, request: dict[str, Any]) -> dict[str, Any]:  # pragma: no cover - interface
        raise NotImplementedError


def user(content: Any) -> dict[str, Any]:
    return {"role": "user", "content": content}


def assistant(content: Any) -> dict[str, Any]:
    return {"role": "assistant", "content": content}


def system(content: Any) -> dict[str, Any]:
    return {"role": "system", "content": content}


# ---------------------------------------------------------------- runs


class Run:
    """One execution of an agent function. The only door to the outside world."""

    def __init__(self, kernel: _jackline.Kernel, run_id: str, key: str, mode: Literal["live", "replay"]):
        self._kernel = kernel
        self.run_id = run_id
        self._key = key
        self.mode = mode
        self._gathers: dict[str, int] = {}

    # -- the effect protocol

    def _propose(self, kind: str, target: str, args: Any, effect_class: EffectClass, mocked: bool) -> dict[str, Any]:
        return self._kernel.propose(self._key, _task_path.get(), kind, target, args, effect_class, mocked)

    def _finish(self, proposal: dict[str, Any], result: Any) -> int:
        try:
            data = _to_data(result, self)
            return self._kernel.complete_ok(self._key, proposal["effect_id"], data)
        except (TypeError, ValueError) as exc:
            self._fail(proposal, exc)
            raise EffectFailed(type(exc).__name__, str(exc), proposal["identity"]) from exc

    def _fail(self, proposal: dict[str, Any], exc: BaseException) -> None:
        self._kernel.complete_error(self._key, proposal["effect_id"], type(exc).__name__, str(exc))

    @staticmethod
    def _replayed(proposal: dict[str, Any]) -> bool:
        if proposal["status"] == "replayed_error":
            raise EffectFailed(proposal["error_type"], proposal["message"], proposal["identity"])
        return proposal["status"] == "replayed"

    async def _effect(
        self,
        kind: str,
        target: str,
        args: Any,
        execute: Callable[[EffectContext], Awaitable[Any]],
        effect_class: EffectClass,
        mocked: bool = False,
    ) -> Handle:
        args = _to_data(args, self)
        proposal = self._propose(kind, target, args, effect_class, mocked)
        if self._replayed(proposal):
            return Handle(self, proposal["value_id"])
        ctx = EffectContext(proposal["identity"], proposal["idempotency_key"], proposal["effect_id"])
        try:
            result = await execute(ctx)
        except Exception as exc:
            self._fail(proposal, exc)
            raise EffectFailed(type(exc).__name__, str(exc), proposal["identity"]) from exc
        return Handle(self, self._finish(proposal, result))

    def _sync_effect(self, target: str, produce: Callable[[], Any]) -> Any:
        proposal = self._propose("host", target, {}, "read_only", False)
        if self._replayed(proposal):
            return self._kernel.reveal(self._key, proposal["value_id"])
        value = produce()
        self._finish(proposal, value)
        return value

    # -- public API

    async def llm(self, model: Model, messages: list[dict[str, Any]], **options: Any) -> Handle:
        """Call a model. Returns a handle to ``{"text", "stop_reason", "model", "usage", "raw"}``."""
        request = model.request(_to_data(messages, self), _to_data(options, self))
        return await self._effect(
            "llm", model.target, request, lambda _ctx: model.execute(request), "read_only", model.mocked
        )

    async def call(self, tool_: Tool, /, **kwargs: Any) -> Handle:
        """Call a tool. Arguments must be passed by keyword."""
        if not isinstance(tool_, Tool):
            raise TypeError("run.call() takes a tool declared with @jl.tool")
        args = _to_data(kwargs, self)
        return await self._effect(
            "tool", tool_.name, args, lambda ctx: tool_._invoke(dict(args), ctx), tool_.effect
        )

    def grant(self, tool_: Tool) -> Tool:
        """Grant a tool to this run. (M1: every tool is allowed; capabilities arrive in M3.)"""
        return tool_

    def reveal(self, handle: Handle) -> Any:
        """Read a handle's value as plain data."""
        if not isinstance(handle, Handle):
            raise TypeError("run.reveal() takes a Handle")
        if handle._run is not self:
            raise HandleMisuse("this handle belongs to a different run")
        return handle._resolve()

    def now(self) -> float:
        """The current time in seconds. Recorded, so replays see the same clock."""
        return self._sync_effect("now", time.time)

    def random(self) -> float:
        """A random float in [0, 1). Recorded, so replays see the same number."""
        return self._sync_effect("random", _random.random)

    def uuid(self) -> str:
        """A random UUID string. Recorded, so replays see the same value."""
        return self._sync_effect("uuid", lambda: str(_uuid.uuid4()))

    async def gather(self, *aws: Awaitable[T]) -> list[T]:
        """Run effects concurrently with stable call identities.

        Each argument gets its own task path by position, so replay matches
        results correctly whatever order they finish in.
        """
        parent = _task_path.get()
        n = self._gathers.get(parent, 0)
        self._gathers[parent] = n + 1
        tasks = []
        for i, aw in enumerate(aws):
            ctx = contextvars.copy_context()
            ctx.run(_task_path.set, f"{parent}/{n}/{i}")
            tasks.append(asyncio.create_task(_as_coro(aw), context=ctx))
        return list(await asyncio.gather(*tasks))


async def _as_coro(aw: Awaitable[T]) -> T:
    return await aw


# ---------------------------------------------------------------- starting and replaying


@dataclass
class RunResult:
    value: Any
    status: Literal["completed", "failed"]
    run_id: str
    error: BaseException | None = None


def _open(journal: Any) -> _jackline.Kernel:
    if isinstance(journal, _jackline.Kernel):
        return journal
    return _jackline.Kernel.open(str(journal))


def _resolve_code_version(code_version: str | None) -> str | None:
    if code_version != "git":
        return code_version
    try:
        sha = subprocess.run(["git", "rev-parse", "HEAD"], capture_output=True, text=True, check=True).stdout.strip()
        return f"git:{sha}"
    except (OSError, subprocess.CalledProcessError):
        return None


async def _drive(kernel: _jackline.Kernel, run: Run, agent: Callable[..., Awaitable[Any]], args: list[Any]) -> RunResult:
    token = _task_path.set("root")
    try:
        value = await agent(run, *args)
    except Divergence:
        kernel.close(run._key)
        raise
    except Exception as exc:
        try:
            kernel.end_run(run._key, "failed", None, f"{type(exc).__name__}: {exc}")
        finally:
            kernel.close(run._key)
        return RunResult(None, "failed", run.run_id, exc)
    finally:
        _task_path.reset(token)
    try:
        try:
            output = _to_data(value, run)
        except TypeError as exc:
            kernel.end_run(run._key, "failed", None, f"unrecordable return value: {exc}")
            return RunResult(None, "failed", run.run_id, exc)
        kernel.end_run(run._key, "completed", output)
    finally:
        kernel.close(run._key)
    return RunResult(value, "completed", run.run_id)


async def start(
    agent: Callable[..., Awaitable[Any]],
    *args: Any,
    run_id: str | None = None,
    journal: Any = "jackline.db",
    code_version: str | None = None,
) -> RunResult:
    """Run an agent function, recording everything it does.

    ``agent`` is ``async def agent(run, *args)``. Its arguments must be plain
    data, so that a replay can call it again with the same input.
    """
    kernel = _open(journal)
    run_id = run_id or f"run-{_uuid.uuid4().hex[:12]}"
    kernel.start_run(run_id, {"args": _to_data(list(args))}, _resolve_code_version(code_version), int(time.time() * 1000))
    return await _drive(kernel, Run(kernel, run_id, run_id, "live"), agent, list(args))


async def replay(agent: Callable[..., Awaitable[Any]], run_id: str, *, journal: Any = "jackline.db") -> RunResult:
    """Re-run a recorded run offline: zero model or tool calls.

    Raises ``Divergence`` at the first call that doesn't match the recording,
    or at the end if recorded calls were never made or the result differs.
    """
    kernel = _open(journal)
    key = f"replay:{run_id}:{_uuid.uuid4().hex[:8]}"
    recorded = kernel.open_replay(run_id, key)
    return await _drive(kernel, Run(kernel, run_id, key, "replay"), agent, list(recorded["args"]))
