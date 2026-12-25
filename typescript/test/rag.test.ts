/** RAG provenance helpers: document labels, source tags and source blocks. */

import { describe, expect, test } from "vitest";

import * as jl from "../src/index.js";

describe("RAG provenance", () => {
  test("source tags normalize and validate provenance names", () => {
    expect(jl.sourceTag("wiki.internal")).toBe("source:wiki.internal");
    expect(jl.sourceTag("source:web")).toBe("source:web");
    expect(jl.sourceTag("web*")).toBe("source:web*");
    for (const bad of ["", "   ", "with space", 'quote"x', "comma,x"]) {
      expect(() => jl.sourceTag(bad)).toThrow(/document source/);
    }
  });

  test("document labels carry trust and provenance tags", () => {
    const internal = jl.document("wiki.internal", {
      trust: "trusted",
      tags: ["rag"],
      readers: jl.readers.only("alice@corp.com"),
    });
    expect(internal.base.integrity).toBe("trusted");
    expect(internal.base.tags).toEqual(["rag", "source:wiki.internal"]);
    expect(internal.base.readers).toEqual({ kind: "only", principals: ["alice@corp.com"] });
    const external = jl.document("public-web");
    expect(external.base.integrity).toBe("untrusted");
    expect(external.base.tags).toEqual(["source:public-web"]);
    expect(external.base.readers).toEqual(jl.readers.private);
  });

  test("blockSource builds a no_flow rule for a source pattern", () => {
    expect(jl.blockSource("public-web", { into: ["send_email.*", "http_post.*"] })).toEqual({
      rule: "no_flow",
      tags: "source:public-web",
      into: ["send_email.*", "http_post.*"],
      destination_arg: null,
    });
    expect(jl.blockSource("source:web", { into: ["*"], destination: "to" }).tags).toBe("source:web");
    expect(() => jl.blockSource("web", { into: [] })).toThrow(/blockSource/);
  });
});
