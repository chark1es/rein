import { afterEach, describe, expect, it } from "vitest";

import {
  cachedHighlight,
  clearHighlightCache,
  highlightCacheSize,
  rememberHighlight,
} from "./highlightCache";

afterEach(clearHighlightCache);

describe("highlight cache", () => {
  it("returns what was remembered for the same code, language and theme only", () => {
    rememberHighlight("let a = 1;", "ts", "dark", "<pre>a</pre>");
    expect(cachedHighlight("let a = 1;", "ts", "dark")).toBe("<pre>a</pre>");
    expect(cachedHighlight("let a = 1;", "ts", "light")).toBeNull();
    expect(cachedHighlight("let a = 1;", "js", "dark")).toBeNull();
  });

  it("drops the least recently used entry once full", () => {
    for (let index = 0; index < 400; index += 1) {
      rememberHighlight(`code ${index}`, "ts", "dark", "<pre></pre>");
    }
    // Reading the first one makes it the most recent.
    expect(cachedHighlight("code 0", "ts", "dark")).not.toBeNull();
    rememberHighlight("code new", "ts", "dark", "<pre></pre>");
    expect(highlightCacheSize().entries).toBe(400);
    expect(cachedHighlight("code 0", "ts", "dark")).not.toBeNull();
    expect(cachedHighlight("code 1", "ts", "dark")).toBeNull();
  });

  it("never keeps one block larger than its whole budget", () => {
    rememberHighlight("huge", "ts", "dark", "x".repeat(9 * 1024 * 1024));
    expect(highlightCacheSize()).toEqual({ entries: 0, chars: 0 });
  });
});
