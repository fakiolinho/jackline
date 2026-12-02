"""Runs, handles, tools, budgets and the effect protocol.

Every interaction with the outside world goes through ``Run``. Each one is
proposed to the kernel, which checks it against the budget and records it.
It runs only if allowed, and its outcome is recorded. In replay, nothing is
executed: recorded outcomes (and recorded refusals) are returned instead.
"""

from __future__ import annotations

import asyncio
import contextvars
import dataclasses
import inspect
import json
import random as _random
import subprocess
import time
import uuid as _uuid
from dataclasses import dataclass
from typing import Any, Awaitable, Callable, Literal, TypeVar

from . import _jackline
from .errors import DeadlineExceeded, Divergence, EffectFailed, HandleMisuse, refused_error

EffectClass = Literal["read_only", "idempotent", "irreversible"]
T = TypeVar("T")

# The current task path, e.g. "root" or "root/0/1". Asyncio tasks inherit it.
_task_path: contextvars.ContextVar[str] = contextvars.ContextVar("jackline_task_path", default="root")


def _now_ms() -> int:
    return int(time.time() * 1000)


# ---------------------------------------------------------------- values


def _to_data(value: Any, run: Run | None = None, inputs: list[int] | None = None) -> Any:
    """Convert a value to plain recordable data. Handles are resolved, and
    their value IDs collected into ``inputs`` so the kernel knows what flows
    into an effect."""
    if isinstance(value, Handle):
        if run is None or value._run._key != run._key:
            raise HandleMisuse("a handle can only be used inside the run that produced it")
        if inputs is not None:
            inputs.append(value._value_id)
        return value._resolve()
    if value is None or isinstance(value, (bool, int, float, str)):
        return value
    if isinstance(value, dict):
        return {str(k): _to_data(v, run, inputs) for k, v in value.items()}
    if isinstance(value, (list, tuple)):
        return [_to_data(v, run, inputs) for v in value]
    if hasattr(value, "model_dump"):  # pydantic
        return _to_data(value.model_dump(mode="json"), run, inputs)
    if dataclasses.is_dataclass(value) and not isinstance(value, type):
        return _to_data(dataclasses.asdict(value), run, inputs)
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


# ---------------------------------------------------------------- budgets


@dataclass(frozen=True)
class Budget:
    """Hard limits for a run or sub-run (spec G2). Every field is optional.

    - ``usd``: money, in dollars.
    - ``input_tokens``, ``output_tokens``: totals across all LLM calls.
    - ``steps``: number of LLM and tool calls.
    - ``minutes`` / ``seconds``: wall-clock deadline from the start.
    - ``context_tokens``: the most input any single LLM call may have.
    - ``max_tool_result_tokens``: larger tool results are kept out of model context.

    Every effect reserves its worst-case cost before it runs, and is refused
    if that doesn't fit, so a run can never spend more than its budget.
    """

    usd: float | None = None
    input_tokens: int | None = None
    output_tokens: int | None = None
    steps: int | None = None
    minutes: float | None = None
    seconds: float | None = None
    context_tokens: int | None = None
    max_tool_result_tokens: int | None = None

    def _to_kernel(self, now_ms: int) -> dict[str, Any]:
        wall = (self.minutes or 0) * 60 + (self.seconds or 0)
        return {
            "usd_micros": None if self.usd is None else round(self.usd * 1_000_000),
            "input_tokens": self.input_tokens,
            "output_tokens": self.output_tokens,
            "steps": self.steps,
            "deadline_ms": now_ms + round(wall * 1000) if (self.minutes or self.seconds) else None,
            "max_call_input_tokens": self.context_tokens,
            "max_tool_result_tokens": self.max_tool_result_tokens,
        }


def _cost_from_kernel(c: dict[str, Any]) -> dict[str, Any]:
    return {
        "usd": None if c.get("usd_micros") is None else c["usd_micros"] / 1_000_000,
        "input_tokens": c.get("input_tokens"),
        "output_tokens": c.get("output_tokens"),
        "steps": c.get("steps"),
    }


# ---------------------------------------------------------------- tools


@dataclass
class Tool:
    fn: Callable[..., Any]
    name: str
    description: str
    effect: EffectClass
    ctx_param: str | None
    cost_usd: float = 0.0

    async def _invoke(self, kwargs: dict[str, Any], ctx: EffectContext) -> Any:
        if self.ctx_param:
            kwargs = {**kwargs, self.ctx_param: ctx}
        result = self.fn(**kwargs)
        if inspect.isawaitable(result):
            result = await result
        return result


def tool(
    fn: Callable[..., Any] | None = None,
    *,
    name: str | None = None,
    effect: EffectClass = "irreversible",
    cost: float = 0.0,
):
    """Declare a function as a tool.

    ``effect`` says what happens if the call has to be repeated (spec G8):
    ``read_only`` (safe to repeat), ``idempotent`` (safe with the same key) or
    ``irreversible`` (the default, and the safe assumption).

    ``cost`` is what one call costs in dollars (for example a paid API), and
    counts against the run's money budget.
    """

    if effect not in ("read_only", "idempotent", "irreversible"):
        raise ValueError("effect must be read_only, idempotent or irreversible")

    def wrap(f: Callable[..., Any]) -> Tool:
        ctx_param = None
        for pname, param in inspect.signature(f).parameters.items():
            ann = param.annotation
            if ann is EffectContext or ann in ("EffectContext", "jl.EffectContext", "jackline.EffectContext"):
                ctx_param = pname
        return Tool(f, name or f.__name__, inspect.getdoc(f) or "", effect, ctx_param, cost)

    return wrap(fn) if fn is not None else wrap


# ---------------------------------------------------------------- models


def estimate_input_tokens(request: dict[str, Any]) -> int:
    """A safe upper bound on a request's input tokens: one token per byte of
    its JSON, plus overhead for message framing. Real tokens are several bytes
    each, so this overestimates; adapters with exact counting can do better."""
    text = json.dumps(request.get("messages", []), ensure_ascii=False) + str(request.get("system", ""))
    return len(text.encode()) + 16 * len(request.get("messages", [])) + 256


class Model:
    """Base class for model adapters.

    ``request`` turns messages and options into the plain data that gets
    recorded and hashed. ``cost_request`` says what the call may cost at most,
    ``execute`` sends it, and ``usage`` reads what it actually cost.
    """

    target: str = "model"
    mocked: bool = False
    #: Price-table key, e.g. ``claude-opus-5-5``. ``None`` means no money cost.
    price_key: str | None = None
    default_max_tokens: int = 4096

    def request(self, messages: list[dict[str, Any]], options: dict[str, Any]) -> dict[str, Any]:
        return {"messages": messages, **options}

    async def cost_request(self, request: dict[str, Any]) -> dict[str, Any]:
        return {
            "model": self.price_key,
            "input_tokens": estimate_input_tokens(request),
            "output_tokens": int(request.get("max_tokens", self.default_max_tokens)),
            "fallback": bool(request.get("fallbacks")),
        }

    def usage(self, result: dict[str, Any]) -> dict[str, Any] | None:
        return result.get("usage")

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

    def __init__(
        self,
        kernel: _jackline.Kernel,
        run_id: str,
        key: str,
        mode: Literal["live", "replay"],
        account: int = 0,
        root_path: str | None = None,
    ):
        self._kernel = kernel
        self.run_id = run_id
        self._key = key
        self.mode = mode
        self._account = account
        self._root_path = root_path
        self._counters: dict[str, int] = {}
        self._ended = False

    # -- task paths

    def _path(self) -> str:
        """The current task path. A sub-run's effects stay under its own root."""
        cur = _task_path.get()
        root = self._root_path
        if root is not None and cur != root and not cur.startswith(root + "/"):
            return root
        return cur

    def _next(self, kind: str, parent: str) -> int:
        key = f"{kind}:{parent}"
        n = self._counters.get(key, 0)
        self._counters[key] = n + 1
        return n

    # -- the effect protocol

    def _finish(self, proposal: dict[str, Any], result: Any, usage: dict[str, Any] | None = None) -> int:
        try:
            data = _to_data(result, self)
            return self._kernel.complete_ok(self._key, proposal["effect_id"], data, usage)
        except (TypeError, ValueError) as exc:
            self._fail(proposal, exc, usage)
            raise EffectFailed(type(exc).__name__, str(exc), proposal["identity"]) from exc

    def _fail(self, proposal: dict[str, Any], exc: BaseException, usage: dict[str, Any] | None = None) -> None:
        self._kernel.complete_error(self._key, proposal["effect_id"], type(exc).__name__, str(exc), usage)

    @staticmethod
    def _check(proposal: dict[str, Any]) -> bool:
        """Raise for refusals and replayed failures. True if the result was replayed."""
        status = proposal["status"]
        if status == "refused":
            raise refused_error(proposal["refusal"], proposal["identity"])
        if status == "replayed_error":
            if proposal["error_type"] == "DeadlineExceeded":
                raise DeadlineExceeded({"code": "deadline", "message": proposal["message"]}, proposal["identity"])
            raise EffectFailed(proposal["error_type"], proposal["message"], proposal["identity"])
        return status == "replayed"

    async def _effect(
        self,
        kind: str,
        target: str,
        args: Any,
        execute: Callable[[EffectContext], Awaitable[Any]],
        effect_class: EffectClass,
        *,
        mocked: bool = False,
        cost: Callable[[], Awaitable[dict[str, Any]]] | None = None,
        usage: Callable[[Any], dict[str, Any] | None] | None = None,
        inputs: list[int] | None = None,
    ) -> Handle:
        inputs = list(inputs or [])
        args = _to_data(args, self, inputs)
        cost_req = await cost() if (cost is not None and self.mode == "live") else None
        proposal = self._kernel.propose(
            self._key, self._path(), kind, target, args, effect_class, mocked,
            self._account, cost_req, inputs, _now_ms(),
        )
        if self._check(proposal):
            return Handle(self, proposal["value_id"])
        ctx = EffectContext(proposal["identity"], proposal["idempotency_key"], proposal["effect_id"])
        deadline = proposal.get("deadline_ms")
        try:
            if deadline is None:
                result = await execute(ctx)
            else:
                async with asyncio.timeout(max(0.0, (deadline - _now_ms()) / 1000)):
                    result = await execute(ctx)
        except TimeoutError as exc:
            msg = f"`{target}` was still running at the run's deadline"
            self._kernel.complete_error(self._key, proposal["effect_id"], "DeadlineExceeded", msg)
            raise DeadlineExceeded({"code": "deadline", "message": msg}, proposal["identity"]) from exc
        except Exception as exc:
            self._fail(proposal, exc)
            raise EffectFailed(type(exc).__name__, str(exc), proposal["identity"]) from exc
        return Handle(self, self._finish(proposal, result, usage(result) if usage else None))

    def _sync_effect(self, target: str, produce: Callable[[], Any]) -> Any:
        proposal = self._kernel.propose(
            self._key, self._path(), "host", target, {}, "read_only", False, self._account, None, [], _now_ms()
        )
        if self._check(proposal):
            return self._kernel.reveal(self._key, proposal["value_id"])
        value = produce()
        self._finish(proposal, value)
        return value

    # -- public API

    async def llm(self, model: Model, messages: list[dict[str, Any]], **options: Any) -> Handle:
        """Call a model. Returns a handle to ``{"text", "stop_reason", "model", "usage", "raw"}``."""
        # Handles in the prompt are resolved here; their IDs go to the kernel so
        # it can check what flows into the model (oversized results, later labels).
        inputs: list[int] = []
        request = model.request(_to_data(messages, self, inputs), _to_data(options, self, inputs))
        return await self._effect(
            "llm", model.target, request,
            lambda _ctx: model.execute(request), "read_only",
            mocked=model.mocked,
            cost=lambda: model.cost_request(request),
            usage=model.usage,
            inputs=inputs,
        )

    async def call(self, tool_: Tool, /, **kwargs: Any) -> Handle:
        """Call a tool. Arguments must be passed by keyword."""
        if not isinstance(tool_, Tool):
            raise TypeError("run.call() takes a tool declared with @jl.tool")
        args = _to_data(kwargs, self)
        usd_micros = round(tool_.cost_usd * 1_000_000)

        async def cost() -> dict[str, Any]:
            return {"usd_micros": usd_micros}

        return await self._effect(
            "tool", tool_.name, kwargs, lambda ctx: tool_._invoke(dict(args), ctx), tool_.effect, cost=cost
        )

    def grant(self, tool_: Tool) -> Tool:
        """Grant a tool to this run. (Every tool is allowed until capabilities arrive in M3.)"""
        return tool_

    def reveal(self, handle: Handle) -> Any:
        """Read a handle's value as plain data."""
        if not isinstance(handle, Handle):
            raise TypeError("run.reveal() takes a Handle")
        if handle._run._key != self._key:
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
        parent = self._path()
        n = self._next("gather", parent)
        tasks = []
        for i, aw in enumerate(aws):
            ctx = contextvars.copy_context()
            ctx.run(_task_path.set, f"{parent}/{n}/{i}")
            tasks.append(asyncio.create_task(_as_coro(aw), context=ctx))
        return list(await asyncio.gather(*tasks))

    # -- budgets

    @property
    def remaining(self) -> dict[str, Any]:
        """What's left: ``usd``, ``input_tokens``, ``output_tokens``, ``steps``
        (``None`` = unlimited) and ``seconds`` until the deadline."""
        status = self._kernel.account_status(self._key, self._account)
        out = _cost_from_kernel(status["remaining"])
        deadline = status["deadline_ms"]
        out["seconds"] = None if deadline is None else max(0.0, (deadline - _now_ms()) / 1000)
        return out

    @property
    def spent(self) -> dict[str, Any]:
        """What this run (or sub-run) has spent so far."""
        return _cost_from_kernel(self._kernel.account_status(self._key, self._account)["spent"])

    def spawn(self, budget: Budget) -> SubRun:
        """Start a sub-run with its own budget, carved from this run's.

        The sub-run can never spend more than its slice; whatever it doesn't
        use returns when it ends. Use it with ``async with``, or call ``end()``.
        Raises ``BudgetExceeded`` if the slice doesn't fit in what's left.
        """
        parent = self._path()
        n = self._next("spawn", parent)
        try:
            account = self._kernel.spawn(self._key, parent, self._account, budget._to_kernel(_now_ms()))
        except _jackline.KernelRefused as exc:
            raise refused_error(exc.args[1]) from None
        return SubRun(self, account, f"{parent}/s{n}")


class SubRun(Run):
    """A run inside a run, with its own budget slice."""

    def __init__(self, parent: Run, account: int, root_path: str):
        super().__init__(parent._kernel, parent.run_id, parent._key, parent.mode, account, root_path)

    def end(self) -> dict[str, Any]:
        """End the sub-run. Unused budget returns to the parent. Returns what it spent."""
        if self._ended:
            return self.spent
        self._ended = True
        return _cost_from_kernel(self._kernel.end_sub_run(self._key, self._account))

    async def __aenter__(self) -> SubRun:
        return self

    async def __aexit__(self, *exc: Any) -> None:
        self.end()

    def __enter__(self) -> SubRun:
        return self

    def __exit__(self, *exc: Any) -> None:
        self.end()


async def _as_coro(aw: Awaitable[T]) -> T:
    return await aw


# ---------------------------------------------------------------- starting and replaying


@dataclass
class RunResult:
    value: Any
    status: Literal["completed", "failed"]
    run_id: str
    error: BaseException | None = None
    #: Total spent: ``usd``, ``input_tokens``, ``output_tokens``, ``steps``.
    spent: dict[str, Any] = dataclasses.field(default_factory=dict)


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
            spent = kernel.end_run(run._key, "failed", None, f"{type(exc).__name__}: {exc}")
        finally:
            kernel.close(run._key)
        return RunResult(None, "failed", run.run_id, exc, _cost_from_kernel(spent))
    finally:
        _task_path.reset(token)
    try:
        try:
            output = _to_data(value, run)
        except TypeError as exc:
            spent = kernel.end_run(run._key, "failed", None, f"unrecordable return value: {exc}")
            return RunResult(None, "failed", run.run_id, exc, _cost_from_kernel(spent))
        spent = kernel.end_run(run._key, "completed", output)
    finally:
        kernel.close(run._key)
    return RunResult(value, "completed", run.run_id, None, _cost_from_kernel(spent))


async def start(
    agent: Callable[..., Awaitable[Any]],
    *args: Any,
    run_id: str | None = None,
    journal: Any = "jackline.db",
    budget: Budget | None = None,
    prices: dict[str, dict[str, float]] | None = None,
    code_version: str | None = None,
) -> RunResult:
    """Run an agent function, recording everything it does.

    ``agent`` is ``async def agent(run, *args)``. Its arguments must be plain
    data, so that a replay can call it again with the same input.

    ``prices`` adds or overrides model prices in dollars per million tokens,
    for example ``{"my-model": {"input": 1.0, "output": 4.0}}``.
    """
    kernel = _open(journal)
    run_id = run_id or f"run-{_uuid.uuid4().hex[:12]}"
    now = _now_ms()
    kernel.start_run(
        run_id,
        {"args": _to_data(list(args))},
        _resolve_code_version(code_version),
        now,
        (budget or Budget())._to_kernel(now),
        prices,
    )
    return await _drive(kernel, Run(kernel, run_id, run_id, "live"), agent, list(args))


async def replay(agent: Callable[..., Awaitable[Any]], run_id: str, *, journal: Any = "jackline.db") -> RunResult:
    """Re-run a recorded run offline: zero model or tool calls.

    Budget decisions are replayed from the recording, including refusals.
    Raises ``Divergence`` at the first call that doesn't match the recording,
    or at the end if recorded calls were never made or the result differs.
    """
    kernel = _open(journal)
    key = f"replay:{run_id}:{_uuid.uuid4().hex[:8]}"
    recorded = kernel.open_replay(run_id, key)
    return await _drive(kernel, Run(kernel, run_id, key, "replay"), agent, list(recorded["args"]))
