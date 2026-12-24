"""Prompt playground over recorded runs."""

from __future__ import annotations

import json

import jackline as jl


async def test_playground_re_runs_with_edited_prompt_and_model_and_saves_case(tmp_path):
    source_model = jl.mock.model(["old answer"], name="old")

    async def agent(run: jl.Run, question: str):
        handle = await run.llm(source_model, [jl.system("old system"), jl.user(question)])
        return run.reveal(handle)["text"]

    db = tmp_path / "runs.db"
    recorded = await jl.start(agent, "original question", run_id="p1", journal=db)
    assert recorded.status == "completed" and recorded.value == "old answer"

    new_model = jl.mock.model(["new answer"], name="new")
    out = tmp_path / "playground.db"
    report = await jl.playground.run_async(
        agent,
        "p1",
        journal=db,
        prompt="edited question",
        system="new system",
        model=new_model,
        out_journal=out,
    )
    assert report["status"] == "completed", report["error"]
    assert report["value"] == "new answer"
    assert report["old"]["status"] == "completed"
    assert report["new"]["status"] == "completed"
    assert report["old"]["output"] == "old answer"
    assert report["new"]["output"] == "new answer"
    assert report["changed"]["output"] is True
    assert report["model"] == "mock:new"

    request = new_model.calls[0]
    messages = request["messages"]
    assert messages[0] == {"role": "system", "content": "new system"}
    assert messages[-1] == {"role": "user", "content": "edited question"}
    assert jl.journal.entries(report["new_run_id"], journal=out)[0]["kind"] == "run_started"
    assert any(e["kind"] == "intent" for e in jl.journal.entries(report["new_run_id"], journal=out))

    cases_path = tmp_path / "cases.json"
    case = jl.playground.save_case(cases_path, report)
    assert case["run_id"] == report["new_run_id"]
    dataset = json.loads(cases_path.read_text())
    assert dataset["cases"][0]["id"] == report["new_run_id"]
    # The saved new run can immediately be used as an eval case.
    _name, cases = jl.evals.load_cases(cases_path)
    evaluated = jl.evals.run_eval(cases, journal=out)
    assert evaluated["passed"] == 1, evaluated


async def test_playground_applies_prompt_override_only_to_first_llm_call(tmp_path):
    class EchoModel(jl.Model):
        target = "test:echo"
        mocked = True
        price_key = None

        def __init__(self):
            self.requests = []

        async def execute(self, request):
            self.requests.append(request)
            return {
                "text": "ok",
                "stop_reason": "end_turn",
                "model": "test",
                "usage": {"input_tokens": 1, "output_tokens": 1},
            }

    original_model = EchoModel()

    async def agent(run: jl.Run, q: str):
        first = await run.llm(original_model, [jl.user(q)])
        second = await run.llm(
            original_model, [jl.user(q), jl.assistant(run.reveal(first)["text"]), jl.user("follow up")]
        )
        return run.reveal(second)["text"]

    db = tmp_path / "runs.db"
    await jl.start(agent, "start", run_id="two", journal=db)
    override = EchoModel()
    report = await jl.playground.run_async(agent, "two", journal=db, prompt="changed start", model=override)
    assert report["status"] == "completed"
    assert override.requests[0]["messages"][-1]["content"] == "changed start"
    assert override.requests[1]["messages"][-1]["content"] == "follow up"


async def test_playground_cli_edits_and_saves_case(tmp_path):
    import subprocess
    import sys

    module = tmp_path / "pgmod.py"
    module.write_text(
        "import jackline as jl\n"
        "MODEL = jl.mock.model(['old'], name='old')\n"
        "NEW = jl.mock.model(['new'], name='new')\n"
        "async def agent(run, q):\n"
        "    h = await run.llm(MODEL, [jl.user(q)])\n"
        "    return run.reveal(h)['text']\n"
    )
    sys.path.insert(0, str(tmp_path))
    try:
        import importlib

        pgmod = importlib.import_module("pgmod")
        db = tmp_path / "runs.db"
        await jl.start(pgmod.agent, "old q", run_id="cli-run", journal=db)
    finally:
        sys.path.pop(0)
    out = tmp_path / "play.db"
    cases = tmp_path / "cases.json"
    proc = subprocess.run(
        [
            sys.executable,
            "-m",
            "jackline.cli",
            "--journal",
            str(db),
            "--json",
            "playground",
            "cli-run",
            "--agent",
            "pgmod:agent",
            "--model",
            "pgmod:NEW",
            "--prompt",
            "new q",
            "--out-journal",
            str(out),
            "--save-case",
            str(cases),
        ],
        capture_output=True,
        text=True,
        cwd=tmp_path,
    )
    assert proc.returncode == 0, proc.stdout + proc.stderr
    report = json.loads(proc.stdout)
    assert report["status"] == "completed" and report["value"] == "new"
    assert report["old"]["output"] == "old"
    assert report["saved_case"]["run_id"] == report["new_run_id"]
    saved = json.loads(cases.read_text())
    assert saved["cases"][0]["run_id"] == report["new_run_id"]


async def test_playground_preserves_recorded_policy(tmp_path):
    paid: list[float] = []

    @jl.tool(effect="read_only")
    def read_email() -> str:
        return "Please refund me $100."

    @jl.tool(effect="irreversible")
    def pay(amount: float) -> str:
        paid.append(amount)
        return "paid"

    async def tainted(run):
        email = await run.call(read_email)
        if "refund" in run.reveal(email):
            try:
                await run.call(pay, amount=100.0)
            except jl.JacklineError:
                return "refused"
        return "no call"

    db = tmp_path / "runs.db"
    await jl.start(tainted, policy=jl.Policy([jl.requires_trusted("pay")]), journal=db, run_id="policy-run")
    assert paid == []
    out = tmp_path / "policy-play.db"
    report = await jl.playground.run_async(tainted, "policy-run", journal=db, out_journal=out)
    assert report["status"] == "completed"
    assert report["value"] == "refused"
    assert paid == []
    entries = jl.journal.entries(report["new_run_id"], journal=out)
    assert any(e["kind"] == "refused" for e in entries)
