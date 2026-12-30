import { readFileSync } from "node:fs";

import { describe, expect, it } from "vitest";

import { collapseDiff, computeDiff, diffStats, lineEndings } from "./diff";

describe("IDE unified diff", () => {
  it("keeps shared lines as context and marks the change", () => {
    const lines = computeDiff("a\nb\nc\n", "a\nB\nc\n");
    expect(lines.map((line) => line.kind)).toEqual(["context", "removed", "added", "context"]);
    expect(diffStats(lines)).toEqual({ added: 1, removed: 1 });
    const added = lines.find((line) => line.kind === "added");
    expect(added?.text).toBe("B");
    expect(added?.newLine).toBe(2);
  });

  it("treats a missing side as empty rather than a blank line", () => {
    expect(diffStats(computeDiff("", "one\ntwo\n"))).toEqual({ added: 2, removed: 0 });
    expect(diffStats(computeDiff("one\ntwo\n", ""))).toEqual({ added: 0, removed: 2 });
  });

  it("collapses runs outside the change context behind hunk headers", () => {
    const before = Array.from({ length: 30 }, (_, index) => `line ${index}`).join("\n");
    const after = before.replace("line 15", "line fifteen");
    const rows = collapseDiff(computeDiff(`${before}\n`, `${after}\n`), 2);
    const hunks = rows.filter((row) => row.kind === "hunk");
    expect(hunks).toHaveLength(1);
    expect(hunks[0]).toMatchObject({
      oldStart: 14,
      oldCount: 5,
      newStart: 14,
      newCount: 5,
      context: "line 12",
    });
    expect(rows[0]).toEqual(hunks[0]);
    expect(rows.some((row) => row.kind === "added")).toBe(true);
  });

  it("opens a second hunk after a long collapsed gap", () => {
    const before = Array.from({ length: 40 }, (_, index) => `line ${index}`).join("\n");
    const after = before.replace("line 5", "line five").replace("line 30", "line thirty");
    const rows = collapseDiff(computeDiff(`${before}\n`, `${after}\n`), 2);
    const hunks = rows.filter((row) => row.kind === "hunk");
    expect(hunks).toHaveLength(2);
    expect(hunks[1]).toMatchObject({ oldStart: 29, newStart: 29 });
  });

  it("returns no rows when both sides are empty", () => {
    expect(computeDiff("", "")).toEqual([]);
  });

  it("shows an unchanged long file as unchanged", () => {
    const text = `${numbered(5_000).join("\n")}\n`;
    const lines = computeDiff(text, text);
    expect(diffStats(lines)).toEqual({ added: 0, removed: 0 });
    expect(collapseDiff(lines)).toEqual([]);
  });

  it("keeps a small edit in a long file to the lines that changed", () => {
    const before = numbered(3_000);
    const after = [...before];
    after[10] = "edited near the top";
    after[2_900] = "edited near the end";
    after.splice(1_500, 0, "inserted in the middle");
    const lines = computeDiff(`${before.join("\n")}\n`, `${after.join("\n")}\n`);
    expect(diffStats(lines)).toEqual({ added: 3, removed: 2 });
    expect(collapseDiff(lines).filter((row) => row.kind === "hunk")).toHaveLength(3);
  });

  it("finds a shortest diff that rebuilds both sides", () => {
    let seed = 7;
    const random = () => {
      seed = (seed * 1_103_515_245 + 12_345) % 2_147_483_648;
      return seed / 2_147_483_648;
    };
    const sample = () =>
      Array.from({ length: Math.floor(random() * 30) }, () =>
        "abcd".charAt(Math.floor(random() * 4)),
      );
    for (let round = 0; round < 200; round += 1) {
      const left = sample();
      const right = sample();
      // Force some samples past the original budget without changing their
      // longest common subsequence, including when a sample has repeats.
      const padding = round % 10 === 0 ? 1_001 : 0;
      const before = [...Array<string>(padding).fill("old"), ...left];
      const after = [...right, ...Array<string>(padding).fill("new")];
      const lines = computeDiff(
        before.map((l) => `${l}\n`).join(""),
        after.map((l) => `${l}\n`).join(""),
      );
      expect(lines.filter((l) => l.kind !== "added").map((l) => l.text)).toEqual(before);
      expect(lines.filter((l) => l.kind !== "removed").map((l) => l.text)).toEqual(after);
      const { added, removed } = diffStats(lines);
      expect(added + removed).toBe(before.length + after.length - 2 * lcsLength(left, right));
    }
  });

  it("keeps the original choice between repeated, moved lines inside the budget", () => {
    // Matching the common suffix again after filtering would keep the last b.
    const before = `${"old\n".repeat(32)}a\nb\nb\n`;
    const after = `b\na\nb\n${"new\n".repeat(32)}`;
    const lines = computeDiff(before, after);
    expect(lines.filter((line) => line.kind === "context")).toEqual([
      { kind: "context", text: "a", oldLine: 33, newLine: 2 },
      { kind: "context", text: "b", oldLine: 34, newLine: 3 },
    ]);
  });

  it("restores line numbers, endings and ignored spaces across a rewrite", () => {
    const before = numbered(6_000);
    const after = before.map((_, index) =>
      index % 12 === 2 ? `  line ${index - 1}` : `new ${index}`,
    );
    const lines = computeDiff(`${before.join("\r\n")}\r\n`, after.join("\n"), {
      ignoreWhitespace: true,
    });
    const kept = lines.filter((line) => line.kind === "context");
    expect(kept).toHaveLength(500);
    expect(kept[499]).toEqual({
      kind: "context",
      text: "  line 5989",
      oldLine: 5_990,
      newLine: 5_991,
      endingChanged: true,
      whitespaceChanged: true,
    });
    expect(lines.slice(0, 4).map((line) => line.kind)).toEqual([
      "removed",
      "added",
      "added",
      "context",
    ]);
    expect(lines.at(-1)).toMatchObject({ kind: "added", newLine: 6_000, noNewline: true });
  });
});

describe("line endings and the last line", () => {
  it("compares lines without their CRLF, as the daemon counts them", () => {
    // A Windows checkout of an LF blob: every line ends differently, none changed.
    const lines = computeDiff("a\nb\nc\n", "a\r\nb\r\nc\r\n");
    expect(diffStats(lines)).toEqual({ added: 0, removed: 0 });
    expect(collapseDiff(lines)).toEqual([]);
  });

  it("shows a CRLF file's real change without the carriage returns", () => {
    const lines = computeDiff("a\r\nb\r\nc\r\n", "a\r\nB\r\nc\r\n");
    expect(lines.map((line) => [line.kind, line.text])).toEqual([
      ["context", "a"],
      ["removed", "b"],
      ["added", "B"],
      ["context", "c"],
    ]);
  });

  it("flags a swap of CRLF and LF lines in a mixed file instead of hiding it", () => {
    const lines = computeDiff("first\r\nsecond\n", "first\nsecond\r\n");
    expect(diffStats(lines)).toEqual({ added: 0, removed: 0 });
    expect(lines.map((line) => line.endingChanged ?? false)).toEqual([true, true]);
    expect(computeDiff("a\r\n", "a\r\n")[0]?.endingChanged).toBeUndefined();
  });

  it("keeps a bare CR at the end of a file as text, so removing it is a change", () => {
    const lines = computeDiff("value\r", "value");
    expect(lines.map((line) => [line.kind, line.text])).toEqual([
      ["removed", "value\r"],
      ["added", "value"],
    ]);
  });

  it("names the line ending each side uses", () => {
    expect(lineEndings("a\nb\n")).toBe("lf");
    expect(lineEndings("a\r\nb\r\n")).toBe("crlf");
    expect(lineEndings("a\r\nb\n")).toBe("mixed");
    expect(lineEndings("one line")).toBeNull();
    expect(lineEndings("")).toBeNull();
    expect(lineEndings(null)).toBeNull();
  });

  it("treats adding or removing the final newline as a change to the last line", () => {
    const lines = computeDiff("a\nb\n", "a\nb");
    expect(lines.map((line) => [line.kind, line.text, line.noNewline ?? false])).toEqual([
      ["context", "a", false],
      ["removed", "b", false],
      ["added", "b", true],
    ]);
    // The pane is never blank for a change git reports.
    expect(collapseDiff(lines).length).toBeGreaterThan(0);
  });

  it("marks an unchanged last line that both sides leave open", () => {
    const lines = computeDiff("a\nb", "A\nb");
    expect(lines.at(-1)).toMatchObject({ kind: "context", text: "b", noNewline: true });
  });
});

describe("hunk headers", () => {
  it("starts an empty side at zero, as git does", () => {
    const added = collapseDiff(computeDiff("", "one\ntwo\n"));
    expect(added[0]).toMatchObject({ oldStart: 0, oldCount: 0, newStart: 1, newCount: 2 });
    const deleted = collapseDiff(computeDiff("one\ntwo\n", ""));
    expect(deleted[0]).toMatchObject({ oldStart: 1, oldCount: 2, newStart: 0, newCount: 0 });
  });

  it("starts a pure insertion at the line before it", () => {
    const before = `${numbered(20).join("\n")}\n`;
    const after = before.replace("line 9\n", "line 9\ninserted\n");
    const [hunk] = collapseDiff(computeDiff(before, after), 0);
    expect(hunk).toMatchObject({ oldStart: 10, oldCount: 0, newStart: 11, newCount: 1 });
  });

  it("labels a hunk with the declaration above it, not a closing brace", () => {
    const before = [
      "function outer() {",
      "  const a = 1;",
      "  if (a) {",
      "    run();",
      "  }",
      "",
      "  return a;",
      "}",
    ];
    const after = before.map((line) => (line === "  return a;" ? "  return a + 1;" : line));
    const [hunk] = collapseDiff(computeDiff(before.join("\n"), after.join("\n")), 1);
    expect(hunk).toMatchObject({ context: "function outer() {" });
  });
});

describe("the counting rule shared with the daemon", () => {
  type FixtureSide = string | null | [string, number][];
  const expand = (side: FixtureSide) =>
    Array.isArray(side) ? side.map(([text, n]) => text.repeat(n)).join("") : (side ?? "");

  // `crates/rein-daemon/src/fs/line_count.rs` reads the same file, so the list
  // counts the daemon reports and the diff the pane draws cannot drift apart.
  const fixture = JSON.parse(
    readFileSync(
      new URL("../../../../../crates/rein-daemon/tests/fixtures/line_counts.json", import.meta.url),
      "utf8",
    ),
  ) as {
    cases: Array<{
      name: string;
      before: FixtureSide;
      after: FixtureSide;
      added: number;
      removed: number;
    }>;
  };

  it.each(fixture.cases)("$name", ({ before, after, added, removed }) => {
    expect(diffStats(computeDiff(expand(before), expand(after)))).toEqual({ added, removed });
  });

  it("counts every line of a rewrite with nothing in common", () => {
    const before = Array.from({ length: 3_000 }, (_, index) => `old ${index}\n`).join("");
    const after = Array.from({ length: 3_000 }, (_, index) => `new ${index}\n`).join("");
    expect(diffStats(computeDiff(before, after))).toEqual({ added: 3_000, removed: 3_000 });
  });
});

function numbered(count: number): string[] {
  return Array.from({ length: count }, (_, index) => `line ${index}`);
}

function lcsLength(a: string[], b: string[]): number {
  const row = new Array<number>(b.length + 1).fill(0);
  for (const item of a) {
    let diagonal = 0;
    for (let j = 1; j <= b.length; j += 1) {
      const above = row[j] ?? 0;
      row[j] = item === b[j - 1] ? diagonal + 1 : Math.max(above, row[j - 1] ?? 0);
      diagonal = above;
    }
  }
  return row[b.length] ?? 0;
}

describe("ignoring whitespace", () => {
  const kinds = (before: string, after: string) =>
    computeDiff(before, after, { ignoreWhitespace: true }).map((line) => line.kind);

  it.each([
    ["an indent", "a\nb\n", "a\n\tb\n", ["context", "context"]],
    ["trailing space", "a  \n", "a\n", ["context"]],
    ["a space inside a string", 'x = "a b"\n', 'x = "ab"\n', ["context"]],
    ["a blank line that gained spaces", "\n", "   \n", ["context"]],
    ["an indent and an edit", "a\nb\n", "  a\nc\n", ["context", "removed", "added"]],
    ["a no-break space", "a b\n", "a\u00a0b\n", ["removed", "added"]],
    ["a byte-order mark", "a\n", "\ufeffa\n", ["removed", "added"]],
    ["a lost final newline", "a\n", "a", ["removed", "added"]],
  ])("treats %s as text says", (_name, before, after, expected) => {
    expect(kinds(before, after)).toEqual(expected);
  });

  it("draws the new side's text with both line numbers", () => {
    expect(computeDiff("a\nb\n", "new\na\n  b\n", { ignoreWhitespace: true })[2]).toEqual({
      kind: "context",
      text: "  b",
      oldLine: 2,
      newLine: 3,
      whitespaceChanged: true,
    });
  });

  it("is off unless asked for", () => {
    expect(computeDiff("a\n", " a\n").map((line) => line.kind)).toEqual(["removed", "added"]);
  });
});
