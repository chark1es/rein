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

  it("leaves citations as text but not formulas in brackets", () => {
    expect(formulas("as shown \\[1\\] and \\[2, 3\\]")).toEqual([]);
    expect(formulas("\\[ 12 \\]")).toEqual([]);
    expect(formulas("\\[x_1\\]")).toEqual([["x_1", true]]);
  });

  it("never takes math out of a link destination, autolink, tag or definition", () => {
    const keep = (text: string) => {
      const extracted = extractMath(text);
      expect(extracted.text).toBe(text);
      expect(extracted.formulas).toEqual([]);
    };
    keep("[docs](https://example.com/\\(a\\))");
    keep("[edit](/items/$id$/edit)");
    keep('[x](/a "title $t$")');
    keep("<https://example.com/$a$/$b$>");
    keep('<span title="$a$ and $b$">x</span>');
    keep("[ref]: https://example.com/$id$/x");
    // The link's own text still holds math.
    expect(formulas("[$a$](https://e.com/$b$)")).toEqual([["a", false]]);
  });

  it("protects links before matching any delimiter, so an earlier dollar never eats one", () => {
    const keep = (text: string) => {
      const extracted = extractMath(text);
      expect(extracted.text).toBe(text);
      expect(extracted.formulas).toEqual([]);
    };
    keep("Set $TOKEN, then [edit](/items/$id$/edit)");
    keep("https://example.com/items/$id$/edit");
    keep("see www.example.com/$a$/x.");
    keep("Use $X and [edit][items$id$]\n\n[items$id$]: /x");
    keep("Set $a [b](/x/$c$)");
    keep("Set \\(a [b](/x/\\) y)");
    // Math beside them still counts.
    expect(formulas("https://e.com/$a$ and $b$")).toEqual([["b", false]]);
    expect(formulas("[$a$](/x/$b$) then $c$")).toEqual([
      ["a", false],
      ["c", false],
    ]);
    // A dollar after a word is not a URL's.
    expect(formulas("cost:https $x$")).toEqual([["x", false]]);
  });

  it("protects a reference label only when the message defines it", () => {
    // GPT review round 3: brackets with no definition are text, so math
    // may cross them.
    expect(formulas("$A[i][j]$")).toEqual([["A[i][j]", false]]);
    expect(formulas("so $M[a][]$ and $v[k]$ hold")).toEqual([
      ["M[a][]", false],
      ["v[k]", false],
    ]);
    // Defined labels stay links in every form, and their labels as written.
    const keep = (text: string) => {
      const extracted = extractMath(text);
      expect(extracted.text).toBe(text);
      expect(extracted.formulas).toEqual([]);
    };
    keep("Use $X and [edit][items$id$]\n\n[items$id$]: /x");
    keep("Use $X and [Items$id$][]\n\n[items$id$]: /x");
    keep("Use $X and [items$id$]\n\n[ITEMS$id$]: /x");
    keep("- Use $X and [edit][a  b$c$]\n\n> [A b$c$]: /x");
    // A defined reference beside math: the math still counts.
    expect(formulas("$A[i][j]$ and [edit][ref]\n\n[ref]: /x")).toEqual([["A[i][j]", false]]);
    // The link's own text holds math when the label is separate.
    expect(formulas("[$a$][ref]\n\n[ref]: /x")).toEqual([["a", false]]);
  });

  it("reads a math fence inside a list item or a quote, and never math inside code there", () => {
    const listed = extractMath("- first\n- ```math\n  x^2 +  1\n  ```\n- last");
    expect(listed.formulas).toEqual([
      { tex: "x^2 +  1", source: "```math\nx^2 +  1\n```", display: true },
    ]);
    expect(listed.text.split("\n")).toHaveLength(3);
    expect(listed.text.startsWith("- first\n- \u{E000}0")).toBe(true);
    expect(listed.text.endsWith("\n- last")).toBe(true);
    const numbered = extractMath("1. ~~~math\n   a\n   ~~~");
    expect(numbered.formulas[0]?.source).toBe("~~~math\na\n~~~");
    const quoted = extractMath("> ```math\n> \\frac{a}{b}\n> ```");
    expect(quoted.formulas).toEqual([
      { tex: "\\frac{a}{b}", source: "```math\n\\frac{a}{b}\n```", display: true },
    ]);
    expect(quoted.text.startsWith("> \u{E000}")).toBe(true);
    // Code in a list item keeps its dollars.
    expect(formulas("- ```sh\n  echo $HOME $x$\n  ```\n- $y$")).toEqual([["y", false]]);
    expect(extractMath("- ```math\n  x", { fences: true }).formulas).toEqual([]);
  });

  it("reads a top-level math fence as display math with its own source", () => {
    const fence = "```math\nx^2\n```";
    const extracted = extractMath(`${fence}`);
    expect(extracted.formulas).toEqual([{ tex: "x^2", source: fence, display: true }]);
    // With math off it stays a code block.
    expect(extractMath(fence, { fences: false })).toEqual({ text: fence, formulas: [] });
    // Unclosed: it stays the code block Markdown reads.
    expect(extractMath("```math\nx^2").formulas).toEqual([]);
    expect(extractMath("```math\nx^2").text).toBe("```math\nx^2");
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
    expect(mayContainMath("`````math\nx\n`````")).toBe(true);
    expect(mayContainMath("~~~ math\nx\n~~~")).toBe(true);
  });

  it("reads a very long run of fence marks once, not once from each mark", () => {
    // Tried from every mark, 200,000 of them took minutes.
    const started = performance.now();
    expect(mayContainMath("`".repeat(200_000))).toBe(false);
    expect(mayContainMath("~".repeat(200_000))).toBe(false);
    expect(performance.now() - started).toBeLessThan(2_000);
  });
});
