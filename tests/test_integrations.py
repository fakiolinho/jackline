"""Optional client/framework instrumentation helpers."""

from __future__ import annotations

import json
from types import SimpleNamespace

import pytest

import jackline as jl


@pytest.fixture(autouse=True)
def _reset_telemetry():
    jl.telemetry.reset()
    yield
    jl.telemetry.reset()


def _trace(tmp_path):
    path = tmp_path / "traces.jsonl"
    jl.telemetry.configure(path)
    return path


def _spans(path):
    return [json.loads(line) for line in path.read_text().splitlines()]


def test_instrument_openai_sync_and_idempotent(tmp_path):
    path = _trace(tmp_path)

    class Completions:
        def __init__(self):
            self.calls = []

        def create(self, *, model, messages, **kwargs):
            self.calls.append((model, messages, kwargs))
            return SimpleNamespace(
                model=model,
                choices=[SimpleNamespace(message=SimpleNamespace(content="hello"), finish_reason="stop")],
                usage=SimpleNamespace(prompt_tokens=10, completion_tokens=5, total_tokens=15),
            )

    class Client:
        def __init__(self):
            self.chat = SimpleNamespace(completions=Completions())

    client = Client()
    assert jl.integrations.instrument_client(client) is client
    # Instrumenting twice must not double-wrap the method.
    jl.integrations.instrument_openai(client)
    with jl.telemetry.span("root", kind="CHAIN"):
        response = client.chat.completions.create(model="gpt-test", messages=[{"role": "user", "content": "hi"}])
    assert response.choices[0].message.content == "hello"
    assert len(client.chat.completions.calls) == 1
    spans = _spans(path)
    root = next(s for s in spans if s["name"] == "root")
    llm = next(s for s in spans if s["kind"] == "LLM")
    assert llm["trace_id"] == root["trace_id"] and llm["parent_span_id"] == root["span_id"]
    assert llm["name"] == "llm:openai:gpt-test"
    assert llm["input"]["messages"] == [{"role": "user", "content": "hi"}]
    assert llm["output"]["text"] == "hello"
    attrs = llm["attributes"]
    assert attrs["llm.model_name"] == "gpt-test"
    assert attrs["llm.system"] == "openai"
    assert attrs["llm.token_count.prompt"] == 10
    assert attrs["llm.token_count.completion"] == 5
    assert attrs["llm.token_count.total"] == 15


async def test_instrument_anthropic_async_and_error(tmp_path):
    path = _trace(tmp_path)

    class Messages:
        async def create(self, *, model, messages, max_tokens=1024):
            if model == "boom":
                raise RuntimeError("upstream down")
            return SimpleNamespace(
                model=model,
                content=[SimpleNamespace(text="hi from claude")],
                stop_reason="end_turn",
                usage=SimpleNamespace(input_tokens=7, output_tokens=3),
            )

    client = SimpleNamespace(messages=Messages())
    jl.integrations.instrument_anthropic(client)
    result = await client.messages.create(model="claude-test", messages=[{"role": "user", "content": "hi"}])
    assert result.content[0].text == "hi from claude"
    with pytest.raises(RuntimeError):
        await client.messages.create(model="boom", messages=[{"role": "user", "content": "hi"}])
    spans = _spans(path)
    ok = next(s for s in spans if s["name"] == "llm:anthropic:claude-test")
    assert ok["output"]["text"] == "hi from claude"
    assert ok["attributes"]["llm.system"] == "anthropic"
    assert ok["attributes"]["llm.token_count.total"] == 10
    err = next(s for s in spans if s["name"] == "llm:anthropic:boom")
    assert err["status"] == "ERROR" and "upstream down" in err["error"]


async def test_instrument_mcp_vector_store_and_traced(tmp_path):
    path = _trace(tmp_path)

    class Session:
        async def call_tool(self, name, arguments=None):
            return {"content": [{"text": f"{name}:{arguments}"}]}

    session = Session()
    jl.integrations.instrument_mcp(session, name="docs")
    result = await session.call_tool("search", {"q": "beds"})
    assert result["content"][0]["text"] == "search:{'q': 'beds'}"

    class Store:
        def similarity_search(self, query, k=4):
            return [SimpleNamespace(page_content="bed", metadata={"id": "1"})]

    store = Store()
    jl.integrations.instrument_vector_store(store, name="catalog")
    docs = store.similarity_search("bed", k=2)
    assert docs[0].page_content == "bed"

    @jl.integrations.traced("custom.step", kind="CHAIN")
    async def step(value: str) -> str:
        return value.upper()

    assert await step("x") == "X"
    spans = _spans(path)
    tool = next(s for s in spans if s["kind"] == "TOOL")
    assert tool["name"] == "tool:mcp:docs/search" and tool["attributes"]["tool.name"] == "search"
    assert tool["output"]["content"][0]["text"].startswith("search:")
    retriever = next(s for s in spans if s["kind"] == "RETRIEVER")
    assert retriever["name"] == "retriever:catalog.similarity_search"
    assert retriever["input"] == {"args": ["bed"], "kwargs": {"k": 2}}
    assert retriever["output"][0]["page_content"] == "bed"
    custom = next(s for s in spans if s["name"] == "custom.step")
    assert custom["output"] == "X" and custom["attributes"]["code.function"] == "custom.step"


def test_langchain_handler_spans_tree_and_errors(tmp_path):
    path = _trace(tmp_path)
    handler = jl.integrations.langchain_handler()
    handler.on_chain_start({"name": "AgentExecutor"}, {"input": "hi"}, run_id="chain-1")
    handler.on_chat_model_start(
        {"name": "ChatOpenAI"},
        [[SimpleNamespace(type="human", content="hi")]],
        run_id="llm-1",
        parent_run_id="chain-1",
        invocation_params={"model_name": "gpt-lc"},
    )
    handler.on_llm_end(
        {
            "generations": [[SimpleNamespace(message=SimpleNamespace(content="hello"))]],
            "llm_output": {
                "model_name": "gpt-lc",
                "token_usage": {"prompt_tokens": 4, "completion_tokens": 2, "total_tokens": 6},
            },
        },
        run_id="llm-1",
    )
    handler.on_tool_start({"name": "lookup"}, "sku-1", run_id="tool-1", parent_run_id="chain-1")
    handler.on_tool_end("found", run_id="tool-1")
    handler.on_retriever_start({"name": "kb"}, "query", run_id="ret-1", parent_run_id="chain-1")
    handler.on_retriever_end([SimpleNamespace(page_content="doc", metadata={"id": "d1"})], run_id="ret-1")
    handler.on_chain_end({"output": "done"}, run_id="chain-1")

    spans = _spans(path)
    chain = next(s for s in spans if s["name"] == "chain:AgentExecutor")
    llm = next(s for s in spans if s["name"] == "llm:gpt-lc")
    tool = next(s for s in spans if s["name"] == "tool:lookup")
    retriever = next(s for s in spans if s["name"] == "retriever:kb")
    assert len({chain["trace_id"], llm["trace_id"], tool["trace_id"], retriever["trace_id"]}) == 1
    assert llm["parent_span_id"] == chain["span_id"] == tool["parent_span_id"] == retriever["parent_span_id"]
    assert llm["input"]["messages"] == [{"role": "user", "content": "hi"}]
    assert llm["output"]["text"] == "hello"
    assert llm["attributes"]["llm.system"] == "openai"
    assert llm["attributes"]["llm.token_count.total"] == 6
    assert tool["input"] == "sku-1" and tool["output"] == "found"
    assert retriever["output"] == [{"page_content": "doc", "metadata": {"id": "d1"}}]
    assert chain["output"] == {"output": "done"}

    # Errors record ERROR status instead of leaking a dangling span.
    handler.on_chain_start({"name": "Fail"}, {}, run_id="chain-2")
    handler.on_tool_start({"name": "broken"}, "x", run_id="tool-2", parent_run_id="chain-2")
    handler.on_tool_error(RuntimeError("nope"), run_id="tool-2")
    handler.on_chain_error("bad", run_id="chain-2")
    spans = _spans(path)
    err_tool = next(s for s in spans if s["name"] == "tool:broken")
    err_chain = next(s for s in spans if s["name"] == "chain:Fail")
    assert err_tool["status"] == "ERROR" and "nope" in err_tool["error"]
    assert err_chain["status"] == "ERROR" and "bad" in err_chain["error"]


def test_instrument_client_rejects_unknown():
    with pytest.raises(ValueError):
        jl.integrations.instrument_client(object())
