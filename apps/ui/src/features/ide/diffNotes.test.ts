import { describe, expect, it } from "vitest";

import type { FsDiff } from "@/gen";

import { computeDiff } from "./diff";
import { emptyDiffText, lineEndingNote } from "./diffNotes";

function diff(before: string | null, after: string | null): FsDiff {
  return {
    path: "a.txt",
    against: { kind: "head" },
    label: "HEAD",
    before,
    after,
    binary: false,
    too_large: false,
    note: null,
  };
}

function notes(before: string | null, after: string | null, renamedFrom: string | null = null) {
  const value = diff(before, after);
  const lines = computeDiff(before ?? "", after ?? "");
  return { ending: lineEndingNote(value, lines), empty: emptyDiffText(value, lines, renamedFrom) };
}

describe("diff notes", () => {
  it("names a whole-file conversion by its two endings", () => {
    expect(notes("a\nb\n", "a\r\nb\r\n").empty).toBe(
      "Line endings changed from LF to CRLF. Lines are compared without them.",
    );
  });

  it("counts the lines of a mixed file whose endings moved", () => {
    expect(notes("first\r\nsecond\n", "first\nsecond\r\n").empty).toBe(
      "Line endings changed on 2 lines. Lines are compared without them.",
    );
  });

  it("says nothing about endings that did not change", () => {
    expect(notes("a\r\nb\n", "a\r\nB\n").ending).toBeNull();
    expect(notes("same\n", "same\n").empty).toBe("No changes: both sides read the same.");
  });

  it("never calls an empty file that came or went unchanged", () => {
    expect(notes("", null).empty).toBe("An empty file was deleted.");
    expect(notes(null, "").empty).toBe("An empty file was added.");
  });

  it("says a rename kept its lines, and stays quiet when lines changed", () => {
    expect(notes("x\n", "x\n", "old.txt").empty).toBe(
      "Renamed from old.txt with no changes to its lines.",
    );
    expect(notes("x\n", "y\n").empty).toBeNull();
  });
});
