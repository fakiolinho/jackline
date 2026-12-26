import { describe, expect, test } from "vitest";

import { buildGateArgs, parseGateReport } from "../src/gate.js";

describe("gate helper", () => {
  test("builds CLI arguments with journal and extra flags", () => {
    expect(buildGateArgs("cases.json")).toEqual(["--json", "gate", "cases.json"]);
    expect(buildGateArgs("cases.json", { journal: "runs.db", args: ["--judge-model", "app:judge"] })).toEqual([
      "--journal",
      "runs.db",
      "--json",
      "gate",
      "cases.json",
      "--judge-model",
      "app:judge",
    ]);
  });

  test("parses a gate report and rejects non-objects", () => {
    expect(parseGateReport('{"type":"jackline-ci-gate/1","ok":true}')).toEqual({
      type: "jackline-ci-gate/1",
      ok: true,
    });
    expect(parseGateReport('log line\n{"ok":false}')).toEqual({ ok: false });
    expect(parseGateReport("[]")).toBeNull();
    expect(parseGateReport("not json")).toBeNull();
  });
});
