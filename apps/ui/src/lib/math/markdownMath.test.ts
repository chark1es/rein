import { describe, expect, it } from "vitest";

import { mayContainMath } from "./detect";
import { extractMath, restore } from "./markdownMath";

/** The formulas a block yields, as `[tex, display]`. */
function formulas(block: string): [string, boolean][] {
  return extractMath(block).formulas.map((formula) => [formula.tex, formula.display]);
}

describe("extractMath", () => {
  it("finds inline and display dollar math", () => {
    expect(formulas("Energy is $E = mc^2$ here.")).toEqual([["E = mc^2", false]]);
    expect(formulas("$$\\int_0^1 x\\,dx$$")).toEqual([["\\int_0^1 x\\,dx", true]]);
    expect(formulas("Inline $$a+b$$ is display.")).toEqual([["a+b", true]]);
    expect(formulas("$$\n\\sum_k k\n$$")).toEqual([["\n\\sum_k k\n", true]]);
  });

  it("finds TeX delimiters and keeps their backslashes", () => {
    expect(formulas("so \\(\\{x\\}\\) holds")).toEqual([["\\{x\\}", false]]);
    expect(formulas("\\[\na \\\\ b\n\\]")).toEqual([["\na \\\\ b\n", true]]);
  });

  it("leaves prices and other dollars as text", () => {
    expect(formulas("It costs $5 and $10.")).toEqual([]);
    expect(formulas("Between $5-$10 a month.")).toEqual([]);
    expect(formulas("the week cost $41.20 and last week $38.90.")).toEqual([]);
    expect(formulas("Pay $ 5 or $ 6")).toEqual([]);
    expect(formulas("A $, b$")).toEqual([]);
    expect(formulas("US$5")).toEqual([]);
    expect(formulas("Use \\$x\\$ for dollars.")).toEqual([]);
    // A closing dollar right before a digit is a price.
    expect(formulas("$x$5")).toEqual([]);
  });

  it("keeps the first later dollar as the only closer, like micromark", () => {
    // `$a $` cannot close (space before), so the first dollar is text and
    // scanning goes on from there.
    expect(formulas("$a $b$ c")).toEqual([["b", false]]);
  });

  it("never reads math inside code", () => {
    expect(formulas("Run `echo $HOME $PATH` now")).toEqual([]);
    expect(formulas("```sh\necho $a $b\n```")).toEqual([]);
    expect(formulas("~~~\n$x$\n~~~\nthen $y$")).toEqual([["y", false]]);
    expect(formulas("    $x$ is indented code")).toEqual([]);
    expect(formulas("`` a ` $x$ ``, then $y$")).toEqual([["y", false]]);
  });

  it("does not span lines with a single dollar or cross a backtick", () => {
    expect(formulas("$a\nb$")).toEqual([]);
    expect(formulas("$a ` b$")).toEqual([]);
    expect(formulas("see https://x.test/$a://b$ ok")).toEqual([]);
  });

  it("keeps empty delimiters as text", () => {
    expect(formulas("$$ $$ and \\( \\)")).toEqual([]);
  });

  it("swaps each formula for a placeholder and restores its source", () => {
    const block = "A $x^2$ and \\(y\\).";
    const { text, formulas: found } = extractMath(block);
    expect(text).not.toContain("x^2");
    expect(found.map((formula) => formula.source)).toEqual(["$x^2$", "\\(y\\)"]);
    expect(restore(text, found)).toBe(block);
  });

  it("keeps the block's own lines around fences", () => {
    const block = "before $a$\n```\ncode $b$\n```\nafter $c$";
    const { text, formulas: found } = extractMath(block);
    expect(found.map((formula) => formula.tex)).toEqual(["a", "c"]);
    expect(text.split("\n")).toHaveLength(5);
    expect(restore(text, found)).toBe(block);
  });

  it("leaves a block that already holds placeholder characters alone", () => {
    expect(extractMath("\uE0000\uE001 $x$").formulas).toEqual([]);
  });
});

describe("mayContainMath", () => {
  it("lets math through and keeps prices out of the lazy chunk", () => {
    expect(mayContainMath("$x$")).toBe(true);
    expect(mayContainMath("\\(x\\)")).toBe(true);
    expect(mayContainMath("\\[x\\]")).toBe(true);
    expect(mayContainMath("```math\nx\n```")).toBe(true);
    expect(mayContainMath("It costs $5 and $10.")).toBe(false);
    expect(mayContainMath("one $ only")).toBe(false);
    expect(mayContainMath("$a\n$b")).toBe(false);
    expect(mayContainMath("plain text")).toBe(false);
  });
});
