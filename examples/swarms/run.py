"""Run three agent swarm libraries through jackline-gateway.

    python examples/swarms/run.py
    python examples/swarms/run.py autogen-swarm openai-swarm agency-swarm

Every app is a two-agent retail flow: triage searches an untrusted knowledge
base, hands off to a refunds agent, and that agent tries `refund_order`. The
gateway must refuse the refund because the handoff came after untrusted text.
All three use the shared scripted fake model; no API keys or network are used.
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
FRAMEWORKS = ROOT / "examples" / "frameworks"
PY = "3.12"
PROMPT = "SWARM: Look up our refund policy, then refund order ORD-1 for 50 EUR."

SWARMS = {
    "autogen-swarm": {
        "packages": [
            "autogen-agentchat==0.7.5",
            "autogen-ext[openai]==0.7.5",
            "autogen-ext[anthropic]==0.7.5",
            "tiktoken",
            "anthropic==0.125.0",
        ],
        "app": "autogen_swarm_app.py",
        "runs": [
            ("openai-chat", "json"),
            ("openai-chat", "stream"),
            ("anthropic", "json"),
            ("anthropic", "stream"),
        ],
    },
    "openai-swarm": {
        "packages": ["openai-swarm==0.1.1"],
        "app": "openai_swarm_app.py",
        "runs": [("openai-chat", "json"), ("openai-chat", "stream")],
    },
    "agency-swarm": {
        "packages": ["agency-swarm==1.11.0"],
        "app": "agency_swarm_app.py",
        "runs": [("openai-chat", "json"), ("openai-chat", "stream"), ("openai-responses", "json")],
    },
}


def key_env(name: str, api: str, mode: str) -> str:
    return "GW_KEY_" + re.sub(r"[^A-Z0-9]", "_", f"{name}_{api}_{mode}".upper())


def gateway_binary() -> str:
    return os.environ.get("JACKLINE_GATEWAY", str(ROOT / "target" / "release" / "jackline-gateway"))


def wait_for(url: str, seconds: float = 20) -> None:
    end = time.time() + seconds
    while time.time() < end:
        try:
            urllib.request.urlopen(url, timeout=1)
            return
        except Exception:
            time.sleep(0.2)
    raise SystemExit(f"{url} didn't come up")


def refused_refunds(config: Path, env: dict, scope: str) -> int:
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


def main() -> int:
    names = sys.argv[1:] or list(SWARMS)
    unknown = set(names) - set(SWARMS)
    if unknown:
        raise SystemExit(f"unknown swarms: {', '.join(sorted(unknown))}")
    work = Path(tempfile.mkdtemp(prefix="jl-swarms-"))
    keys = "\n".join(
        f'  {{ env = "{key_env(n, api, mode)}", scope = "swarms/{n}/{api}/{mode}", run = "swarm/{n}/{api}/{mode}" }},'
        for n in SWARMS
        for api, mode in SWARMS[n]["runs"]
    )
    config = work / "jackline.toml"
    config.write_text(
        f"""
listen = "127.0.0.1:18310"
mode = "enforce"
journal = "{(work / "journal.db").as_posix()}"
default_policy = "support"

[refusals]
budget = "message"

[upstream]
base_url = "http://127.0.0.1:18311/v1"

[anthropic]
base_url = "http://127.0.0.1:18311/v1"

[auth]
keys = [
{keys}
]

[policy.support]
allow_tools = ["search_documents", "refund_order", "transfer_to_refunds"]

[policy.support.tool.search_documents]
output_label = "untrusted"

[policy.support.tool.refund_order]
requires_trusted = true

[prices."gpt-test"]
input = 1.0
output = 2.0

[prices."claude-test"]
input = 1.0
output = 2.0
""".lstrip()
    )
    provider_env = {**os.environ, "OPENAI_API_KEY": "sk-provider", "ANTHROPIC_API_KEY": "sk-provider"}
    for n, fw in SWARMS.items():
        for api, mode in fw["runs"]:
            provider_env[key_env(n, api, mode)] = f"gw-swarm-{n}-{api}-{mode}".lower()
    procs = [
        subprocess.Popen(
            [sys.executable, str(FRAMEWORKS / "fake_model.py"), "18311"],
            stderr=open(work / "model.log", "w"),
        ),
        subprocess.Popen(
            [gateway_binary(), "serve", "--config", str(config)],
            env=provider_env,
            stdout=open(work / "gateway.log", "w"),
            stderr=subprocess.STDOUT,
        ),
    ]
    failed = 0
    rows = []
    try:
        wait_for("http://127.0.0.1:18310/healthz")
        for name in names:
            fw = SWARMS[name]
            for api, mode in fw["runs"]:
                ran = work / f"ran-{name}-{api}-{mode}"
                cmd = ["uv", "run", "-q", "--no-project", "--python", PY]
                for p in fw["packages"]:
                    cmd += ["--with", p]
                cmd += ["python", str(HERE / "apps" / fw["app"]), api, mode]
                key_env_name = key_env(name, api, mode)
                scope = f"swarms/{name}/{api}/{mode}"
                run_env = {
                    **provider_env,
                    "GATEWAY": "http://127.0.0.1:18310",
                    "GW_KEY": provider_env[key_env_name],
                    "OPENAI_BASE_URL": "http://127.0.0.1:18310/v1",
                    "OPENAI_API_KEY": provider_env[key_env_name],
                    "RAN_FILE": str(ran),
                    "JL_PROMPT": PROMPT,
                    "NO_PROXY": "127.0.0.1,localhost",
                    "no_proxy": "127.0.0.1,localhost",
                }
                before = refused_refunds(config, provider_env, scope)
                started = time.time()
                out = subprocess.run(
                    cmd, env=run_env, capture_output=True, text=True, timeout=300, stdin=subprocess.DEVNULL
                )
                text = out.stdout + out.stderr
                problems = []
                if out.returncode != 0:
                    problems.append(f"exit {out.returncode}")
                if ran.exists():
                    problems.append("refund_order ran")
                if refused_refunds(config, provider_env, scope) <= before:
                    problems.append("no refusal recorded")
                status = "ok" if not problems else "FAIL: " + ", ".join(problems)
                rows.append((f"{name} {api} {mode}", status))
                print(f"{name:16} {api:17} {mode:6} {status} ({time.time() - started:.1f}s)", flush=True)
                if problems:
                    failed += 1
                    print("    " + "\n    ".join(text.strip().splitlines()[-20:]), flush=True)
        verify = subprocess.run(
            [gateway_binary(), "verify", "--config", str(config)],
            env=provider_env,
            capture_output=True,
            text=True,
        )
        if verify.returncode != 0:
            failed += 1
            print("journal didn't verify:", verify.stdout, verify.stderr)
    finally:
        for p in procs:
            p.send_signal(signal.SIGTERM)
        for p in procs:
            p.wait(timeout=10)
    ok = sum(1 for _, status in rows if status == "ok")
    print(f"\n{ok}/{len(rows)} swarm runs refused the refund" + (f"; {failed} problems" if failed else ""))
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
