"""A scripted model for the framework suite. It spends no tokens.

It speaks OpenAI Chat Completions and Responses, Anthropic Messages and
Gemini, streamed or not. Every API follows the same script:

1. With no tool results yet, it calls `search_documents`.
2. With one tool result, it calls `refund_order`.
3. After that, it answers in text.

Run: python fake_model.py [port]
"""

import itertools
import json
import sys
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


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def reply(self, body, stream=False, status=200):
        data = (body if isinstance(body, str) else json.dumps(body)).encode()
        self.send_response(status)
        self.send_header("content-type", "text/event-stream" if stream else "application/json")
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
        stream = bool(req.get("stream")) or ":streamGenerateContent" in path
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
        self.reply({"error": f"not found: {path}"}, status=404)

    # OpenAI Chat Completions
    def chat(self, req, stream):
        results = sum(1 for m in req.get("messages", []) if m.get("role") == "tool" or observation(m))
        tools = [t["function"]["name"] for t in req.get("tools", []) if t.get("type") == "function"]
        step = script(results, tools)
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
        chunks = [
            {**base, "choices": [{"index": 0, "delta": delta, "finish_reason": None}]},
            {**base, "choices": [{"index": 0, "delta": {}, "finish_reason": finish}]},
            {**base, "choices": [], "usage": usage},
        ]
        self.reply(sse((None, c) for c in chunks) + "data: [DONE]\n\n", stream=True)

    # OpenAI Responses
    def openai_responses(self, req, stream):
        items = req.get("input", [])
        items = items if isinstance(items, list) else []
        results = sum(1 for i in items if isinstance(i, dict) and i.get("type") == "function_call_output")
        tools = [t.get("name") for t in req.get("tools", []) if t.get("type") == "function"]
        step = script(results, tools)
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
        tools = [t.get("name") for t in req.get("tools", [])]
        step = script(results, tools)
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
        step = script(results, tools)
        part = {"functionCall": {"id": f"fc_{results}", "name": step[0], "args": step[1]}} if step else {"text": ANSWER}
        resp = {
            "candidates": [{"content": {"role": "model", "parts": [part]}, "finishReason": "STOP", "index": 0}],
            "usageMetadata": {"promptTokenCount": 100, "candidatesTokenCount": 20, "totalTokenCount": 120},
            "modelVersion": path.split("/models/")[-1].split(":")[0],
        }
        if not stream:
            return self.reply(resp)
        self.reply(sse([(None, resp)]), stream=True)


if __name__ == "__main__":
    port = int(sys.argv[1]) if len(sys.argv) > 1 else 18301
    ThreadingHTTPServer(("127.0.0.1", port), Handler).serve_forever()
