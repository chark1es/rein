import { describe, expect, it } from "vitest";
import { branchPath, cordPath, cordShape } from "./HostCords";

const from = { x: 100, y: 60 };
const to = { left: 300, width: 60, middle: 90 };

describe("the line to a computer", () => {
  it("is taut to one that is connected and slack to one that could be", () => {
    expect(cordShape("connected", from, to)).toEqual({ x: 312, y: 90, sag: 0 });
    const slack = cordShape("reachable", from, to);
    expect(slack).toMatchObject({ x: 312, y: 90 });
    expect(slack.sag).toBeGreaterThan(20);
  });

  it("falls short of one that does not answer, and is gone for one switched off", () => {
    for (const link of ["offline", "asleep"] as const) {
      expect(cordShape(link, from, to)).toMatchObject({ x: to.left - 9, y: to.middle + 5 });
    }
    for (const link of ["disabled", "removed"] as const) {
      expect(cordShape(link, from, to)).toEqual({ ...from, sag: 0 });
    }
  });

  it("never runs backwards when the faces touch", () => {
    expect(cordShape("offline", from, { ...to, left: 80 }).x).toBe(from.x);
  });

  it("runs straight to a level face, and out past the words before going far down", () => {
    const taut = { x: 300, sag: 0, from, loose: false };
    // On the straight line between its ends at a third of the way.
    expect(cordPath({ ...taut, y: 90 })).toBe("M100 60C166.7 70 233.3 80 300 90");
    // Level with the hand until it is across.
    expect(cordPath({ ...taut, y: 600 })).toBe("M100 60C300 60 220 600 300 600");
  });
});

describe("branches in a row of hosts", () => {
  it("mirrors the bends around a shared junction", () => {
    const branch = { from, y: 120, sag: 0 };
    expect(branchPath({ ...branch, x: 20 })).toBe("M100 90H32Q20 90 20 102V120");
    expect(branchPath({ ...branch, x: 180 })).toBe("M100 90H168Q180 90 180 102V120");
    expect(branchPath({ ...branch, x: 100.1 })).toBe("M100 90V120");
  });
  it("holds the junction still as a host goes offline", () => {
    expect(branchPath({ from, x: 100, y: 120, sag: 5 })).toBe("M100 90V115");
  });
});
