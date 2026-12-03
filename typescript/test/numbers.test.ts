/**
 * JS has one number type; canonical CBOR distinguishes integers from floats.
 * The rule: an integral number with magnitude at most 2^53 - 1 is recorded as
 * an integer, any other number as a 64-bit float.
 */

import { describe, expect, test } from "vitest";

import * as jl from "../src/index.js";
import { tmpJournal } from "./helpers.js";

describe("the number rule", () => {
  test.each([
    [0, "00"],
    [-0, "00"],
    [23, "17"],
    [30, "181e"],
    [30.0, "181e"],
    [-1, "20"],
    [1_000, "1903e8"],
    [5_000_000_000, "1b000000012a05f200"],
    [Date.UTC(2026, 0, 1), "1b0000019b76daa800"],
    [Number.MAX_SAFE_INTEGER, "1b001fffffffffffff"],
    [-Number.MAX_SAFE_INTEGER, "3b001ffffffffffffe"],
  ])("%d is an integer", (n, hex) => {
    expect(jl.canonicalHex(n)).toBe(hex);
  });

  test.each([
    [1.5, "fb3ff8000000000000"],
    [42.5, "fb4045400000000000"],
    [0.1 + 0.2, "fb3fd3333333333334"],
    [2 ** 53, "fb4340000000000000"],
    [-(2 ** 60), "fbc3b0000000000000"],
    [1e300, "fb7e37e43c8800759c"],
  ])("%d is a float", (n, hex) => {
    expect(jl.canonicalHex(n)).toBe(hex);
  });

  test("nested values follow the same rule", () => {
    expect(jl.canonicalHex({ b: [2, 2.5], a: 1 })).toBe("a2616101616282" + "02" + "fb4004000000000000");
  });

  test("NaN and infinities can't be recorded", async () => {
    const echo = jl.tool({ name: "echo", effect: "read_only" }, ({ x }: { x: number }) => x);
    const result = await jl.start(
      async (run) => {
        await expect(run.call(echo, { x: Number.NaN })).rejects.toThrow(/NaN and infinity/);
        await expect(run.call(echo, { x: Infinity })).rejects.toThrow(TypeError);
        return "ok";
      },
      { journal: jl.journal.memory() },
    );
    expect(result.value, String(result.error)).toBe("ok");
  });

  test("a tool result that can't be recorded fails the call", async () => {
    const bad = jl.tool({ name: "bad", effect: "read_only" }, () => ({ x: 1 / 0 }));
    const result = await jl.start(async (run) => run.call(bad), { journal: jl.journal.memory() });
    expect(result.error).toBeInstanceOf(jl.EffectFailed);
    expect((result.error as jl.EffectFailed).errorType).toBe("TypeError");
  });

  test("replay is byte-stable however the same number was computed", async () => {
    const db = tmpJournal();
    const pay = jl.tool({ name: "pay", effect: "read_only" }, ({ amount }: { amount: number }) => ({
      paid: amount,
    }));
    const record = async (run: jl.Run) => run.reveal(await run.call(pay, { amount: 90 / 2 }));
    const live = await jl.start(record, { runId: "r", journal: db });
    expect(live.value).toEqual({ paid: 45 });

    const literal = async (run: jl.Run) => run.reveal(await run.call(pay, { amount: 45.0 }));
    for (let i = 0; i < 3; i++) {
      const replayed = await jl.replay(literal, "r", { journal: db });
      expect(replayed.value).toEqual(live.value);
    }
    const intent = jl.journal.entries("r", { journal: db }).find((e) => e.kind === "intent")!;
    expect(intent.args).toEqual({ amount: 45 });
  });

  test("large and fractional values round-trip through the journal", async () => {
    const db = tmpJournal();
    const values = { big: 2 ** 53 + 2, ms: 1_767_225_600_000, neg: -5_000_000_000, frac: 0.1 + 0.2, tiny: 5e-324 };
    const echo = jl.tool({ name: "echo", effect: "read_only" }, (args: typeof values) => args);
    const agent = async (run: jl.Run) => run.reveal(await run.call(echo, values));
    const live = await jl.start(agent, { runId: "r", journal: db });
    expect(live.value).toEqual(values);
    const replayed = await jl.replay(agent, "r", { journal: db });
    expect(replayed.value).toEqual(values);
  });
});
