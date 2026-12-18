import { describe, expect, it } from "vitest";

import { parseRoute } from "./router";

describe("parseRoute", () => {
  it("reads a path named after an Object.prototype key as an unknown screen", () => {
    for (const path of ["/constructor", "/__proto__", "/toString"]) {
      const route = parseRoute(path);
      expect(route).toEqual({ kind: "placeholder", surface: "rein", path });
    }
  });
});
