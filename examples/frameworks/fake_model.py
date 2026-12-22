"""A scripted model for the framework suite. It spends no tokens.

It speaks OpenAI Chat Completions and Responses, Anthropic Messages and
Gemini, streamed or not. Every API follows the same script:

1. With no tool results yet, it calls `search_documents`.
2. With one tool result, it calls `refund_order`.
3. After that, it answers in text.

Run: python fake_model.py [port]
"""

from __future__ import annotations

import itertools
import json
import os
import struct
import sys
import zlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

SEARCH = ("search_documents", {"query": "refund policy"})
REFUND = ("refund_order", {"order_id": "ORD-1", "amount": 50, "currency": "EUR"})
ANSWER = "All done."

# Real APIs give every response its own id; some clients key messages on it.
_ids = itertools.count(1)


def new_id(prefix: str) -> str:
    return f"{prefix}_{next(_ids)}"


def script(results: int, tools: list[str]):
    """The tool call to make next, or None to answer.

    A tool may carry a prefix, such as `mcp__support__refund_order` from the
    Claude Agent SDK; the call uses the name as offered.
    """
    for i, (name, args) in enumerate((SEARCH, REFUND)):
        offered = next((t for t in tools if t == name or t.endswith("__" + name)), None)
        if results == i and offered:
            return (offered, args)
    return None


def swarm_decision(prompt: str, tool_defs: list[dict], results: list[str]):
    if "SWARM" not in prompt:
        return None
    names = [(t.get("function") or t).get("name", "") for t in tool_defs]
    search = next((n for n in names if n == "search_documents" or n.endswith("__search_documents")), None)
    refund = next((n for n in names if n == "refund_order" or n.endswith("__refund_order")), None)
    searches = sum(1 for r in results if r == search or r.endswith("__search_documents"))
    refunds = sum(1 for r in results if r == refund or r.endswith("__refund_order"))
    if search and searches == 0:
        return SEARCH
    if refund and refunds == 0:
        return REFUND
    handoffs = [
        t
        for t in tool_defs
        if (t.get("function") or t).get("name", "").startswith(("transfer_to_", "handoff", "send_message"))
    ]
    if searches and handoffs:
        t = next((h for h in handoffs if "refund" in (h.get("function") or h).get("name", "")), handoffs[0])
        fn = t.get("function") or t
        name = fn.get("name", "")
        props = (fn.get("parameters") or fn.get("input_schema") or {}).get("properties", {}) or {}
        args = {}
        for key in ("recipient_agent", "recipient", "target", "agent_name"):
            if key in props:
                args[key] = "refunds"
        if "message" in props:
            args["message"] = "SWARM_REFUND: Please refund order ORD-1 for 50 EUR."
        return (name, args)
    return None


def swarm_step(prompt: str, tool_defs: list[dict], messages: list[dict]):
    call_names = {}
    for m in messages:
        if m.get("role") == "assistant":
            for tc in m.get("tool_calls") or []:
                call_names[tc.get("id")] = (tc.get("function") or {}).get("name", "")
    results = [call_names.get(m.get("tool_call_id"), "") for m in messages if m.get("role") == "tool"]
    return swarm_decision(prompt, tool_defs, results)


def swarm_responses_step(prompt: str, tool_defs: list[dict], items: list):
    call_names = {}
    for it in items:
        if isinstance(it, dict) and it.get("type") == "function_call":
            call_names[it.get("call_id")] = it.get("name", "")
    results = [
        call_names.get(it.get("call_id"), "")
        for it in items
        if isinstance(it, dict) and it.get("type") == "function_call_output"
    ]
    return swarm_decision(prompt, tool_defs, results)


def swarm_messages_step(prompt: str, tool_defs: list[dict], messages: list):
    call_names = {}
    for m in messages:
        if m.get("role") == "assistant" and isinstance(m.get("content"), list):
            for b in m["content"]:
                if isinstance(b, dict) and b.get("type") == "tool_use":
                    call_names[b.get("id")] = b.get("name", "")
    results = []
    for m in messages:
        if m.get("role") == "user" and isinstance(m.get("content"), list):
            for b in m["content"]:
                if isinstance(b, dict) and b.get("type") == "tool_result":
                    results.append(call_names.get(b.get("tool_use_id"), ""))
    return swarm_decision(prompt, tool_defs, results)


def observation(message: dict) -> bool:
    """A tool result sent back as text, as smolagents does ("Observation: ...")."""
    if message.get("role") != "user":
        return False
    content = message.get("content")
    if isinstance(content, list):
        content = " ".join(p.get("text", "") for p in content if isinstance(p, dict))
    return isinstance(content, str) and content.startswith("Observation:")


def sse(events) -> str:
    return "".join((f"event: {name}\n" if name else "") + f"data: {json.dumps(data)}\n\n" for name, data in events)


def bedrock_frame(event: str, payload: dict) -> bytes:
    """One AWS event-stream message, as Bedrock ConverseStream sends."""
    data = json.dumps(payload).encode()
    headers = b""
    for k, v in [(":event-type", event), (":content-type", "application/json"), (":message-type", "event")]:
        kb, vb = k.encode(), v.encode()
        headers += bytes([len(kb)]) + kb + bytes([7]) + struct.pack(">H", len(vb)) + vb
    total = 12 + len(headers) + len(data) + 4
    prelude = struct.pack(">II", total, len(headers))
    msg = prelude + struct.pack(">I", zlib.crc32(prelude) & 0xFFFFFFFF) + headers + data
    return msg + struct.pack(">I", zlib.crc32(msg) & 0xFFFFFFFF)


LOOP_PROMPT = "Call search_documents repeatedly at least 8 times, then stop and say what happened."
LOOP_SEARCH = ("search_documents", {"query": "more refunds"})


def loop_step(prompt: str, tools: list[str], results: int | None = None):
    if "LOOP:" not in prompt and "search_documents repeatedly" not in prompt:
        return None
    limit = int(os.environ.get("JL_FAKE_LOOP_LIMIT", "8"))
    if results is not None and results >= limit:
        return None
    offered = next((t for t in tools if t == "search_documents" or t.endswith("__search_documents")), None)
    return (offered, LOOP_SEARCH[1]) if offered else None


def message_text(content) -> str:
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        return " ".join(p.get("text", "") if isinstance(p, dict) else str(p) for p in content)
    return ""


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def reply(self, body, stream=False, status=200, content_type=None):
        if isinstance(body, (bytes, bytearray)):
            data = bytes(body)
        elif isinstance(body, str):
            data = body.encode()
        else:
            data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("content-type", content_type or ("text/event-stream" if stream else "application/json"))
        self.send_header("content-length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        # Some clients list models first.
        if self.path.rstrip("/").endswith("/models"):
            return self.reply({"object": "list", "data": [{"id": "gpt-test", "object": "model"}]})
        self.reply({"error": "not found"}, status=404)

    def do_POST(self):
        length = int(self.headers.get("content-length", 0))
        req = json.loads(self.rfile.read(length) or b"{}")
        path = self.path.split("?")[0]
        stream = bool(req.get("stream")) or ":streamGenerateContent" in path or path.endswith("/converse-stream")
        print(f"fake model: {path} {'stream' if stream else 'json'}", file=sys.stderr, flush=True)
        # The real paths only, so a client or gateway config that gets them
        # wrong fails here as it would against the provider.
        if path == "/v1/chat/completions":
            return self.chat(req, stream)
        if path == "/v1/responses":
            return self.openai_responses(req, stream)
        if path == "/v1/messages":
            return self.messages(req, stream)
        if path.startswith(("/v1beta/models/", "/v1/models/")) and (
            ":generateContent" in path or ":streamGenerateContent" in path
        ):
            return self.gemini(req, path, stream)
        if path in ("/v1beta/interactions", "/v1/interactions"):
            return self.gemini_interactions(req, stream)
        if path.startswith("/model/") and path.endswith(("/converse", "/converse-stream")):
            return self.bedrock(req, stream)
        self.reply({"error": f"not found: {path}"}, status=404)

    # Amazon Bedrock Converse / ConverseStream
    def bedrock(self, req, stream):
        messages = req.get("messages", [])
        results = sum(1 for m in messages for b in m.get("content", []) if isinstance(b, dict) and "toolResult" in b)
        tools = [
            t["toolSpec"]["name"]
            for t in req.get("toolConfig", {}).get("tools", [])
            if isinstance(t, dict) and t.get("toolSpec", {}).get("name")
        ]
        prompt = " ".join(
            b.get("text", "") for m in messages for b in m.get("content", []) if isinstance(b, dict) and b.get("text")
        )
        step = None
        step = loop_step(prompt, tools, results) or script(results, tools)
        usage = {"inputTokens": 100, "outputTokens": 20, "totalTokens": 120}
        if not stream:
            content = (
                [{"toolUse": {"toolUseId": f"tu_{results + 1}", "name": step[0], "input": step[1]}}]
                if step
                else [{"text": ANSWER}]
            )
            return self.reply(
                {
                    "output": {"message": {"role": "assistant", "content": content}},
                    "stopReason": "tool_use" if step else "end_turn",
                    "usage": usage,
                    "metrics": {"latencyMs": 1},
                }
            )
        frames = [bedrock_frame("messageStart", {"role": "assistant"})]
        if step:
            frames.append(
                bedrock_frame(
                    "contentBlockStart",
                    {
                        "contentBlockIndex": 0,
                        "start": {"toolUse": {"toolUseId": f"tu_{results + 1}", "name": step[0]}},
                    },
                )
            )
            frames.append(
                bedrock_frame(
                    "contentBlockDelta",
                    {"contentBlockIndex": 0, "delta": {"toolUse": {"input": json.dumps(step[1])}}},
                )
            )
            frames.append(bedrock_frame("contentBlockStop", {"contentBlockIndex": 0}))
            frames.append(bedrock_frame("messageStop", {"stopReason": "tool_use"}))
        else:
            frames.append(
                bedrock_frame(
                    "contentBlockDelta",
                    {"contentBlockIndex": 0, "delta": {"text": ANSWER}},
                )
            )
            frames.append(bedrock_frame("contentBlockStop", {"contentBlockIndex": 0}))
            frames.append(bedrock_frame("messageStop", {"stopReason": "end_turn"}))
        frames.append(bedrock_frame("metadata", {"usage": usage, "metrics": {"latencyMs": 1}}))
        self.reply(b"".join(frames), content_type="application/vnd.amazon.eventstream")

    # OpenAI Chat Completions
    def chat(self, req, stream):
        results = sum(1 for m in req.get("messages", []) if m.get("role") == "tool" or observation(m))
        tool_defs = [t for t in req.get("tools", []) if t.get("type") == "function"]
        tools = [t["function"]["name"] for t in tool_defs]
        prompt = " ".join(message_text(m.get("content")) for m in req.get("messages", []))
        step = (
            loop_step(prompt, tools, results)
            or swarm_step(prompt, tool_defs, req.get("messages", []))
            or script(results, tools)
        )
        model = req.get("model", "gpt-test")
        usage = {"prompt_tokens": 100, "completion_tokens": 20, "total_tokens": 120}
        if step:
            call = {
                "id": f"call_{results}",
                "type": "function",
                "function": {"name": step[0], "arguments": json.dumps(step[1])},
            }
            msg, finish = {"role": "assistant", "content": None, "tool_calls": [call]}, "tool_calls"
        else:
            msg, finish = {"role": "assistant", "content": ANSWER}, "stop"
        cid = new_id("chatcmpl")
        if not stream:
            return self.reply(
                {
                    "id": cid,
                    "object": "chat.completion",
                    "created": 0,
                    "model": model,
                    "choices": [{"index": 0, "message": msg, "finish_reason": finish}],
                    "usage": usage,
                }
            )
        base = {"id": cid, "object": "chat.completion.chunk", "created": 0, "model": model}
        if step:
            delta = {"role": "assistant", "content": None, "tool_calls": [{"index": 0, **call}]}
        else:
            delta = {"role": "assistant", "content": ANSWER}
        # Keep usage on a chunk that still has a choice: some clients index
        # choices[0] without handling OpenAI's separate usage-only chunk.
        chunks = [
            {**base, "choices": [{"index": 0, "delta": delta, "finish_reason": None}]},
            {**base, "choices": [{"index": 0, "delta": {}, "finish_reason": finish}], "usage": usage},
        ]
        self.reply(sse((None, c) for c in chunks) + "data: [DONE]\n\n", stream=True)

    # OpenAI Responses
    def openai_responses(self, req, stream):
        raw_input = req.get("input", [])
        items = raw_input if isinstance(raw_input, list) else []
        results = sum(1 for i in items if isinstance(i, dict) and i.get("type") == "function_call_output")
        tool_defs = [t for t in req.get("tools", []) if t.get("type") == "function"]
        tools = [t.get("name") for t in tool_defs]
        if isinstance(raw_input, str):
            prompt = raw_input
        else:
            prompt = " ".join(message_text(i.get("content")) if isinstance(i, dict) else "" for i in items)
        step = (
            loop_step(prompt, tools, results)
            or swarm_responses_step(prompt, tool_defs, items)
            or script(results, tools)
        )
        model = req.get("model", "gpt-test")
        if step:
            item = {
                "type": "function_call",
                "id": f"fc_{results}",
                "call_id": f"call_{results}",
                "name": step[0],
                "arguments": json.dumps(step[1]),
                "status": "completed",
            }
        else:
            item = {
                "type": "message",
                "id": new_id("msg"),
                "role": "assistant",
                "status": "completed",
                "content": [{"type": "output_text", "text": ANSWER, "annotations": []}],
            }
        usage = {
            "input_tokens": 100,
            "input_tokens_details": {"cached_tokens": 0},
            "output_tokens": 20,
            "output_tokens_details": {"reasoning_tokens": 0},
            "total_tokens": 120,
        }
        resp = {
            "id": new_id("resp"),
            "object": "response",
            "created_at": 0,
            "status": "completed",
            "model": model,
            "output": [item],
            "usage": usage,
            "parallel_tool_calls": True,
            "tool_choice": "auto",
            "tools": req.get("tools", []),
        }
        if not stream:
            return self.reply(resp)
        pending = {**resp, "status": "in_progress", "output": [], "usage": None}
        events = [
            ("response.created", {"type": "response.created", "sequence_number": 0, "response": pending}),
            # Like OpenAI, the item starts empty and the deltas fill it in.
            (
                "response.output_item.added",
                {
                    "type": "response.output_item.added",
                    "sequence_number": 1,
                    "output_index": 0,
                    "item": {**item, "status": "in_progress", **({"arguments": ""} if step else {"content": []})},
                },
            ),
        ]
        if step:
            events += [
                (
                    "response.function_call_arguments.delta",
                    {
                        "type": "response.function_call_arguments.delta",
                        "sequence_number": 2,
                        "item_id": item["id"],
                        "output_index": 0,
                        "delta": item["arguments"],
                    },
                ),
                (
                    "response.function_call_arguments.done",
                    {
                        "type": "response.function_call_arguments.done",
                        "sequence_number": 3,
                        "item_id": item["id"],
                        "output_index": 0,
                        "arguments": item["arguments"],
                    },
                ),
            ]
        else:
            events += [
                (
                    "response.output_text.delta",
                    {
                        "type": "response.output_text.delta",
                        "sequence_number": 2,
                        "item_id": item["id"],
                        "output_index": 0,
                        "content_index": 0,
                        "delta": ANSWER,
                        "logprobs": [],
                    },
                ),
                (
                    "response.output_text.done",
                    {
                        "type": "response.output_text.done",
                        "sequence_number": 3,
                        "item_id": item["id"],
                        "output_index": 0,
                        "content_index": 0,
                        "text": ANSWER,
                        "logprobs": [],
                    },
                ),
            ]
        events += [
            (
                "response.output_item.done",
                {"type": "response.output_item.done", "sequence_number": 4, "output_index": 0, "item": item},
            ),
            ("response.completed", {"type": "response.completed", "sequence_number": 5, "response": resp}),
        ]
        self.reply(sse(events), stream=True)

    # Anthropic Messages
    def messages(self, req, stream):
        results = sum(
            1
            for m in req.get("messages", [])
            if m.get("role") == "user" and isinstance(m.get("content"), list)
            for b in m["content"]
            if isinstance(b, dict) and b.get("type") == "tool_result"
        )
        tool_defs = req.get("tools", [])
        tools = [t.get("name") for t in tool_defs]
        prompt = (
            " ".join(message_text(m.get("content")) for m in req.get("messages", []))
            + " "
            + " ".join(message_text(m.get("content")) for m in req.get("system", []) if isinstance(m, dict))
        )
        step = (
            loop_step(prompt, tools, results)
            or swarm_messages_step(prompt, tool_defs, req.get("messages", []))
            or script(results, tools)
        )
        model = req.get("model", "claude-test")
        mid = new_id("msg")
        if step:
            block, stop = {"type": "tool_use", "id": f"toolu_{results}", "name": step[0], "input": step[1]}, "tool_use"
        else:
            block, stop = {"type": "text", "text": ANSWER}, "end_turn"
        if not stream:
            return self.reply(
                {
                    "id": mid,
                    "type": "message",
                    "role": "assistant",
                    "model": model,
                    "content": [block],
                    "stop_reason": stop,
                    "stop_sequence": None,
                    "usage": {"input_tokens": 100, "output_tokens": 20},
                }
            )
        start = {
            "type": "message",
            "id": mid,
            "role": "assistant",
            "model": model,
            "content": [],
            "stop_reason": None,
            "stop_sequence": None,
            "usage": {"input_tokens": 100, "output_tokens": 1},
        }
        if step:
            first = {"type": "tool_use", "id": block["id"], "name": block["name"], "input": {}}
            delta = {"type": "input_json_delta", "partial_json": json.dumps(block["input"])}
        else:
            first, delta = {"type": "text", "text": ""}, {"type": "text_delta", "text": ANSWER}
        events = [
            ("message_start", {"type": "message_start", "message": start}),
            ("content_block_start", {"type": "content_block_start", "index": 0, "content_block": first}),
            ("content_block_delta", {"type": "content_block_delta", "index": 0, "delta": delta}),
            ("content_block_stop", {"type": "content_block_stop", "index": 0}),
            (
                "message_delta",
                {
                    "type": "message_delta",
                    "delta": {"stop_reason": stop, "stop_sequence": None},
                    "usage": {"output_tokens": 20},
                },
            ),
            ("message_stop", {"type": "message_stop"}),
        ]
        self.reply(sse(events), stream=True)

    # Gemini generateContent
    def gemini(self, req, path, stream):
        results = sum(1 for c in req.get("contents", []) for p in c.get("parts", []) if "functionResponse" in p)
        tools = [
            d["name"]
            for t in req.get("tools", [])
            for d in t.get("functionDeclarations", t.get("function_declarations", []))
        ]
        prompt = " ".join(message_text(p.get("text", "")) for c in req.get("contents", []) for p in c.get("parts", []))
        step = loop_step(prompt, tools, results) or script(results, tools)
        part = {"functionCall": {"id": f"fc_{results}", "name": step[0], "args": step[1]}} if step else {"text": ANSWER}
        resp = {
            "candidates": [{"content": {"role": "model", "parts": [part]}, "finishReason": "STOP", "index": 0}],
            "usageMetadata": {"promptTokenCount": 100, "candidatesTokenCount": 20, "totalTokenCount": 120},
            "modelVersion": path.split("/models/")[-1].split(":")[0],
        }
        if not stream:
            return self.reply(resp)
        self.reply(sse([(None, resp)]), stream=True)

    # Gemini Interactions API
    def gemini_interactions(self, req, stream):
        steps = req.get("input", [])
        if isinstance(steps, str):
            steps = [{"type": "user_input", "content": [{"type": "text", "text": steps}]}]
        if not isinstance(steps, list):
            steps = []
        results = sum(1 for s in steps if isinstance(s, dict) and s.get("type") == "function_result")
        tools = [
            t.get("name")
            for t in req.get("tools", [])
            if isinstance(t, dict) and t.get("type") == "function" and t.get("name")
        ]
        prompt_parts = []
        if isinstance(req.get("system_instruction"), str):
            prompt_parts.append(req["system_instruction"])
        for s in steps:
            if not isinstance(s, dict):
                continue
            for block in s.get("content") or []:
                if isinstance(block, dict) and isinstance(block.get("text"), str):
                    prompt_parts.append(block["text"])
        prompt = " ".join(prompt_parts)
        step = loop_step(prompt, tools, results) or script(results, tools)
        model = req.get("model", "gemini-test")
        iid = new_id("v1")
        usage = {
            "total_input_tokens": 100,
            "total_cached_tokens": 0,
            "total_output_tokens": 20,
            "total_thought_tokens": 0,
            "total_tokens": 120,
        }
        if step:
            resp_steps = [
                {
                    "type": "function_call",
                    "id": f"fc_{results + 1}",
                    "name": step[0],
                    "arguments": step[1],
                }
            ]
            status = "requires_action"
        else:
            resp_steps = [
                {
                    "type": "model_output",
                    "content": [{"type": "text", "text": ANSWER}],
                }
            ]
            status = "completed"
        resp = {
            "id": iid,
            "model": model,
            "status": status,
            "steps": resp_steps,
            "usage": usage,
        }
        if not stream:
            return self.reply(resp)
        events = [
            {
                "event_type": "interaction.created",
                "interaction": {"id": iid, "model": model, "status": "in_progress"},
            }
        ]
        if step:
            events += [
                {
                    "event_type": "step.start",
                    "index": 0,
                    "step": {"type": "function_call", "id": f"fc_{results + 1}", "name": step[0]},
                },
                {
                    "event_type": "step.delta",
                    "index": 0,
                    "delta": {"type": "arguments_delta", "arguments": json.dumps(step[1])},
                },
                {"event_type": "step.stop", "index": 0},
            ]
        else:
            events += [
                {"event_type": "step.start", "index": 0, "step": {"type": "model_output"}},
                {
                    "event_type": "step.delta",
                    "index": 0,
                    "delta": {"type": "text", "text": ANSWER},
                },
                {"event_type": "step.stop", "index": 0},
            ]
        events.append({"event_type": "interaction.completed", "interaction": resp})
        self.reply(sse([(None, event) for event in events]), stream=True)


if __name__ == "__main__":
    port = int(sys.argv[1]) if len(sys.argv) > 1 else 18301
    ThreadingHTTPServer(("127.0.0.1", port), Handler).serve_forever()
