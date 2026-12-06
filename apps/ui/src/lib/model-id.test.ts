import { describe, expect, it } from "vitest";

import { sameIds, trimModelId } from "./model-id";

describe("model ids trimmed as the daemon trims them", () => {
  it("strips Unicode white space and nothing else", () => {
    expect(trimModelId("  a\t")).toBe("a");
    // U+0085 and U+3000 are white space to Rust's `str::trim`.
    expect(trimModelId("\u0085a\u3000")).toBe("a");
    // U+FEFF is not: JavaScript's `trim()` would strip it, the daemon keeps it.
    expect(trimModelId("\uFEFFa")).toBe("\uFEFFa");
    expect("\uFEFFa".trim()).toBe("a");
    expect(trimModelId(" ")).toBe("");
  });

  it("compares id lists entry by entry", () => {
    expect(sameIds(["a\nb", "c"], ["a", "b\nc"])).toBe(false);
    expect(sameIds(["a", "b"], ["a", "b"])).toBe(true);
    expect(sameIds(["a"], ["a", "b"])).toBe(false);
  });
});
