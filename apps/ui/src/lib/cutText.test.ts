import { afterEach, describe, expect, it, vi } from "vitest";

import { fitName } from "@/features/newThread/DraftHero";
import { cutText } from "./cutText";

afterEach(() => vi.unstubAllGlobals());

const FAMILY = "👨‍👩‍👧";

describe("cutText", () => {
  it("leaves a text that fits, and cuts a longer one", () => {
    expect(cutText("rein", 4)).toBe("rein");
    expect(cutText("reins", 4)).toBe("rein");
  });

  it("never halves an emoji or drops part of one", () => {
    expect(cutText(`ab🚀cd`, 3)).toBe("ab");
    expect(cutText(`ab🚀cd`, 4)).toBe("ab🚀");
    expect(cutText(`${FAMILY}x`, FAMILY.length - 1)).toBe("");
  });

  it("keeps whole code points where the webview has no segmenter", () => {
    vi.stubGlobal("Intl", { ...Intl, Segmenter: undefined });
    expect(cutText("ab🚀cd", 3)).not.toMatch(/[\ud800-\udbff]$/);
  });
});

describe("fitName", () => {
  it("ends a shortened project name on a whole character", () => {
    // One right edge per UTF-16 unit; the room ends inside the rocket.
    expect(fitName("ab🚀cd", [10, 20, 30, 40, 50, 60], 5, 36)).toBe("ab…");
  });
});
