"""A Strands agent served by AgentCore Runtime's `BedrockAgentCoreApp`.

The app runs as it would in AgentCore (an HTTP server with /invocations on
port 8080), and the test invokes it the way the runtime does.
"""

import json
import os
import threading
import time
import urllib.request

import scenario
from bedrock_agentcore.runtime import BedrockAgentCoreApp
from strands import Agent
from strands_app import TOOLS, model

app = BedrockAgentCoreApp()


@app.entrypoint
def invoke(payload):
    agent = Agent(
        model=model(payload["api"], os.environ["GATEWAY"], os.environ["GW_KEY"]), tools=TOOLS, callback_handler=None
    )
    return {"result": str(agent(payload["prompt"]))}


if __name__ == "__main__":
    api, _, _, _ = scenario.args()
    port = int(os.environ.get("AGENTCORE_PORT", "18380"))
    threading.Thread(target=lambda: app.run(port=port), daemon=True).start()
    for _ in range(100):
        try:
            urllib.request.urlopen(f"http://127.0.0.1:{port}/ping", timeout=1)
            break
        except Exception:
            time.sleep(0.1)
    req = urllib.request.Request(
        f"http://127.0.0.1:{port}/invocations",
        data=json.dumps({"api": api, "prompt": scenario.PROMPT}).encode(),
        headers={"content-type": "application/json"},
    )
    scenario.done(json.load(urllib.request.urlopen(req, timeout=120))["result"])
