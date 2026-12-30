import { describe, expect, it } from "vitest";

import { firstLines } from "./diffPages";

const header = (row: string) => row.startsWith("@@");

describe("the first page of a diff", () => {
  it("is every row while the lines fit, header rows not counted", () => {
    const rows = ["@@ 1", "a", "b"];
    expect(firstLines(rows, header, 2)).toEqual({ rows, hidden: 0 });
  });

  it("counts only lines as left out", () => {
    const rows = ["@@ 1", "a", "b", "c", "@@ 2", "d"];
    expect(firstLines(rows, header, 2)).toEqual({ rows: ["@@ 1", "a", "b"], hidden: 2 });
  });

  it("never ends on a header without its lines", () => {
    const rows = ["@@ 1", "a", "@@ 2", "b"];
    expect(firstLines(rows, header, 1)).toEqual({ rows: ["@@ 1", "a"], hidden: 1 });
  });
});
