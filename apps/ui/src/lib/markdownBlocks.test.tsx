import { renderToStaticMarkup } from "react-dom/server";
import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";
import { describe, expect, it } from "vitest";

import { splitMarkdownBlocks } from "./markdownBlocks";

/**
 * The rendered HTML. React-Markdown puts a newline text node between two
 * top-level blocks, which draws nothing (the container is not `pre`), so
 * those are dropped before comparing.
 */
function html(text: string): string {
  return renderToStaticMarkup(
    <ReactMarkdown remarkPlugins={[remarkGfm]}>{text}</ReactMarkdown>,
  ).replace(/>\n+</g, "><");
}

const SAMPLES = [
  "Plain one line",
  "First paragraph.\n\nSecond paragraph.\n\nThird.",
  "# Heading\n\nText under it.\n\n## Another\n\nMore.",
  "- one\n- two\n\n- loose three\n\nAfter the list.",
  "1. first\n\n   continued inside the item\n\n2. second\n\nDone.",
  "Intro\n\n```ts\nconst a = 1;\n\nconst b = 2;\n```\n\nAfter the code.",
  "~~~\nfenced\n\nwith tilde\n~~~\n\nend",
  "    indented code\n\n    more indented code\n\nback to text",
  "> quote one\n\n> quote two\n\nplain",
  "| a | b |\n| - | - |\n| 1 | 2 |\n\nAfter the table.",
  "Setext\n===\n\nAnother\n---\n\ntext",
  "para\n\n---\n\nafter a rule",
  "A [link][ref] here.\n\n[ref]: https://example.com",
  "Text with a footnote[^1].\n\n[^1]: The note.",
  "<details>\n\nhidden\n\n</details>\n\nafter",
  "- [ ] task\n- [x] done\n\nnext",
  "1) paren list\n\n2) second\n\nend",
  "* item\n\n  ```\n  code in item\n\n  more\n  ```\n\nafter",
  "Line one  \nhard break\n\n**bold** and _it_ and `code`.",
  "```\nunclosed fence\n\nstill code",
];

describe("splitMarkdownBlocks", () => {
  it("cuts only where the pieces render exactly as the whole, at every point of a stream", () => {
    for (const sample of SAMPLES) {
      for (let end = 1; end <= sample.length; end += 1) {
        const text = sample.slice(0, end);
        const blocks = splitMarkdownBlocks(text);
        if (blocks === null) continue;
        expect(blocks.join("")).toBe(text);
        const pieces = blocks.map((block) => html(block)).join("");
        expect(pieces, JSON.stringify(text)).toBe(html(text));
      }
    }
  });

  it("does cut ordinary paragraphs, so a long reply re-parses only its tail", () => {
    expect(splitMarkdownBlocks("One.\n\nTwo.\n\nThree.")).toEqual([
      "One.\n\n",
      "Two.\n\n",
      "Three.",
    ]);
  });

  it("keeps text with document-wide syntax whole", () => {
    expect(splitMarkdownBlocks("A [x][r].\n\n[r]: https://example.com")).toBeNull();
    expect(splitMarkdownBlocks("Note[^1].\n\n[^1]: x")).toBeNull();
    expect(splitMarkdownBlocks("<div>\n\nx\n\n</div>")).toBeNull();
  });
});
