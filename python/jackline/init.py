"""Scaffold a local Jackline project: gateway config, env example, DevTools page."""

from __future__ import annotations

from pathlib import Path
from typing import Any

__all__ = ["FRAMEWORK_SNIPPETS", "scaffold"]

FRAMEWORK_SNIPPETS: dict[str, str] = {
    "generic": """# Point any OpenAI-compatible client at the gateway:\n# base_url="http://127.0.0.1:8080/v1", api_key=GATEWAY_KEY\n# or export:\n#   OPENAI_BASE_URL=http://127.0.0.1:8080/v1\n#   OPENAI_API_KEY=<your gateway key>""",
    "langgraph": """from langchain_openai import ChatOpenAI\n\nllm = ChatOpenAI(\n    model="gpt-5.4-mini",\n    base_url="http://127.0.0.1:8080/v1",\n    api_key=os.environ["GATEWAY_KEY"],\n)""",
    "strands": """from strands.models.openai import OpenAIModel\n\nmodel = OpenAIModel(\n    client_args={"base_url": "http://127.0.0.1:8080/v1", "api_key": os.environ["GATEWAY_KEY"]},\n    model_id="gpt-5.4-mini",\n)""",
    "openai-agents": """from openai import AsyncOpenAI\nfrom agents import OpenAIResponsesModel, set_tracing_disabled\n\nclient = AsyncOpenAI(base_url="http://127.0.0.1:8080/v1", api_key=os.environ["GATEWAY_KEY"])\nmodel = OpenAIResponsesModel(model="gpt-5.4-mini", openai_client=client)\nset_tracing_disabled(True)""",
    "pydantic-ai": """from pydantic_ai.models.openai import OpenAIChatModel\nfrom pydantic_ai.providers.openai import OpenAIProvider\n\nmodel = OpenAIChatModel(\n    "gpt-5.4-mini",\n    provider=OpenAIProvider(base_url="http://127.0.0.1:8080/v1", api_key=os.environ["GATEWAY_KEY"]),\n)""",
    "crewai": """from crewai import LLM\n\nllm = LLM(model="openai/gpt-5.4-mini", base_url="http://127.0.0.1:8080/v1", api_key=os.environ["GATEWAY_KEY"])""",
    "llamaindex": """from llama_index.llms.openai_like import OpenAILike\n\nllm = OpenAILike(\n    model="gpt-5.4-mini",\n    api_base="http://127.0.0.1:8080/v1",\n    api_key=os.environ["GATEWAY_KEY"],\n    is_chat_model=True,\n    is_function_calling_model=True,\n)""",
    "vercel-ai": """import { createOpenAI } from "@ai-sdk/openai";\n\nconst openai = createOpenAI({\n  baseURL: "http://127.0.0.1:8080/v1",\n  apiKey: process.env.GATEWAY_KEY,\n});\nconst model = openai.responses("gpt-5.4-mini");""",
    "mastra": """import { createOpenAI } from "@ai-sdk/openai";\n\nconst model = createOpenAI({\n  baseURL: "http://127.0.0.1:8080/v1",\n  apiKey: process.env.GATEWAY_KEY,\n}).responses("gpt-5.4-mini");""",
    "langgraph-js": """import { ChatOpenAI } from "@langchain/openai";\n\nconst llm = new ChatOpenAI({\n  model: "gpt-5.4-mini",\n  apiKey: process.env.GATEWAY_KEY,\n  configuration: { baseURL: "http://127.0.0.1:8080/v1" },\n});""",
    "openai-agents-js": """import OpenAI from "openai";\nimport { OpenAIResponsesModel, setTracingDisabled } from "@openai/agents";\n\nconst client = new OpenAI({ baseURL: "http://127.0.0.1:8080/v1", apiKey: process.env.GATEWAY_KEY });\nconst model = new OpenAIResponsesModel(client, "gpt-5.4-mini");\nsetTracingDisabled(true);""",
    "laravel": """# .env\nOPENAI_URL=http://127.0.0.1:8080/v1\nOPENAI_API_KEY=gw-local-demo\nOPENAI_STORE=false""",
    "claude-agent-sdk": """ClaudeAgentOptions(\n    env={"ANTHROPIC_BASE_URL": "http://127.0.0.1:8080", "ANTHROPIC_API_KEY": os.environ["GATEWAY_KEY"]},\n    ...\n)""",
    "google-adk": """from google.adk.models.google_llm import Gemini\n\nmodel = Gemini(model="gemini-3-pro", base_url="http://127.0.0.1:8080")  # GOOGLE_API_KEY=GATEWAY_KEY""",
    "microsoft-agent-framework": """from agent_framework.openai import OpenAIResponsesClient\n\nclient = OpenAIResponsesClient(\n    model="gpt-5.4-mini",\n    base_url="http://127.0.0.1:8080/v1",\n    api_key=os.environ["GATEWAY_KEY"],\n)""",
    "smolagents": """from smolagents import OpenAIServerModel\n\nmodel = OpenAIServerModel(\n    model_id="gpt-5.4-mini",\n    api_base="http://127.0.0.1:8080/v1",\n    api_key=os.environ["GATEWAY_KEY"],\n)""",
}

_CONFIG_TEMPLATE = """# Jackline gateway config scaffolded by `jackline init`.
listen = "127.0.0.1:8080"
mode = "enforce"
journal = "runs.db"
default_policy = "support"
default_max_output_tokens = 512

[upstream]
base_url = "https://api.openai.com/v1"
api_key_env = "OPENAI_API_KEY"

[auth]
# The agent gets this gateway key, never the provider key.
keys = [{{ env = "GATEWAY_KEY", scope = "{scope}" }}]

[policy.support]
allow_tools = ["search_documents", "refund_order"]

[policy.support.tool.search_documents]
output_label = "untrusted"

[policy.support.tool.refund_order]
requires_trusted = true
# Ask a human instead of refusing by uncommenting:
# otherwise = "approve"
# [approvals]
# webhook_url = "http://127.0.0.1:18999/approve"
# timeout_seconds = 60

[prices."gpt-5.4-mini"]
input = 0.75
cached_input = 0.075
output = 4.50
"""

_ENV_EXAMPLE = """# Provider key stays in the gateway; the agent only sees GATEWAY_KEY.
OPENAI_API_KEY=
GATEWAY_KEY=gw-local-demo
# Optional: used by DevTools approvals proxy (`jackline dev` reads [admin] key_env).
JACKLINE_ADMIN_KEY=
"""

_DEVTOOLS_HTML = """<!doctype html>
<html lang="en">
  <head>
    <meta charset="utf-8" />
    <title>My app with Jackline</title>
    <style>
      body {{ font-family: system-ui, sans-serif; margin: 2rem; }}
    </style>
  </head>
  <body>
    <h1>Agent app</h1>
    <p>Run <code>jackline dev --config jackline.toml</code>, then reload this page.</p>
    <script src="http://127.0.0.1:8011/embed.js"></script>
    <jackline-devtools-drawer port="8011" side="right" width="520px" label="Jackline"></jackline-devtools-drawer>
  </body>
</html>
"""


def scaffold(
    directory: str | Path = ".",
    *,
    framework: str = "generic",
    scope: str | None = None,
    force: bool = False,
) -> dict[str, Any]:
    """Write ``jackline.toml``, ``.env.example`` and ``devtools.html``.

    Existing target files are refused unless ``force=True``. Prints no output;
    returns the created paths, chosen scope and framework snippet.
    """
    if framework not in FRAMEWORK_SNIPPETS:
        choices = ", ".join(sorted(FRAMEWORK_SNIPPETS))
        raise ValueError(f"unknown framework `{framework}`; choose one of: {choices}")
    target = Path(directory)
    chosen_scope = (scope or f"agents/{target.resolve().name or 'agent'}").strip()
    if not chosen_scope:
        raise ValueError("scope must not be empty")
    if (
        len(chosen_scope) > 256
        or any(ord(c) < 32 or c in '"\\' for c in chosen_scope)
        or chosen_scope.startswith("/")
        or chosen_scope.endswith("/")
    ):
        raise ValueError("scope must be a printable scope path without quotes or leading/trailing slashes")
    target.mkdir(parents=True, exist_ok=True)
    files = {
        "config": target / "jackline.toml",
        "env": target / ".env.example",
        "devtools": target / "devtools.html",
    }
    existing = [p.name for p in files.values() if p.exists()]
    if existing and not force:
        raise ValueError(f"{', '.join(existing)} already exists in {target}; pass --force to overwrite")
    files["config"].write_text(_CONFIG_TEMPLATE.format(scope=chosen_scope), encoding="utf-8")
    files["env"].write_text(_ENV_EXAMPLE, encoding="utf-8")
    files["devtools"].write_text(_DEVTOOLS_HTML, encoding="utf-8")
    return {
        "directory": str(target.resolve()),
        "files": [str(p.resolve()) for p in files.values()],
        "scope": chosen_scope,
        "framework": framework,
        "snippet": FRAMEWORK_SNIPPETS[framework],
        "next": [
            "cp .env.example .env  # fill OPENAI_API_KEY",
            "export GATEWAY_KEY=gw-local-demo",
            "jackline dev --config jackline.toml",
        ],
    }
