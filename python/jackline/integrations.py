"""Optional OpenInference instrumentation for common clients and frameworks.

These helpers are deliberately dependency-free: they wrap client objects you
already constructed (OpenAI-compatible clients, Anthropic clients, MCP sessions,
vector stores) and provide a LangChain/LangGraph callback handler by duck
typing. Nothing is patched globally; instrument only the clients you pass in.
"""

from __future__ import annotations

import functools
import inspect
from collections.abc import Callable
from typing import Any

from . import telemetry

__all__ = [
    "LangChainHandler",
    "instrument_anthropic",
    "instrument_client",
    "instrument_mcp",
    "instrument_openai",
    "instrument_vector_store",
    "langchain_handler",
    "traced",
]


def _get(obj: Any, key: str, default: Any = None) -> Any:
    if isinstance(obj, dict):
        return obj.get(key, default)
    return getattr(obj, key, default)


def _usage_dict(usage: Any) -> dict[str, Any]:
    if usage is None:
        return {}
    if isinstance(usage, dict):
        raw = usage
    elif hasattr(usage, "model_dump"):
        try:
            raw = usage.model_dump()
        except Exception:
            raw = {}
    else:
        raw = {
            key: getattr(usage, key)
            for key in (
                "input_tokens",
                "output_tokens",
                "prompt_tokens",
                "completion_tokens",
                "total_tokens",
                "cache_read_input_tokens",
                "cached_tokens",
            )
            if hasattr(usage, key)
        }
    out: dict[str, Any] = {}
    prompt = raw.get("input_tokens", raw.get("prompt_tokens"))
    completion = raw.get("output_tokens", raw.get("completion_tokens"))
    if prompt is not None:
        out["input_tokens"] = prompt
    if completion is not None:
        out["output_tokens"] = completion
    total = raw.get("total_tokens")
    if total is not None:
        out["total_tokens"] = total
    cached = raw.get("cache_read_input_tokens", raw.get("cached_tokens"))
    if cached is None and isinstance(raw.get("input_tokens_details"), dict):
        cached = raw["input_tokens_details"].get("cached_tokens")
    if cached is not None:
        out["cache_read_input_tokens"] = cached
    return out


def _text_blocks(content: Any) -> str:
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        parts = []
        for block in content:
            if isinstance(block, str):
                parts.append(block)
            elif isinstance(block, dict):
                if block.get("type") == "text" or "text" in block:
                    parts.append(str(block.get("text", "")))
                elif block.get("type") == "tool_use":
                    parts.append(f"[tool_use {block.get('name', '')}: {block.get('input', {})}]")
            else:
                text = getattr(block, "text", None)
                if text is not None:
                    parts.append(str(text))
        return "\n".join(p for p in parts if p)
    if content is None:
        return ""
    return str(content)


def _normalize_llm_response(response: Any, fallback_model: str | None = None) -> dict[str, Any]:
    if isinstance(response, dict):
        out = dict(response)
        out.setdefault("model", fallback_model)
        return out
    model = _get(response, "model", fallback_model)
    out: dict[str, Any] = {"model": model}
    choices = _get(response, "choices")
    text = None
    stop_reason = _get(response, "stop_reason")
    if isinstance(choices, list) and choices:
        first = choices[0]
        message = _get(first, "message")
        if message is not None:
            text = _get(message, "content")
        if text is None:
            text = _get(first, "text")
        if stop_reason is None:
            stop_reason = _get(first, "finish_reason")
    if text is None:
        content = _get(response, "content")
        if content is not None:
            text = content
        elif isinstance(_get(response, "output_text"), str):
            text = _get(response, "output_text")
    if text is not None:
        out["text"] = _text_blocks(text) if not isinstance(text, str) else text
    if stop_reason is not None:
        out["stop_reason"] = stop_reason
    usage = _usage_dict(_get(response, "usage"))
    if usage:
        out["usage"] = usage
    return out


def _request_model(method_args: tuple[Any, ...], kwargs: dict[str, Any], default: str = "unknown") -> str:
    model = kwargs.get("model") or kwargs.get("model_name")
    if model:
        return str(model)
    if method_args and isinstance(method_args[0], str):
        return str(method_args[0])
    return default


def _request_messages(method_args: tuple[Any, ...], kwargs: dict[str, Any]) -> Any:
    if "messages" in kwargs:
        return kwargs["messages"]
    if "input" in kwargs:
        return kwargs["input"]
    if method_args and isinstance(method_args[0], (list, tuple)):
        return method_args[0]
    return None


def _input_summary(method_args: tuple[Any, ...], kwargs: dict[str, Any], model: str) -> dict[str, Any]:
    messages = _request_messages(method_args, kwargs)
    data: dict[str, Any] = {"model": model}
    if messages is not None:
        data["messages"] = messages
    if "system" in kwargs:
        data["system"] = kwargs["system"]
    if "tools" in kwargs:
        data["tools"] = kwargs["tools"]
    return data


def _record_llm_span(span: telemetry.Span, response: Any, provider: str, fallback_model: str) -> None:
    normalized = _normalize_llm_response(response, fallback_model)
    span.output = normalized
    lagging_model = normalized.get("model") or fallback_model
    telemetry.enrich_llm(span, normalized, f"{provider}:{lagging_model}")


def _mark_exception(span: telemetry.Span, exc: BaseException) -> None:
    span.set_status("ERROR", f"{type(exc).__name__}: {exc}")


def _wrap_llm_method(method: Callable[..., Any], provider: str, label: str) -> Callable[..., Any]:
    if getattr(method, "_jackline_instrumented", False):
        return method

    def _start(method_args: tuple[Any, ...], kwargs: dict[str, Any]):
        model = _request_model(method_args, kwargs)
        attrs = {"llm.model_name": model, "jackline.instrumented": label}
        span_input = _input_summary(method_args, kwargs, model)
        return model, telemetry.span(f"llm:{provider}:{model}", kind="LLM", input=span_input, attributes=attrs)

    if inspect.iscoroutinefunction(method):

        @functools.wraps(method)
        async def async_wrapper(*args: Any, **kwargs: Any) -> Any:
            model, ctx = _start(args, kwargs)
            with ctx as span:
                result = await method(*args, **kwargs)
                _record_llm_span(span, result, provider, model)
                return result

        async_wrapper._jackline_instrumented = True  # type: ignore[attr-defined]
        return async_wrapper

    @functools.wraps(method)
    def wrapper(*args: Any, **kwargs: Any) -> Any:
        model, ctx = _start(args, kwargs)
        span = ctx.__enter__()
        try:
            result = method(*args, **kwargs)
        except BaseException as exc:
            ctx.__exit__(type(exc), exc, exc.__traceback__)
            raise
        if inspect.isawaitable(result):

            async def wait_result() -> Any:
                try:
                    value = await result
                except BaseException as exc:
                    ctx.__exit__(type(exc), exc, exc.__traceback__)
                    raise
                _record_llm_span(span, value, provider, model)
                ctx.__exit__(None, None, None)
                return value

            return wait_result()
        _record_llm_span(span, result, provider, model)
        ctx.__exit__(None, None, None)
        return result

    wrapper._jackline_instrumented = True  # type: ignore[attr-defined]
    return wrapper


def _replace(obj: Any, attr: str, replacement: Callable[..., Any]) -> None:
    setattr(obj, attr, replacement)


def _wrap_llm_object(obj: Any, attr: str, provider: str, label: str) -> bool:
    if obj is None or not hasattr(obj, attr):
        return False
    method = getattr(obj, attr)
    if not callable(method):
        return False
    if getattr(method, "_jackline_instrumented", False):
        return True
    _replace(obj, attr, _wrap_llm_method(method, provider, label))
    return True


def instrument_openai(client: Any, *, name: str = "openai", provider: str = "openai") -> Any:
    """Wrap an OpenAI/OpenAI-compatible client's chat/responses create methods."""
    wrapped = False
    chat = getattr(client, "chat", None)
    completions = getattr(chat, "completions", None) if chat is not None else None
    wrapped = _wrap_llm_object(completions, "create", provider, name) or wrapped
    wrapped = _wrap_llm_object(getattr(client, "responses", None), "create", provider, name) or wrapped
    if not wrapped:
        raise ValueError("object does not expose chat.completions.create or responses.create")
    return client


def instrument_anthropic(client: Any, *, name: str = "anthropic", provider: str = "anthropic") -> Any:
    """Wrap an Anthropic client's messages.create method with LLM spans."""
    messages = getattr(client, "messages", None)
    if not _wrap_llm_object(messages, "create", provider, name):
        raise ValueError("object does not expose messages.create")
    return client


def instrument_mcp(session: Any, *, name: str = "mcp") -> Any:
    """Wrap an MCP client session's call_tool with TOOL spans."""
    method = getattr(session, "call_tool", None)
    if not callable(method):
        raise ValueError("object does not expose call_tool")
    if getattr(method, "_jackline_instrumented", False):
        return session

    def start(args: tuple[Any, ...], kwargs: dict[str, Any]):
        tool_name = kwargs.get("name") or (args[0] if args and isinstance(args[0], str) else "tool")
        arguments = kwargs.get("arguments", args[1] if len(args) > 1 else {})
        attrs = {"tool.name": tool_name, "jackline.instrumented": name}
        return str(tool_name), telemetry.span(
            f"tool:mcp:{name}/{tool_name}", kind="TOOL", input=arguments, attributes=attrs
        )

    if inspect.iscoroutinefunction(method):

        @functools.wraps(method)
        async def async_wrapper(*args: Any, **kwargs: Any) -> Any:
            _tool, ctx = start(args, kwargs)
            with ctx as span:
                result = await method(*args, **kwargs)
                span.output = result
                return result

        async_wrapper._jackline_instrumented = True  # type: ignore[attr-defined]
        _replace(session, "call_tool", async_wrapper)
        return session

    @functools.wraps(method)
    def wrapper(*args: Any, **kwargs: Any) -> Any:
        _tool, ctx = start(args, kwargs)
        with ctx as span:
            result = method(*args, **kwargs)
            span.output = result
            return result

    wrapper._jackline_instrumented = True  # type: ignore[attr-defined]
    _replace(session, "call_tool", wrapper)
    return session


def _retriever_input(args: tuple[Any, ...], kwargs: dict[str, Any]) -> Any:
    if not args and not kwargs:
        return None
    if len(args) == 1 and not kwargs:
        return args[0]
    data: dict[str, Any] = {}
    if args:
        data["args"] = list(args)
    if kwargs:
        data["kwargs"] = dict(kwargs)
    return data


def instrument_vector_store(store: Any, *, name: str = "vector") -> Any:
    """Wrap common vector-store search methods with RETRIEVER spans."""
    methods = [
        m
        for m in ("query", "similarity_search", "search", "get_relevant_documents")
        if callable(getattr(store, m, None))
    ]
    if not methods:
        raise ValueError("object does not expose a query/similarity_search/search method")
    for method_name in methods:
        method = getattr(store, method_name)
        if getattr(method, "_jackline_instrumented", False):
            continue
        attrs = {"retriever.name": f"{name}.{method_name}", "jackline.instrumented": name}
        if inspect.iscoroutinefunction(method):

            @functools.wraps(method)
            async def async_wrapper(
                *args: Any,
                _method: Any = method,
                _name: str = method_name,
                _attrs: dict[str, Any] = attrs,
                **kwargs: Any,
            ) -> Any:
                with telemetry.span(
                    f"retriever:{name}.{_name}",
                    kind="RETRIEVER",
                    input=_retriever_input(args, kwargs),
                    attributes=_attrs,
                ) as span:
                    result = await _method(*args, **kwargs)
                    span.output = [_document_to_dict(d) for d in result] if isinstance(result, list) else result
                    return result

            async_wrapper._jackline_instrumented = True  # type: ignore[attr-defined]
            _replace(store, method_name, async_wrapper)
        else:

            @functools.wraps(method)
            def wrapper(
                *args: Any,
                _method: Any = method,
                _name: str = method_name,
                _attrs: dict[str, Any] = attrs,
                **kwargs: Any,
            ) -> Any:
                with telemetry.span(
                    f"retriever:{name}.{_name}",
                    kind="RETRIEVER",
                    input=_retriever_input(args, kwargs),
                    attributes=_attrs,
                ) as span:
                    result = _method(*args, **kwargs)
                    span.output = [_document_to_dict(d) for d in result] if isinstance(result, list) else result
                    return result

            wrapper._jackline_instrumented = True  # type: ignore[attr-defined]
            _replace(store, method_name, wrapper)
    return store


def instrument_client(client: Any, *, name: str | None = None) -> Any:
    """Auto-detect and wrap an OpenAI, Anthropic, MCP or vector-store client."""
    label = name or "client"
    if (
        getattr(client, "chat", None) is not None
        and getattr(getattr(client, "chat", None), "completions", None) is not None
    ):
        return instrument_openai(client, name=label)
    if getattr(client, "messages", None) is not None and callable(getattr(client.messages, "create", None)):
        return instrument_anthropic(client, name=label)
    if callable(getattr(client, "call_tool", None)):
        return instrument_mcp(client, name=label)
    try:
        return instrument_vector_store(client, name=label)
    except ValueError:
        raise ValueError("unrecognized client: expected OpenAI, Anthropic, MCP session or vector store") from None


def traced(name: str | None = None, *, kind: str = "CHAIN") -> Callable[[Callable[..., Any]], Callable[..., Any]]:
    """Decorator recording a sync or async function as an OpenInference span."""

    def decorate(fn: Callable[..., Any]) -> Callable[..., Any]:
        span_name = name or getattr(fn, "__qualname__", getattr(fn, "__name__", "function"))

        if inspect.iscoroutinefunction(fn):

            @functools.wraps(fn)
            async def async_wrapper(*args: Any, **kwargs: Any) -> Any:
                with telemetry.span(
                    span_name,
                    kind=kind,
                    input={"args": list(args), "kwargs": kwargs},
                    attributes={"code.function": span_name},
                ) as span:
                    result = await fn(*args, **kwargs)
                    span.output = result
                    return result

            return async_wrapper

        @functools.wraps(fn)
        def wrapper(*args: Any, **kwargs: Any) -> Any:
            with telemetry.span(
                span_name,
                kind=kind,
                input={"args": list(args), "kwargs": kwargs},
                attributes={"code.function": span_name},
            ) as span:
                result = fn(*args, **kwargs)
                span.output = result
                return result

        return wrapper

    return decorate


def _message_to_dict(message: Any) -> dict[str, Any]:
    if isinstance(message, dict):
        return message
    role = getattr(message, "type", None) or getattr(message, "role", None)
    if role == "human":
        role = "user"
    elif role == "ai":
        role = "assistant"
    content = getattr(message, "content", message)
    return {"role": role or "unknown", "content": _text_blocks(content)}


def _document_to_dict(document: Any) -> Any:
    if isinstance(document, (str, int, float, bool, type(None))):
        return document
    if isinstance(document, dict):
        return document
    content = getattr(document, "page_content", None)
    if content is not None:
        return {"page_content": content, "metadata": getattr(document, "metadata", {})}
    return str(document)


class LangChainHandler:
    """Duck-typed LangChain/LangGraph callback handler that records spans.

    Pass an instance as ``callbacks=[LangChainHandler()]`` or via
    ``jl.integrations.langchain_handler()``. No LangChain import is required.
    """

    def __init__(self) -> None:
        self._spans: dict[str, telemetry.Span] = {}

    def _start(
        self,
        run_id: Any,
        parent_run_id: Any,
        *,
        name: str,
        kind: str,
        input: Any,
        attributes: dict[str, Any] | None = None,
    ) -> telemetry.Span | None:
        if not telemetry._active():
            return None
        parent = self._spans.get(str(parent_run_id)) if parent_run_id is not None else None
        trace_id = parent.trace_id if parent is not None else telemetry._trace_id.get()
        parent_span_id = parent.span_id if parent is not None else telemetry._parent_span_id.get()
        span = telemetry.Span(
            name,
            kind,
            trace_id=trace_id,
            parent_span_id=parent_span_id,
            input=input,
            attributes=attributes or {},
        )
        self._spans[str(run_id)] = span
        return span

    def _end(self, run_id: Any, output: Any = None, *, error: BaseException | None = None) -> None:
        span = self._spans.pop(str(run_id), None)
        if span is None:
            return
        if error is not None:
            _mark_exception(span, error)
        elif output is not None:
            span.output = output
        span.record()

    def _error(self, error: Any, *, run_id: Any, **kwargs: Any) -> None:
        exc = error if isinstance(error, BaseException) else RuntimeError(str(error))
        self._end(run_id, error=exc)

    def on_chain_start(
        self,
        serialized: Any,
        inputs: Any,
        *,
        run_id: Any,
        parent_run_id: Any = None,
        name: str | None = None,
        **kwargs: Any,
    ) -> None:
        chain_name = name or _get(serialized, "name") or "chain"
        self._start(
            run_id,
            parent_run_id,
            name=f"chain:{chain_name}",
            kind="CHAIN",
            input=inputs,
            attributes={"langchain.chain": chain_name},
        )

    def on_chain_end(self, outputs: Any, *, run_id: Any, **kwargs: Any) -> None:
        self._end(run_id, outputs)

    def on_chain_error(self, error: Any, *, run_id: Any, **kwargs: Any) -> None:
        self._error(error, run_id=run_id, **kwargs)

    def _llm_model(self, serialized: Any, kwargs: dict[str, Any]) -> str:
        params = kwargs.get("invocation_params") or {}
        return str(_get(params, "model_name") or _get(params, "model") or _get(serialized, "name") or "unknown")

    def _llm_provider(self, serialized: Any, model: str) -> str:
        ident = " ".join(
            [str(x) for x in (_get(serialized, "id") or [])] + [str(_get(serialized, "name") or ""), str(model)]
        ).lower()
        for provider in ("openai", "anthropic", "google", "bedrock", "cohere", "mistral", "ollama"):
            if provider in ident:
                return provider
        if "claude" in ident:
            return "anthropic"
        if "gemini" in ident:
            return "google"
        if "gpt-" in ident or ident.startswith("o1") or ident.startswith("o3"):
            return "openai"
        return "unknown"

    def on_llm_start(
        self,
        serialized: Any,
        prompts: Any,
        *,
        run_id: Any,
        parent_run_id: Any = None,
        **kwargs: Any,
    ) -> None:
        model = self._llm_model(serialized, kwargs)
        provider = self._llm_provider(serialized, model)
        self._start(
            run_id,
            parent_run_id,
            name=f"llm:{model}",
            kind="LLM",
            input={"prompts": prompts},
            attributes={"llm.model_name": model, "llm.system": provider},
        )

    def on_chat_model_start(
        self,
        serialized: Any,
        messages: Any,
        *,
        run_id: Any,
        parent_run_id: Any = None,
        **kwargs: Any,
    ) -> None:
        model = self._llm_model(serialized, kwargs)
        provider = self._llm_provider(serialized, model)
        normalized = (
            [[_message_to_dict(m) for m in batch] for batch in messages] if isinstance(messages, list) else messages
        )
        if isinstance(normalized, list) and len(normalized) == 1 and isinstance(normalized[0], list):
            normalized = normalized[0]
        self._start(
            run_id,
            parent_run_id,
            name=f"llm:{model}",
            kind="LLM",
            input={"messages": normalized},
            attributes={"llm.model_name": model, "llm.system": provider},
        )

    def _normalize_response(self, response: Any) -> dict[str, Any]:
        if isinstance(response, dict):
            llm_output = response.get("llm_output") or {}
            usage = _usage_dict(_get(llm_output, "token_usage"))
            text = None
            generations = response.get("generations")
            if isinstance(generations, list) and generations:
                first = generations[0]
                if isinstance(first, list) and first:
                    first = first[0]
                message = _get(first, "message") or first
                if message is not None:
                    text = _get(message, "content", _get(message, "text"))
                if text is None:
                    text = _get(first, "text")
            out: dict[str, Any] = {}
            model_name = _get(llm_output, "model_name") or _get(llm_output, "model")
            if model_name:
                out["model"] = model_name
            if text is not None:
                out["text"] = _text_blocks(text) if not isinstance(text, str) else text
            if usage:
                out["usage"] = usage
            return out
        return {"text": str(response)}

    def on_llm_end(self, response: Any, *, run_id: Any, **kwargs: Any) -> None:
        span = self._spans.get(str(run_id))
        if span is not None and telemetry._active():
            normalized = self._normalize_response(response)
            span.output = normalized
            fallback = str(span.attributes.get("llm.model_name") or "unknown")
            provider = str(span.attributes.get("llm.system") or "unknown")
            telemetry.enrich_llm(span, normalized, f"{provider}:{normalized.get('model') or fallback}")
        self._end(run_id)

    def on_llm_error(self, error: Any, *, run_id: Any, **kwargs: Any) -> None:
        self._error(error, run_id=run_id, **kwargs)

    def on_tool_start(
        self,
        serialized: Any,
        input_str: Any,
        *,
        run_id: Any,
        parent_run_id: Any = None,
        inputs: Any = None,
        **kwargs: Any,
    ) -> None:
        tool_name = _get(serialized, "name") or kwargs.get("name") or "tool"
        self._start(
            run_id,
            parent_run_id,
            name=f"tool:{tool_name}",
            kind="TOOL",
            input=inputs if inputs is not None else input_str,
            attributes={"tool.name": tool_name},
        )

    def on_tool_end(self, output: Any, *, run_id: Any, **kwargs: Any) -> None:
        self._end(run_id, output)

    def on_tool_error(self, error: Any, *, run_id: Any, **kwargs: Any) -> None:
        self._error(error, run_id=run_id, **kwargs)

    def on_retriever_start(
        self,
        serialized: Any,
        query: Any,
        *,
        run_id: Any,
        parent_run_id: Any = None,
        **kwargs: Any,
    ) -> None:
        retriever_name = _get(serialized, "name") or "retriever"
        self._start(
            run_id,
            parent_run_id,
            name=f"retriever:{retriever_name}",
            kind="RETRIEVER",
            input={"query": query},
            attributes={"retriever.name": retriever_name},
        )

    def on_retriever_end(self, documents: Any, *, run_id: Any, **kwargs: Any) -> None:
        if isinstance(documents, list):
            documents = [_document_to_dict(d) for d in documents]
        self._end(run_id, documents)

    def on_retriever_error(self, error: Any, *, run_id: Any, **kwargs: Any) -> None:
        self._error(error, run_id=run_id, **kwargs)


def langchain_handler() -> LangChainHandler:
    """Create a LangChain/LangGraph callback handler for Jackline telemetry."""
    return LangChainHandler()
