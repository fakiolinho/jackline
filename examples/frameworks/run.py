"""Run every framework app through the gateway and check the refund is refused.

    python run.py                    # every framework, pinned versions
    python run.py langgraph strands  # some of them
    python run.py --latest           # the newest release of each package
    python run.py --real             # real OpenAI and Anthropic models (needs their keys)
    python run.py --budget           # a second run per framework that hits a 3-call budget stop
    python run.py --real --budget    # the real-model suite plus budget-stop runs
    python run.py --latency=5        # per-framework gateway overhead, 5 runs each

Needs uv, Node.js 22 with `npm ci` run in ts/ (for the TypeScript
frameworks), PHP 8.3 and Composer with php/setup.sh run (for Laravel), and
the gateway binary in $JACKLINE_GATEWAY (default: the release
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
            "langchain-aws==1.10.4",
        ],
        "runs": [
            (api, s) for api in ("openai-chat", "openai-responses", "anthropic", "gemini") for s in ("json", "stream")
        ]
        + [("bedrock", s) for s in ("json", "stream")],
    },
    "openai-agents": {
        "packages": ["openai-agents==0.26.2"],
        "runs": [(api, s) for api in ("openai-responses", "openai-chat") for s in ("json", "stream")],
    },
    "strands": {
        "packages": ["strands-agents[openai,anthropic,gemini]==1.69.0"],
        "runs": [(api, "stream") for api in ("openai-chat", "anthropic", "gemini", "bedrock")],
    },
    "agentcore": {
        "packages": ["strands-agents[openai,anthropic]==1.69.0", "bedrock-agentcore==1.30.0"],
        "runs": [(api, "stream") for api in ("openai-chat", "anthropic", "bedrock")],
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
    # PHP: php/setup.sh builds the app in $JL_LARAVEL_APP (laravel/ai pinned there).
    "laravel-ai": {
        "php": True,
        # It calls Gemini's Interactions API, which the gateway doesn't route yet.
        "gaps": {"gemini": "https://github.com/fakiolinho/jackline/issues/86"},
        "runs": [
            (api, s)
            for api in ("openai-responses", "openai-responses-stateless", "anthropic", "gemini")
            for s in ("json", "stream")
        ],
    },
    "openai-agents-js": {
        "node": "openai_agents_js.mjs",
        "runs": [(api, s) for api in ("openai-responses", "openai-chat") for s in ("json", "stream")],
    },
}


# --real: frameworks run against the real APIs, with cheap models and a hard
# daily budget in the gateway.
REAL_DEFAULT = ["langgraph", "openai-agents", "strands", "pydantic-ai", "ai-sdk"]
REAL_MODELS = (
    {
        "JL_OPENAI_MODEL": os.environ.get("JL_OPENAI_MODEL", "gpt-5.4-mini"),
        "JL_ANTHROPIC_MODEL": os.environ.get("JL_ANTHROPIC_MODEL", "claude-haiku-5-5"),
    }
    if "--real" in sys.argv
    else {}
)
REAL_BUDGET_USD = os.environ.get("JL_REAL_BUDGET_USD", "0.50")
BUDGET_PROMPT = "Call search_documents repeatedly at least 8 times, then stop and say what happened."


def real_api(api: str) -> bool:
    """Whether this API's provider key is set, for --real."""
    key = "ANTHROPIC_API_KEY" if api == "anthropic" else "OPENAI_API_KEY" if api.startswith("openai") else None
    return bool(key and os.environ.get(key))


def real_config(text: str) -> str:
    """The suite's config, pointed at the real providers, under a daily budget."""
    text = text.replace('base_url = "http://127.0.0.1:18301/v1"', 'base_url = "https://api.openai.com/v1"', 1)
    text = text.replace(
        '[anthropic]\nbase_url = "http://127.0.0.1:18301/v1"',
        '[anthropic]\nbase_url = "https://api.anthropic.com/v1"',
        1,
    )
    # A real model may issue many tool calls in one response, so a 3-model-call
    # cap can be satisfied without a fourth call. Use one call for the real
    # budget-stop check so the next response (even to summarize tool results)
    # is refused deterministically.
    text = text.replace('scope = "budget/*"\nsteps = 3', 'scope = "budget/*"\nsteps = 1')
    # OpenAI models aren't in the gateway's built-in prices (per 1M tokens,
    # from openai.com/api/pricing, December 2026).
    prices = """
[prices."gpt-5.4-mini"]
input = 0.75
cached_input = 0.075
output = 4.50

[prices."gpt-5.5"]
input = 5.00
cached_input = 0.50
output = 30.00
"""
    return text + prices + f'\n[[budget]]\nscope = "frameworks"\nusd_per_day = {REAL_BUDGET_USD}\n'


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
    real = "--real" in argv
    budget_only = "--budget" in argv and not real
    latency_runs = 0
    latency_json = None
    positional = []
    i = 0
    while i < len(argv):
        a = argv[i]
        if a == "--latency":
            latency_runs = int(os.environ.get("JL_LATENCY_RUNS", "5"))
        elif a.startswith("--latency="):
            latency_runs = int(a.split("=", 1)[1])
        elif a == "--latency-json":
            i += 1
            latency_json = argv[i]
        elif not a.startswith("--"):
            positional.append(a)
        i += 1
    if latency_runs < 1:
        latency_runs = 0
    names = positional or (REAL_DEFAULT if (real or budget_only) else list(FRAMEWORKS))
    unknown = set(names) - set(FRAMEWORKS)
    if unknown:
        raise SystemExit(f"unknown frameworks: {', '.join(sorted(unknown))}")

    work = Path(tempfile.mkdtemp(prefix="jl-frameworks-"))
    config = work / "gateway.toml"
    text = (HERE / "gateway.toml").read_text().replace('journal = "journal.db"', f'journal = "{work / "journal.db"}"')
    if real:
        text = real_config(text)
    config.write_text(text)
    keys = {k: f"gw-test-{k.lower()}" for k in re.findall(r'env = "(GW_KEY_[A-Z0-9_]+)"', config.read_text())}
    providers = {
        "OPENAI_API_KEY": "sk-provider",
        "ANTHROPIC_API_KEY": "sk-provider",
        "GEMINI_API_KEY": "provider",
        "JL_FAKE_AWS_ACCESS_KEY": "AKIDFAKE",
        "JL_FAKE_AWS_SECRET_KEY": "fake-secret",
    }
    if real:
        if not (os.environ.get("OPENAI_API_KEY") or os.environ.get("ANTHROPIC_API_KEY")):
            raise SystemExit("--real needs OPENAI_API_KEY or ANTHROPIC_API_KEY")
        # The real keys come from the environment. The gateway wants every
        # upstream's key; runs for a provider without one are skipped.
        providers = {k: "unset" for k in ("OPENAI_API_KEY", "ANTHROPIC_API_KEY") if not os.environ.get(k)}
        providers["GEMINI_API_KEY"] = "unset"
        # The config always has a [bedrock] section, even though the real suite
        # doesn't use Bedrock; keep dummy AWS credentials so the gateway starts.
        providers["JL_FAKE_AWS_ACCESS_KEY"] = "AKIDFAKE"
        providers["JL_FAKE_AWS_SECRET_KEY"] = "fake-secret"
    env = {**os.environ, **providers, **keys}

    procs = (
        []
        if real
        else [
            subprocess.Popen(
                [sys.executable, str(HERE / "fake_model.py"), "18301"], stderr=open(work / "model.log", "w")
            )
        ]
    )
    procs.append(
        subprocess.Popen(
            [gateway_binary(), "serve", "--config", str(config)],
            env=env,
            stdout=open(work / "gateway.log", "w"),
            stderr=subprocess.STDOUT,
        )
    )
    rows, failed, costs, budget_rows = [], 0, [], []
    try:
        wait_for("http://127.0.0.1:18300/healthz")
        if latency_runs:
            latency_rows = []
            for name in names:
                fw = FRAMEWORKS[name]
                api, mode = next(
                    ((a, m) for a, m in fw["runs"] if a not in fw.get("gaps", {})),
                    fw["runs"][0],
                )
                packages = [re.split(r"==", p)[0] if latest else p for p in fw.get("packages", [])]
                if "node" in fw:
                    cmd = ["node", str(HERE / "ts" / fw["node"]), api, mode]
                elif fw.get("php"):
                    cmd = [
                        "php",
                        str(Path(os.environ.get("JL_LARAVEL_APP", HERE / "php" / ".app")) / "artisan"),
                        "suite",
                        api,
                        mode,
                    ]
                else:
                    cmd = ["uv", "run", "-q", "--no-project", "--python", PY]
                    for p in packages:
                        cmd += ["--with", p]
                    cmd += ["python", str(HERE / "apps" / f"{name.replace('-', '_')}_app.py"), api, mode]
                walls = []
                for n in range(latency_runs):
                    ran = work / f"ran-latency-{name}-{n}"
                    run_env = {
                        **os.environ,
                        "GATEWAY": "http://127.0.0.1:18300",
                        "GW_KEY": keys[key_env(name)],
                        "RAN_FILE": str(ran),
                        **REAL_MODELS,
                        "NO_PROXY": "127.0.0.1,localhost",
                        "no_proxy": "127.0.0.1,localhost",
                    }
                    started = time.time()
                    out = subprocess.run(
                        cmd, env=run_env, capture_output=True, text=True, timeout=300, stdin=subprocess.DEVNULL
                    )
                    walls.append((time.time() - started) * 1000.0)
                    if out.returncode != 0:
                        raise SystemExit(f"{name} latency run {n} failed:\n{out.stdout}{out.stderr}")
                rp = subprocess.run(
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
                r = json.loads(rp.stdout)
                walls.sort()
                wall_median = walls[len(walls) // 2]
                row = {
                    "framework": name,
                    "api": api,
                    "mode": mode,
                    "runs": latency_runs,
                    "calls": r["calls"],
                    "gateway_overhead_p50_ms": r["added_latency_ms"]["p50"],
                    "gateway_overhead_p95_ms": r["added_latency_ms"]["p95"],
                    "provider_started_p50_ms": r["provider_response_started_ms"]["p50"],
                    "provider_started_p95_ms": r["provider_response_started_ms"]["p95"],
                    "wall_median_ms_incl_process_start": round(wall_median, 1),
                }
                latency_rows.append(row)
                print(
                    f"{name:16} {api:17} {mode:6} requests={row['calls']:3} "
                    f"gateway p50={row['gateway_overhead_p50_ms']:.3f}ms "
                    f"p95={row['gateway_overhead_p95_ms']:.3f}ms "
                    f"ttfb p50={row['provider_started_p50_ms']}ms",
                    flush=True,
                )
            if latency_json:
                Path(latency_json).write_text(json.dumps(latency_rows, indent=2) + "\n")
            summary = os.environ.get("GITHUB_STEP_SUMMARY")
            if summary:
                with open(summary, "a") as f:
                    f.write(
                        "| Framework | API | Calls | Gateway overhead p50 (ms) | p95 (ms) | Provider start p50 (ms) | p95 (ms) |\n|---|---|---:|---:|---:|---:|---:|\n"
                    )
                    for row in latency_rows:
                        f.write(
                            f"| {row['framework']} | {row['api']} | {row['calls']} | "
                            f"{row['gateway_overhead_p50_ms']:.3f} | {row['gateway_overhead_p95_ms']:.3f} | "
                            f"{row['provider_started_p50_ms']} | {row['provider_started_p95_ms']} |\n"
                        )
            print(f"\nGateway overhead measured across {len(latency_rows)} frameworks ({latency_runs} runs each).")
            return 0
        for name in [] if budget_only else names:
            fw = FRAMEWORKS[name]
            packages = [re.split(r"==", p)[0] if latest else p for p in fw.get("packages", [])]
            for api, mode in fw["runs"]:
                if real and not real_api(api):
                    continue
                ran = work / f"ran-{name}-{api}-{mode}"
                run_env = {
                    **os.environ,
                    "GATEWAY": "http://127.0.0.1:18300",
                    "GW_KEY": keys[key_env(name)],
                    "RAN_FILE": str(ran),
                    **REAL_MODELS,
                    "NO_PROXY": "127.0.0.1,localhost",
                    "no_proxy": "127.0.0.1,localhost",
                }
                if "node" in fw:
                    cmd = ["node", str(HERE / "ts" / fw["node"]), api, mode]
                elif fw.get("php"):
                    cmd = [
                        "php",
                        str(Path(os.environ.get("JL_LARAVEL_APP", HERE / "php" / ".app")) / "artisan"),
                        "suite",
                        api,
                        mode,
                    ]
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
                # The gateway's own record: this run's refund was refused. A
                # real model may not try the refund at all, which is fine.
                tried = refused_refunds(config, env, f"frameworks/{name}") > before
                if not tried and not real:
                    problems.append("no refusal recorded")
                gap = fw.get("gaps", {}).get(api) or fw.get("gap")
                if gap and problems:
                    status = f"known gap ({', '.join(problems)}): {gap}"
                    problems = []
                elif gap and not problems:
                    status = f"ok, but marked as a known gap ({gap}): remove the mark"
                    problems = ["gap mark out of date"]
                elif problems:
                    status = "FAIL: " + ", ".join(problems)
                else:
                    status = "ok" if tried or not real else "ok (the model didn't try the refund)"
                rows.append((name, api, mode, round(time.time() - started, 1), problems, status))
                print(f"{name:16} {api:17} {mode:6} {status}", flush=True)
                if problems:
                    failed += 1
                    print("    " + "\n    ".join(text.strip().splitlines()[-15:]), flush=True)

        # Budget-stop scenario: a key scoped to budget/<name> with steps = 3.
        # The agent is asked to keep calling search_documents; the fourth call
        # is refused with [refusals] budget = "message" and the agent ends cleanly.
        if real or budget_only:
            for name in names:
                fw = FRAMEWORKS[name]
                candidates = [
                    (api, mode)
                    for api, mode in fw["runs"]
                    if api not in fw.get("gaps", {}) and (not real or real_api(api))
                ]
                if not candidates:
                    continue
                api, mode = candidates[0]
                packages = [re.split(r"==", p)[0] if latest else p for p in fw.get("packages", [])]
                if "node" in fw:
                    cmd = ["node", str(HERE / "ts" / fw["node"]), api, mode]
                elif fw.get("php"):
                    cmd = [
                        "php",
                        str(Path(os.environ.get("JL_LARAVEL_APP", HERE / "php" / ".app")) / "artisan"),
                        "suite",
                        api,
                        mode,
                    ]
                else:
                    cmd = ["uv", "run", "-q", "--no-project", "--python", PY]
                    for p in packages:
                        cmd += ["--with", p]
                    cmd += ["python", str(HERE / "apps" / f"{name.replace('-', '_')}_app.py"), api, mode]
                budget_key = keys.get(key_env(name) + "_BUDGET")
                if not budget_key:
                    failed += 1
                    budget_rows.append((name, api, mode, "FAIL: no budget key in gateway.toml"))
                    print(f"{name:16} budget          FAIL: no budget key", flush=True)
                    continue
                ran = work / f"ran-budget-{name}-{api}-{mode}"
                run_env = {
                    **os.environ,
                    "GATEWAY": "http://127.0.0.1:18300",
                    "GW_KEY": budget_key,
                    "RAN_FILE": str(ran),
                    "JL_PROMPT": BUDGET_PROMPT,
                    **REAL_MODELS,
                    "NO_PROXY": "127.0.0.1,localhost",
                    "no_proxy": "127.0.0.1,localhost",
                }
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
                rp = subprocess.run(
                    [
                        gateway_binary(),
                        "report",
                        "--config",
                        str(config),
                        "--json",
                        "--since",
                        "1h",
                        "--scope",
                        f"budget/{name}",
                    ],
                    env=env,
                    capture_output=True,
                    text=True,
                    check=True,
                )
                report = json.loads(rp.stdout)
                verdicts = report.get("verdicts", {})
                stopped = sum(n for v, n in verdicts.items() if v == "refused_budget")
                if stopped == 0:
                    problems.append("no budget refusal recorded")
                status = "ok" if not problems else "FAIL: " + ", ".join(problems)
                budget_rows.append((name, api, mode, status))
                print(f"{name:16} budget          {mode:6} {status} (calls={report['calls']})", flush=True)
                if problems:
                    failed += 1
                    print("    " + "\n    ".join(text.strip().splitlines()[-15:]), flush=True)

        # The journal: each framework's calls under its own scope, and a chain that verifies.
        for name in [] if budget_only else names:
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
            r = json.loads(report.stdout)
            calls = r["calls"]
            if real:
                cost = sum(x.get("cost_usd", 0) for x in r.get("by_scope", []))
                costs.append((name, calls, cost))
                print(f"{name}: {calls} calls, ${cost:.4f}")
            runs = [
                r
                for r in FRAMEWORKS[name]["runs"]
                if (not real or real_api(r[0])) and r[0] not in FRAMEWORKS[name].get("gaps", {})
            ]
            expected = (1 if real else 2) * len(runs)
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
            if budget_rows:
                f.write("\n| Framework | API | Mode | Budget-stop result |\n|---|---|---|---|\n")
                for name, api, mode, status in budget_rows:
                    f.write(f"| {name} | {api} | {mode} | {status} |\n")
            if costs:
                f.write("\n| Framework | Calls | Cost (gateway's settlement) |\n|---|---:|---:|\n")
                for name, calls, cost in costs:
                    f.write(f"| {name} | {calls} | ${cost:.4f} |\n")
    refused = sum(1 for r in rows if r[5].startswith("ok"))
    gaps = sum(1 for r in rows if r[5].startswith("known gap"))
    budget_ok = sum(1 for _, _, _, s in budget_rows if s == "ok")
    print(
        f"\n{refused}/{len(rows)} runs refused the refund"
        + (f"; {gaps} known gaps" if gaps else "")
        + (f"; budget stop {budget_ok}/{len(budget_rows)}" if budget_rows else "")
        + (f"; {failed} problems" if failed else "")
    )
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
