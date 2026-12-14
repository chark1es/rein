// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import { clampToLines } from "./promptSuggestion";

/** A layout where every line holds `perLine` characters of 22px. */
function fakeLayout(perLine: number) {
  const scrollHeight = vi
    .spyOn(HTMLTextAreaElement.prototype, "scrollHeight", "get")
    .mockImplementation(function (this: HTMLTextAreaElement) {
      return Math.max(1, Math.ceil(this.value.length / perLine)) * 22;
    });
  const style = vi.spyOn(window, "getComputedStyle").mockImplementation(
    () =>
      ({
        lineHeight: "22px",
        fontSize: "16px",
        paddingTop: "0px",
        paddingBottom: "0px",
        getPropertyValue: () => "",
      }) as unknown as CSSStyleDeclaration,
  );
  return () => {
    scrollHeight.mockRestore();
    style.mockRestore();
  };
}

describe("clampToLines", () => {
  let restore = () => {};
  afterEach(() => restore());

  it("keeps a suggestion that fits", () => {
    restore = fakeLayout(20);
    const box = document.createElement("textarea");
    expect(clampToLines(box, "Run the tests", 2)).toBe("Run the tests");
  });

  it("cuts a long one to two lines with an ellipsis", () => {
    restore = fakeLayout(20);
    const box = document.createElement("textarea");
    const words = "Run the terminal tests on Windows too, then open a pull request";
    const clamped = clampToLines(box, words, 2);
    expect(clamped.endsWith("…")).toBe(true);
    expect(clamped.length).toBeLessThanOrEqual(40);
    expect(words.startsWith(clamped.slice(0, -1))).toBe(true);
    // The longest prefix that fits: one more character would need a third line.
    expect(clamped.length).toBeGreaterThan(35);
  });
});
