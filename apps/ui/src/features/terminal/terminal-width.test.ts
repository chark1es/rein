import { describe, expect, it } from "vitest";

import { charWidth, TERMINAL_UNICODE } from "./terminal-width";

describe("terminal character widths", () => {
  // The same samples as `counts_characters_the_way_the_app_does` in rein-vt.
  it.each([
    ["a", 1],
    ["é", 1],
    ["┃", 1],
    ["日", 2],
    ["한", 2],
    ["😀", 2],
    ["✅", 2],
    ["🚀", 2],
    ["🫠", 2],
    ["⚠", 1],
    ["\u{1F1E8}", 1],
    ["\u{1F3FD}", 2],
    ["\u0301", 0],
    ["\u200d", 0],
    ["\ufe0f", 0],
    ["\u{20000}", 2],
    ["\u{E0100}", 0],
  ])("gives %s %i cells", (character, width) => {
    expect(charWidth(character.codePointAt(0) ?? 0)).toBe(width);
  });

  it("joins a zero-width character to the one before it", () => {
    const rocket = TERMINAL_UNICODE.charProperties(0x1f680, 0);
    expect(rocket).toBe(2 << 1);
    // Width of the pair, and the join bit xterm subtracts it by.
    expect(TERMINAL_UNICODE.charProperties(0xfe0f, rocket)).toBe((2 << 1) | 1);
    expect(TERMINAL_UNICODE.charProperties(0x301, 0)).toBe(0);
  });
});
