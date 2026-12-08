import { describe, expect, it } from "vitest";
import { quoteBlock } from "./cite";

describe("quoteBlock", () => {
  it("quotes every line and leaves room for a comment", () => {
    expect(quoteBlock("first line\n\nsecond line\n")).toBe("> first line\n>\n> second line\n\n");
  });

  it("ignores a blank selection and Windows line ends", () => {
    expect(quoteBlock("  \n ")).toBe("");
    expect(quoteBlock("a\r\nb")).toBe("> a\n> b\n\n");
  });
});
