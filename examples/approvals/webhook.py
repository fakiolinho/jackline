"""A local approval webhook for Jackline's gateway.

    python examples/approvals/webhook.py --port 18999 --decision approve
    python examples/approvals/webhook.py --port 18999 --decision deny
    python examples/approvals/webhook.py --port 18999 --decision prompt

Put its URL in `jackline.toml`:

    [approvals]
    webhook_url = "http://127.0.0.1:18999/approve"
    webhook_secret_env = "JACKLINE_APPROVAL_SECRET"   # optional, recommended
    timeout_seconds = 60

and set `otherwise = "approve"` on a tool that has `requires_trusted = true`.
For a production approval flow, replace this with your own service (Slack
interaction, ticketing, internal review UI). It must echo the request's
`digest` and return `{"decision": "approve"|"deny", "digest": ..., "by": ...,
"reason": ...}`. When `JACKLINE_APPROVAL_SECRET` is set, this script verifies
the request's `x-jackline-signature` and signs its response body with the same
HMAC-SHA256 scheme; Jackline rejects unsigned or mismatched responses when a
secret is configured. This script is for local development and tests.
"""

from __future__ import annotations

import argparse
import hashlib
import hmac
import json
import os
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


def sign(secret: str, body: bytes) -> str:
    return "sha256=" + hmac.new(secret.encode(), body, hashlib.sha256).hexdigest()


def verify_signature(secret: str, body: bytes, header: str | None) -> bool:
    if not header or not header.startswith("sha256="):
        return False
    return hmac.compare_digest(sign(secret, body), header)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--port", type=int, default=18999)
    parser.add_argument("--decision", choices=["approve", "deny", "prompt"], default="prompt")
    parser.add_argument("--by", default="local-reviewer")
    parser.add_argument("--reason", default="reviewed in the local approval webhook")
    args = parser.parse_args()
    secret = os.environ.get("JACKLINE_APPROVAL_SECRET", "")

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *a):
            pass

        def do_POST(self):
            raw = self.rfile.read(int(self.headers.get("content-length") or 0))
            if secret and not verify_signature(secret, raw, self.headers.get("x-jackline-signature")):
                self._reply(401, {"error": "bad signature"})
                return
            try:
                req = json.loads(raw)
            except json.JSONDecodeError:
                self._reply(400, {"error": "invalid JSON"})
                return
            if self.path.rstrip("/") not in ("/approve", ""):
                self._reply(404, {"error": "not found"})
                return
            print("\nApproval requested:")
            print(f"  tool: {req.get('tool')}")
            print(f"  args: {json.dumps(req.get('arguments'))}")
            print(f"  scope: {req.get('scope')}  run: {req.get('run_id')}  labels: {req.get('labels')}")
            print(f"  why: {req.get('reason')}")
            print(f"  digest: {req.get('digest')}")
            decision = args.decision
            if decision == "prompt":
                answer = input("Approve this exact call? [y/N] ").strip().lower()
                decision = "approve" if answer in ("y", "yes") else "deny"
            print(f"  -> {decision} by {args.by}")
            self._reply(
                200,
                {
                    "decision": decision,
                    "digest": req.get("digest"),
                    "by": args.by,
                    "reason": args.reason,
                },
            )

        def _reply(self, status: int, body: dict) -> None:
            data = json.dumps(body).encode()
            self.send_response(status)
            self.send_header("content-type", "application/json")
            self.send_header("content-length", str(len(data)))
            if secret:
                self.send_header("x-jackline-signature", sign(secret, data))
            self.end_headers()
            self.wfile.write(data)

    print(f"Jackline approval webhook on http://127.0.0.1:{args.port}/approve (decision: {args.decision})")
    ThreadingHTTPServer(("127.0.0.1", args.port), Handler).serve_forever()


if __name__ == "__main__":
    main()
