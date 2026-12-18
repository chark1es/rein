import { describe, expect, it } from "vitest";

import { dominantLineEnding, normalizeLineEndings, restoreLineEndings } from "./lineEndings";

describe("line endings", () => {
  it("normalises every kind of line break to LF", () => {
    expect(normalizeLineEndings("a\r\nb\rc\nd")).toBe("a\nb\nc\nd");
    expect(normalizeLineEndings("plain\n")).toBe("plain\n");
  });

  it("picks the most common ending, LF on a tie or none", () => {
    expect(dominantLineEnding("a\r\nb\r\nc\n")).toBe("\r\n");
    expect(dominantLineEnding("a\nb\nc\r\n")).toBe("\n");
    expect(dominantLineEnding("a\r\nb\n")).toBe("\n");
    expect(dominantLineEnding("a\rb\rc\n")).toBe("\r");
    expect(dominantLineEnding("one line")).toBe("\n");
  });

  it("gives back a CRLF file's own bytes when the editor text is unchanged", () => {
    const disk = "a\r\nb\r\n";
    expect(restoreLineEndings("a\nb\n", disk, "\r\n")).toBe(disk);
  });

  it("writes an edited CRLF file with CRLF on every line", () => {
    expect(restoreLineEndings("a\nbX\nc\n", "a\r\nb\r\n", "\r\n")).toBe("a\r\nbX\r\nc\r\n");
  });

  it("gives back a mixed file's own bytes when nothing changed", () => {
    const disk = "a\r\nb\nc\r\n";
    expect(restoreLineEndings("a\nb\nc\n", disk, "\r\n")).toBe(disk);
  });

  it("writes an edited mixed file with its most common ending", () => {
    expect(restoreLineEndings("a\nb\nc!\n", "a\r\nb\nc\r\n", "\r\n")).toBe("a\r\nb\r\nc!\r\n");
  });

  it("keeps the ending read from disk when the saved text has no line break", () => {
    // A CRLF file saved down to one line, then the edit undone.
    expect(restoreLineEndings("a\nb\n", "a", "\r\n")).toBe("a\r\nb\r\n");
  });

  it("leaves LF files exactly as the editor reports them", () => {
    expect(restoreLineEndings("x\ny\n", "x\n", "\n")).toBe("x\ny\n");
  });
});
