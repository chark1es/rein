import { describe, expect, it } from "vitest";

import { parentRoute, parseRoute, routePath } from "./router";

describe("parseRoute", () => {
  it("reads a path named after an Object.prototype key as an unknown screen", () => {
    for (const path of ["/constructor", "/__proto__", "/toString"]) {
      const route = parseRoute(path);
      expect(route).toEqual({ kind: "placeholder", surface: "rein", path });
    }
  });
});

describe("parentRoute", () => {
  const above = (path: string, phone: boolean) => {
    const parent = parentRoute(parseRoute(path), phone);
    return parent && routePath(parent);
  };

  it.each([
    ["/", null],
    ["/t/thr_1", "/"],
    ["/ide", "/"],
    ["/hosts", "/"],
    ["/pulls", "/"],
    ["/issues", "/"],
    ["/usage", "/"],
    ["/welcome", "/"],
    ["/nowhere", "/"],
    ["/settings", "/"],
    ["/settings/hosts", "/"],
    ["/settings/devices", "/settings"],
    ["/settings/general", "/settings"],
    ["/library", "/settings"],
    ["/library/skills", "/settings"],
    ["/library/workflows", "/settings"],
    ["/library/workflows/runs/wfr_1", "/library/workflows"],
    ["/memory", "/settings/memory"],
    ["/memory/mem_1", "/memory"],
    ["/add", "/"],
    ["/add/ssh", "/add"],
    ["/pairing", "/add"],
    ["/approve", "/settings/account"],
  ])("on a phone, %s is under %s", (path, parent) => {
    expect(above(path, true)).toBe(parent);
  });

  it("goes from Settings to the inbox where the sidebar holds its list", () => {
    for (const path of ["/settings/general", "/library", "/memory"]) {
      expect(above(path, false), path).toBe("/");
    }
    expect(above("/memory/mem_1", false)).toBe("/memory");
  });

  it("ends at the inbox from everywhere", () => {
    for (const phone of [true, false]) {
      for (const path of ["/memory/mem_1", "/approve", "/add/ssh", "/library/workflows/runs/a"]) {
        let route = parseRoute(path);
        for (let steps = 0; route.kind !== "inbox"; steps += 1) {
          expect(steps).toBeLessThan(5);
          route = parentRoute(route, phone) ?? { kind: "inbox" };
        }
      }
    }
  });
});
