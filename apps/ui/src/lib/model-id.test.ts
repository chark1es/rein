import { describe, expect, it } from "vitest";

import { trimModelId } from "./model-id";

describe("model ids trimmed as the daemon trims them", () => {
  it("strips Unicode white space and nothing else", () => {
    expect(trimModelId("  a\t")).toBe("a");
    // U+0085 and U+3000 are white space to Rust's `str::trim`.
    expect(trimModelId("\u0085a　")).toBe("a");
    // U+FEFF is not: JavaScript's `trim()` would strip it, the daemon keeps it.
    expect(trimModelId("﻿a")).toBe("﻿a");
    expect("﻿a".trim()).toBe("a");
    expect(trimModelId(" ")).toBe("");
  });
});
