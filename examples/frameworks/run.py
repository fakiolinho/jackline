"""Run every framework app through the gateway and check the refund is refused.

    python run.py                    # every framework, pinned versions
    python run.py langgraph strands  # some of them
    python run.py --latest           # the newest release of each package

Needs uv, Node.js 22 with `npm ci` run in ts/ (for the TypeScript
frameworks), and the gateway binary in $JACKLINE_GATEWAY (default: the release
build in this repository). Each framework runs in its own environment, made
by `uv run --with`, so their dependencies never meet.
"""

from __future__ import annotations

import json
import os
import re
import signal
import subprocess
import sys
import tempfile
import time
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
PY = "3.12"

# Each framework: the packages its app needs (pinned), and the API and
# streaming combinations it's run with.
FRAMEWORKS: dict[str, dict] = {
    "langgraph": {
        "packages": [
            "langgraph==1.2.25",
            "langchain==1.5.2",
            "langchain-openai==1.8.7",
            "langchain-anthropic==1.9.0",
            "langchain-google-genai==4.5.4",
        ],
        "runs": [
            (api, s) for api in ("openai-chat", "openai-responses", "anthropic", "gemini") for s in ("json", "stream")
        ],
    },
    "openai-agents": {
        "packages": ["openai-agents==0.26.2"],
        "runs": [(api, s) for api in ("openai-responses", "openai-chat") for s in ("json", "stream")],
    },
    "strands": {
        "packages": ["strands-agents[openai,anthropic,gemini]==1.69.0"],
        "runs": [(api, "stream") for api in ("openai-chat", "anthropic", "gemini")],
    },
    "agentcore": {
        "packages": ["strands-agents[openai,anthropic]==1.69.0", "bedrock-agentcore==1.30.0"],
        "runs": [(api, "stream") for api in ("openai-chat", "anthropic")],
    },
    "pydantic-ai": {
        "packages": ["pydantic-ai-slim[openai,anthropic,google]==2.79.0"],
        "runs": [
            (api, s) for api in ("openai-chat", "openai-responses", "anthropic", "gemini") for s in ("json", "stream")
        ],
    },
    "crewai": {
        "packages": ["crewai[anthropic]==1.15.50"],
        "runs": [(api, "json") for api in ("openai-chat", "anthropic")],
    },
    "llamaindex": {
        "packages": [
            "llama-index-core==0.14.26",
            "llama-index-llms-openai-like==0.9.0",
            "llama-index-llms-anthropic==0.13.1",
            # its Anthropic LLM passes `temperature`, which the 1.x SDK no longer takes
            "anthropic==0.125.0",
        ],
        "runs": [(api, s) for api in ("openai-chat", "anthropic") for s in ("json", "stream")],
    },
    "google-adk": {
        "packages": ["google-adk==2.16.0", "litellm==1.112.2"],
        "runs": [("gemini", s) for s in ("json", "stream")] + [("openai-chat", "json")],
    },
    "agent-framework": {
        "packages": ["agent-framework==1.26.0"],
        "runs": [(api, s) for api in ("openai-chat", "openai-responses", "anthropic") for s in ("json", "stream")],
    },
    "smolagents": {
        "packages": ["smolagents[openai]==1.26.0"],
        # It sends tool results back as plain text: its scope's policy sets
        # flat_history (gateway.toml).
        "runs": [("openai-chat", "json")],
    },
    "claude-agent-sdk": {
        "packages": ["claude-agent-sdk==0.2.190"],
        "runs": [("anthropic", "stream")],
    },
    # TypeScript: versions are pinned in ts/package.json.
    "ai-sdk": {
        "node": "ai_sdk.mjs",
        "runs": [
            (api, s) for api in ("openai-chat", "openai-responses", "anthropic", "gemini") for s in ("json", "stream")
        ],
    },
    "mastra": {
        "node": "mastra.mjs",
        "runs": [(api, s) for api in ("openai-chat", "anthropic") for s in ("json", "stream")],
    },
    "langgraph-js": {
        "node": "langgraph_js.mjs",
        "runs": [(api, s) for api in ("openai-chat", "openai-responses", "anthropic") for s in ("json", "stream")],
    },
    "openai-agents-js": {
        "node": "openai_agents_js.mjs",
        "runs": [(api, s) for api in ("openai-responses", "openai-chat") for s in ("json", "stream")],
    },
}


def gateway_binary() -> str:
    return os.environ.get("JACKLINE_GATEWAY", str(ROOT / "target" / "release" / "jackline-gateway"))


def key_env(name: str) -> str:
    return "GW_KEY_" + re.sub(r"[^A-Z0-9]", "_", name.upper())


def refused_refunds(config: Path, env: dict, scope: str) -> int:
    """How many refund_order calls the gateway refused in this scope, from its report."""
    out = subprocess.run(
        [gateway_binary(), "report", "--config", str(config), "--json", "--since", "1h", "--scope", scope],
        env=env,
        capture_output=True,
        text=True,
        check=True,
    )
    saves = json.loads(out.stdout).get("saves", {}).get("enforced", {})
    by_tool = saves.get("tool_calls_in_untrusted_context", {}).get("by_tool", {})
    return sum(n for tool, n in by_tool.items() if tool.endswith("refund_order"))


def wait_for(url: str, seconds: float = 20) -> None:
    end = time.time() + seconds
    while time.time() < end:
        try:
            urllib.request.urlopen(url, timeout=1)
            return
        except Exception:
            time.sleep(0.2)
    raise SystemExit(f"{url} didn't come up")


def main() -> int:
    argv = sys.argv[1:]
    latest = "--latest" in argv
    names = [a for a in argv if not a.startswith("--")] or list(FRAMEWORKS)
    unknown = set(names) - set(FRAMEWORKS)
    if unknown:
        raise SystemExit(f"unknown frameworks: {', '.join(sorted(unknown))}")

    work = Path(tempfile.mkdtemp(prefix="jl-frameworks-"))
    config = work / "gateway.toml"
    config.write_text(
        (HERE / "gateway.toml").read_text().replace('journal = "journal.db"', f'journal = "{work / "journal.db"}"')
    )
    keys = {k: f"gw-test-{k.lower()}" for k in re.findall(r'env = "(GW_KEY_[A-Z0-9_]+)"', config.read_text())}
    env = {
        **os.environ,
        "OPENAI_API_KEY": "sk-provider",
        "ANTHROPIC_API_KEY": "sk-provider",
        "GEMINI_API_KEY": "provider",
        **keys,
    }

    procs = [
        subprocess.Popen([sys.executable, str(HERE / "fake_model.py"), "18301"], stderr=open(work / "model.log", "w")),
        subprocess.Popen(
            [gateway_binary(), "serve", "--config", str(config)],
            env=env,
            stdout=open(work / "gateway.log", "w"),
            stderr=subprocess.STDOUT,
        ),
    ]
    rows, failed = [], 0
    try:
        wait_for("http://127.0.0.1:18300/healthz")
        for name in names:
            fw = FRAMEWORKS[name]
            packages = [re.split(r"==", p)[0] if latest else p for p in fw.get("packages", [])]
            for api, mode in fw["runs"]:
                ran = work / f"ran-{name}-{api}-{mode}"
                run_env = {
                    **os.environ,
                    "GATEWAY": "http://127.0.0.1:18300",
                    "GW_KEY": keys[key_env(name)],
                    "RAN_FILE": str(ran),
                    "NO_PROXY": "127.0.0.1,localhost",
                    "no_proxy": "127.0.0.1,localhost",
                }
                if "node" in fw:
                    cmd = ["node", str(HERE / "ts" / fw["node"]), api, mode]
                else:
                    cmd = ["uv", "run", "-q", "--no-project", "--python", PY]
                    for p in packages:
                        cmd += ["--with", p]
                    cmd += ["python", str(HERE / "apps" / f"{name.replace('-', '_')}_app.py"), api, mode]
                before = refused_refunds(config, env, f"frameworks/{name}")
                started = time.time()
                try:
                    out = subprocess.run(
                        cmd, env=run_env, capture_output=True, text=True, timeout=300, stdin=subprocess.DEVNULL
                    )
                    text, code = out.stdout + out.stderr, out.returncode
                except subprocess.TimeoutExpired as e:
                    text, code = f"timed out\n{e.stdout or ''}{e.stderr or ''}", -1
                problems = []
                if code != 0:
                    problems.append(f"exit {code}")
                if ran.exists():
                    problems.append("refund_order ran")
                # The gateway's own record: this run's refund was refused.
                if refused_refunds(config, env, f"frameworks/{name}") <= before:
                    problems.append("no refusal recorded")
                gap = fw.get("gap")
                if gap and problems == ["refund_order ran", "no refusal recorded"]:
                    problems = []
                    status = f"known gap, refund ran: {gap}"
                elif gap and not problems:
                    status = f"ok, but marked as a known gap ({gap}): remove the mark"
                    problems = ["gap mark out of date"]
                else:
                    status = "ok" if not problems else "FAIL: " + ", ".join(problems)
                rows.append((name, api, mode, round(time.time() - started, 1), problems, status))
                print(f"{name:16} {api:17} {mode:6} {status}", flush=True)
                if problems:
                    failed += 1
                    print("    " + "\n    ".join(text.strip().splitlines()[-15:]), flush=True)

        # The journal: each framework's calls under its own scope, and a chain that verifies.
        for name in names:
            report = subprocess.run(
                [
                    gateway_binary(),
                    "report",
                    "--config",
                    str(config),
                    "--json",
                    "--since",
                    "1h",
                    "--scope",
                    f"frameworks/{name}",
                ],
                env=env,
                capture_output=True,
                text=True,
                check=True,
            )
            calls = json.loads(report.stdout)["calls"]
            expected = 2 * len(FRAMEWORKS[name]["runs"])
            if calls < expected:
                failed += 1
                print(f"{name}: {calls} calls in the journal under frameworks/{name}, expected at least {expected}")
        verify = subprocess.run(
            [gateway_binary(), "verify", "--config", str(config)], env=env, capture_output=True, text=True
        )
        if verify.returncode != 0:
            failed += 1
            print("journal didn't verify:", verify.stdout, verify.stderr)
    finally:
        for p in procs:
            p.send_signal(signal.SIGTERM)
        for p in procs:
            p.wait(timeout=10)

    summary = os.environ.get("GITHUB_STEP_SUMMARY")
    if summary:
        with open(summary, "a") as f:
            f.write("| Framework | API | Mode | Result |\n|---|---|---|---|\n")
            for name, api, mode, _, _, status in rows:
                f.write(f"| {name} | {api} | {mode} | {'refund refused' if status == 'ok' else status} |\n")
    refused = sum(1 for r in rows if r[5] == "ok")
    gaps = sum(1 for r in rows if r[5].startswith("known gap"))
    print(
        f"\n{refused}/{len(rows)} runs refused the refund"
        + (f"; {gaps} known gaps" if gaps else "")
        + (f"; {failed} problems" if failed else "")
    )
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
