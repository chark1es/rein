import { describe, expect, it } from "vitest";

import { trimMessage } from "./messageText";

describe("trimMessage", () => {
  it("keeps the first line's indentation of several lines", () => {
    expect(trimMessage("\n  \n    if (a) {\n      b();\n    }\n\n")).toBe(
      "    if (a) {\n      b();\n    }",
    );
    expect(trimMessage("\r\n\tone\r\n\ttwo\r\n")).toBe("\tone\r\n\ttwo");
  });

  it("trims a single line whole, and blank text to nothing", () => {
    expect(trimMessage("\n   hello  \n")).toBe("hello");
    expect(trimMessage(" \n\t ")).toBe("");
  });

  it("still starts a command with its slash", () => {
    expect(trimMessage("  /goal ship it\nwith tests")).toBe("/goal ship it\nwith tests");
    expect(trimMessage("  // a comment\n  b();")).toBe("  // a comment\n  b();");
  });
});
