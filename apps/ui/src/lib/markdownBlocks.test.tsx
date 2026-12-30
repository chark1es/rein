import { renderToStaticMarkup } from "react-dom/server";
import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";
import { beforeEach, describe, expect, it } from "vitest";

import {
  markdownLinesRead,
  PLAIN_BLOCK_BRACKETS,
  PLAIN_BLOCK_CHARS,
  plainBlock,
  plainSegments,
  resetMarkdownBlockCheckpoints,
  splitMarkdownBlocks,
  splitMarkdownBlocksFresh,
} from "./markdownBlocks";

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
  // In a fence these are only code.
  "Intro\n\n```html\n<div>\n\n  <p>hi</p>\n</div>\n```\n\nAfter the code.",
  "Intro\n\n```tsx\nreturn (\n<App>\n\n</App>\n);\n```\n\nAfter the code.",
  'Intro\n\n~~~js\nconst quoted = /[^"]+/;\n\n[ref]: not a link\n~~~\n\nAfter the code.',
  // A footnote's mark with no footnote is text.
  "One [^x] mark.\n\nTwo.\n\nThree.",
];

/** Texts whose next characters change how a line already seen is read. */
const TRICKY = [
  // "1" alone starts a paragraph; "1. " continues the list above.
  "- item\n\n1. next item\n\nend",
  "para\n\n12) twelve\n\nmore",
  "para\n\n-\n\nafter a bare dash",
  "para\n\n  indented later\n\nout",
  // A fence opened and closed across deltas, and one that never closes.
  "a\n\n```js\nx\n\ny\n```\n\nb\n\n````\n```\nstill\n````\n\nc",
  // An indented fence whose list item ends before it closes: cutting stops.
  "* item\n\n  ```\n  code\nout of the item\n\nnot cut\n\nstill not cut",
  // Document-wide syntax arriving late makes the whole text whole.
  "one\n\ntwo\n\nthree [^1]\n\nfour",
  "one\n\ntwo\n\n[ref]: https://example.com\n\nthree",
  "one\n\n<div>\n\nthree",
  "one\n\ntwo\r\n\r\nthree",
  "one\n\n```html\n<b>\n```\n\n<div>\n\nthree",
  // Past the point where cutting stops, a definition still reaches back.
  // A fence behind a list marker: its closing line is not an opener.
  "see [ref]\n\n- ~~~\n  code\n  ~~~\n\n[ref]: https://example.com\n\nend",
  "see [ref]\n\n1. ```js\n   code\n   ```\n\n[ref]: https://example.com\n\nend",
  // Opened deeper than it closes, and the other way around.
  "see [ref]\n\n- item\n\n    ~~~\n    code\n  ~~~\n\n[ref]: https://example.com\n\nend",
  "see [ref]\n\n- item\n\n  ~~~\n  code\n    ~~~\n\n[ref]: https://example.com\n\nend",
  // Closed, and what follows is cut again; an item two lists deep.
  "a\n\n- ```\n  x\n\n  y\n  ```\n\nout\n\n```html\n<b>\n\n</b>\n```\n\nend",
  "- a\n  1. b\n\n     ```\n     x\n     ```\n\nout\n\nend",
  // Never closed: the list's end closes it, and the blank line before is not code.
  "a\n\n- ```\n  x\n\nout\n\n```html\n<b>\n\n</b>\n```\n\nend",
  // A line that stops the cutting until its info string turns it into text.
  "a\n\n- ~~~\n  x\n  ```b`c\n\nd\n\ne",
  // In a paragraph a list cannot start at 2, so its fence is only text.
  "para\n2. ~~~\n   x\n   ~~~\n\nin\n\nout",
  "see [ref]\n\n* item\n\n  ```\n  code\nout\n\n[ref]: https://example.com\n\nend",
];

describe("splitMarkdownBlocks", () => {
  it("cuts only where the pieces render exactly as the whole, at every point of a stream", () => {
    for (const sample of [...SAMPLES, ...TRICKY]) {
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

  it("cuts around a fence whose code looks like HTML, a definition or a footnote", () => {
    for (const code of ["<div>\n\n</div>", "<App />", 'x.match(/[^"]/)', "[ref]: x"]) {
      const fence = `\`\`\`tsx\n${code}\n\`\`\`\n\n`;
      expect(splitMarkdownBlocks(`One.\n\n${fence}Two.`), code).toEqual([
        "One.\n\n",
        fence,
        "Two.",
      ]);
    }
  });

  it("keeps a link whole with its definition after a fence behind a list marker", () => {
    const fence = "- ~~~\n  code\n  ~~~\n\n";
    expect(splitMarkdownBlocks(`See [a].\n\n${fence}[a]: https://example.com`)).toBeNull();
    // With no definition the text after the list is cut from it. No cut comes
    // before a list: its first line may be the next item of the block before.
    expect(splitMarkdownBlocks(`One.\n\n${fence}Two.\n\nThree.`)).toEqual([
      `One.\n\n${fence}`,
      "Two.\n\n",
      "Three.",
    ]);
  });

  it("reads a rule of many dashes at once", () => {
    const started = performance.now();
    splitMarkdownBlocks(`${"-   ".repeat(5_000)}x`);
    expect(performance.now() - started).toBeLessThan(1_000);
  });

  it("keeps text with document-wide syntax whole", () => {
    expect(splitMarkdownBlocks("A [x][r].\n\n[r]: https://example.com")).toBeNull();
    expect(splitMarkdownBlocks("Note[^1].\n\n[^1]: x")).toBeNull();
    expect(splitMarkdownBlocks("<div>\n\nx\n\n</div>")).toBeNull();
  });
});

describe("splitMarkdownBlocks while a reply streams", () => {
  beforeEach(resetMarkdownBlockCheckpoints);

  it("resuming from a checkpoint cuts exactly as a full scan, character by character", () => {
    for (const sample of [...SAMPLES, ...TRICKY]) {
      resetMarkdownBlockCheckpoints();
      for (let end = 0; end <= sample.length; end += 1) {
        const text = sample.slice(0, end);
        expect(splitMarkdownBlocks(text), JSON.stringify(text)).toEqual(
          splitMarkdownBlocksFresh(text),
        );
      }
    }
  });

  it("stays exact when streams interleave, grow by many lines at once, or are rewound", () => {
    const streams = [...SAMPLES, ...TRICKY];
    const ends = streams.map(() => 0);
    // Nine streams take turns, more than the checkpoints kept, with uneven steps.
    for (let round = 0; round < 400; round += 1) {
      const which = (round * 7) % 9;
      const sample = streams[which] as string;
      ends[which] = Math.min(sample.length, (ends[which] as number) + 1 + (round % 13));
      const text = sample.slice(0, ends[which]);
      expect(splitMarkdownBlocks(text), JSON.stringify(text)).toEqual(
        splitMarkdownBlocksFresh(text),
      );
    }
    // A reply edited in place: the old checkpoint is not a prefix any more.
    for (const text of ["One.\n\nTwo.\n\nThree.", "One.\n\n- Two.\n\nThree.", "One."]) {
      expect(splitMarkdownBlocks(text)).toEqual(splitMarkdownBlocksFresh(text));
    }
  });

  it("reads only the new lines on each delta", () => {
    const para = (index: number) =>
      `Paragraph ${index} with **bold** and \`code\`.\n\n- one\n- two\n\n\`\`\`ts\nconst x = ${index};\n\`\`\`\n\n`;
    let full = "";
    for (let index = 0; full.length < 16_500; index += 1) full += para(index);
    const lines = full.split("\n").length;
    const step = Math.ceil(full.length / 829);
    for (let end = step; end < full.length + step; end += step) {
      splitMarkdownBlocks(full.slice(0, end));
    }
    // A full scan per delta reads ~829 × lines / 2; resuming reads each line
    // about once, plus the open last line again on every delta.
    expect(markdownLinesRead()).toBeLessThan(lines + 829 * 2);
  });
});

describe("Markdown parsing on pathological text", () => {
  it("parses a long run of ']' in linear time (micromark-extension-gfm-footnote patch)", () => {
    // Unpatched, each `]` walked back over every event before it: 32,000
    // took over 13 s here, and 50,000 far longer.
    const started = performance.now();
    html("]".repeat(50_000));
    expect(performance.now() - started).toBeLessThan(5_000);
  }, 60_000);
});

describe("plainBlock", () => {
  const brackets = "[a]".repeat(PLAIN_BLOCK_BRACKETS);

  it("never holds back a finished block for its brackets or its length under the cap", () => {
    expect(plainBlock(brackets, false)).toBe(false);
    expect(plainBlock(`- item\n\n  ${"x".repeat(100_000)}`, false)).toBe(false);
    expect(plainBlock("x".repeat(PLAIN_BLOCK_CHARS + 1), false)).toBe(true);
  });

  it("shows a bracket-heavy open block as text", () => {
    expect(plainBlock(brackets, true)).toBe(true);
  });

  it("does not count brackets in a fence anywhere in the open block, or in code spans", () => {
    const fenced = (body: string) => `1. Response:\n\n   \`\`\`json\n   ${body}\n   \`\`\``;
    expect(plainBlock(fenced(brackets), true)).toBe(false);
    expect(plainBlock(`Prose line\n~~~\n${brackets}\n~~~`, true)).toBe(false);
    expect(plainBlock(`Inline \`${brackets}\` and \`\`${brackets}\`\` end`, true)).toBe(false);
    // An unclosed code span is literal backticks: its brackets count.
    expect(plainBlock(`Inline \`\`${brackets}\` end`, true)).toBe(true);
  });
});

describe("plainSegments", () => {
  it("cuts prose from fenced code, keeping the language and dropping the markers", () => {
    expect(plainSegments("Intro\n\n```ts\nconst a = 1;\n```\nAfter")).toEqual([
      { kind: "text", text: "Intro\n" },
      { kind: "code", text: "const a = 1;", language: "ts" },
      { kind: "text", text: "After" },
    ]);
  });

  it("runs a fence still open to the end, and strips a list item's indent", () => {
    expect(plainSegments('1. Out:\n\n   ```json\n   {"a": [1]}\n   [2]')).toEqual([
      { kind: "text", text: "1. Out:\n" },
      { kind: "code", text: '{"a": [1]}\n[2]', language: "json" },
    ]);
  });
});
