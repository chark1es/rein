import { describe, expect, it } from "vitest";
import type { FsDiff } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";

import { computeDiff } from "./diff";
import { diffSummary } from "./diffNotes";

await ensureNamespaces(["ide"]);

function diff(before: string | null, after: string | null, extra: Partial<FsDiff> = {}): FsDiff {
  return {
    path: "a.txt",
    against: { kind: "head" },
    label: "HEAD",
    before,
    after,
    binary: false,
    too_large: false,
    note: null,
    ...extra,
  };
}

function summary(value: FsDiff, renamedFrom: string | null = null) {
  return diffSummary(value, computeDiff(value.before ?? "", value.after ?? ""), renamedFrom);
}

const LF_TO_CRLF = "Line endings changed from LF to CRLF. Lines are compared without them.";

describe("diff summary", () => {
  it("names a whole-file conversion by its two endings", () => {
    expect(summary(diff("a\nb\n", "a\r\nb\r\n"))).toEqual({ empty: [LF_TO_CRLF], endings: null });
  });

  it("counts the lines of a mixed file whose endings moved", () => {
    expect(summary(diff("first\r\nsecond\n", "first\nsecond\r\n")).empty).toEqual([
      "Line endings changed on 2 lines. Lines are compared without them.",
    ]);
  });

  it("names the endings beside the lines that did change", () => {
    expect(summary(diff("a\nb\n", "a\r\nB\r\n"))).toEqual({ empty: null, endings: LF_TO_CRLF });
  });

  it("says nothing about endings that did not change", () => {
    expect(summary(diff("a\r\nb\n", "a\r\nB\n")).endings).toBeNull();
    expect(summary(diff("same\n", "same\n")).empty).toEqual([
      "No changes: both sides read the same.",
    ]);
  });

  it("never calls an empty file that came or went unchanged", () => {
    expect(summary(diff("", null)).empty).toEqual(["An empty file was deleted."]);
    expect(summary(diff(null, "", { baseline: "absent" })).empty).toEqual([
      "An empty file was added.",
    ]);
  });

  it("does not call a file added when its earlier version is not known", () => {
    // A turn with no pre-turn snapshot: the file was emptied, or always empty.
    expect(summary(diff(null, "", { baseline: "unavailable" })).empty).toEqual([
      "There is no earlier version of this file to compare with.",
    ]);
  });

  it("reads a missing baseline from an older daemon as absent", () => {
    expect(summary(diff(null, "")).empty).toEqual(["An empty file was added."]);
  });

  it("says a rename kept its lines and, separately, that its endings changed", () => {
    expect(summary(diff("x\n", "x\n"), "old.txt").empty).toEqual([
      "Renamed from old.txt with no changes to its lines.",
    ]);
    expect(summary(diff("x\n", "x\r\n"), "old.txt").empty).toEqual([
      "Renamed from old.txt with no changes to its lines.",
      LF_TO_CRLF,
    ]);
    expect(summary(diff("x\n", "y\n"), "old.txt").empty).toBeNull();
  });

  it("adds nothing under a daemon note that already explains an empty diff", () => {
    const value = diff(null, null, { note: "This commit does not change this path." });
    expect(summary(value).empty).toEqual([]);
  });
});
