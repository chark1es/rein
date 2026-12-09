import { describe, expect, it } from "vitest";

import { setBounded } from "./boundedMap";

describe("setBounded", () => {
  it("keeps the newest entries and moves a key set again to the newest place", () => {
    const map = new Map<string, number>();
    for (let index = 0; index < 10; index += 1) setBounded(map, `k${index}`, index, 3);
    expect([...map.keys()]).toEqual(["k7", "k8", "k9"]);
    setBounded(map, "k7", 70, 3);
    setBounded(map, "k10", 10, 3);
    expect([...map.entries()]).toEqual([
      ["k9", 9],
      ["k7", 70],
      ["k10", 10],
    ]);
  });
});
