import { describe, expect, it } from "vitest";
import { findChunkCycle } from "../vite.config";

/** The build's guard against chunks that import each other (t3code #25295). */
describe("chunk import cycles", () => {
  it("passes a graph without cycles", () => {
    expect(
      findChunkCycle({
        "index.js": ["react.js", "store.js"],
        "store.js": ["react.js"],
        "react.js": [],
        "lazy.js": ["store.js"],
      }),
    ).toBeNull();
  });

  it("names the chunks in a cycle", () => {
    expect(
      findChunkCycle({
        "index.js": ["store.js"],
        "store.js": ["menu.js"],
        "menu.js": ["store.js"],
      }),
    ).toBe("store.js -> menu.js -> store.js");
  });

  it("finds a chunk that imports itself", () => {
    expect(findChunkCycle({ "index.js": ["index.js"] })).toBe("index.js -> index.js");
  });
});
