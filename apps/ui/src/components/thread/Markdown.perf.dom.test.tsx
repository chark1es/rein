// @vitest-environment jsdom
import { act, cleanup, render } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";
import { canHighlight, HIGHLIGHT_MAX_LINES, Markdown } from "./Markdown";

await ensureNamespaces(["thread"]);

const highlightCode = vi.fn(
  async (code: string) => `<pre class="shiki"><code>${code}</code></pre>`,
);
vi.mock("@/lib/theme/codeTheme", () => ({ highlightCode }));

afterEach(() => {
  cleanup();
  highlightCode.mockClear();
});

const fence = (lines: number) =>
  `\`\`\`ts\n${Array.from({ length: lines }, (_, index) => `const v${index} = ${index};`).join("\n")}\n\`\`\``;

/** Lets the code block's dynamic import and highlight settle. */
async function settle() {
  for (let index = 0; index < 5; index += 1) {
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
  }
}

describe("Markdown on big or pathological input", () => {
  it("colours an ordinary code block", async () => {
    render(<Markdown text={fence(10)} />);
    await settle();
    expect(highlightCode).toHaveBeenCalledTimes(1);
  });

  it("never asks Shiki to colour a block past the cap, and shows it with its language", async () => {
    expect(canHighlight("x\n".repeat(HIGHLIGHT_MAX_LINES - 1))).toBe(true);
    expect(canHighlight("x\n".repeat(HIGHLIGHT_MAX_LINES))).toBe(false);
    expect(canHighlight("x".repeat(200_001))).toBe(false);
    const { container } = render(<Markdown text={fence(5_000)} />);
    await settle();
    expect(highlightCode).not.toHaveBeenCalled();
    expect(container.textContent).toContain("ts");
    expect(container.querySelector("pre code")?.textContent).toContain("const v4999 = 4999;");
  });

  it("shows a bracket-heavy open block as its text, and parses it once it finishes", () => {
    const text = `${"[a".repeat(3_000)}${"]".repeat(3_000)}`;
    const { container, rerender } = render(<Markdown text={text} streaming />);
    const plain = container.querySelector("p");
    expect(plain?.style.whiteSpace).toBe("pre-wrap");
    expect(plain?.textContent).toBe(text);
    rerender(<Markdown text={text} />);
    expect(container.querySelector("p")?.style.whiteSpace).toBe("");
  });

  // ~50 KB of minified JSON, over 4,000 brackets, in a fence that is not the
  // block's first line.
  const json = JSON.stringify(
    Array.from({ length: 1_400 }, (_, index) => ({ id: index, tags: ["a", "b"], v: [index] })),
  );
  it.each([
    ["inside a list item", `1. Response:\n\n   \`\`\`json\n   ${json}\n   \`\`\``],
    ["right after a prose line", `Here is the response:\n\`\`\`json\n${json}\n\`\`\``],
  ])("renders a big JSON fence %s as a code block once finished", async (_where, text) => {
    expect(json.length).toBeGreaterThan(48_000);
    const { container } = render(<Markdown text={text} />);
    await settle();
    expect(container.textContent).not.toContain("```");
    const code = container.querySelector("pre code");
    expect(code?.textContent).toContain(json.slice(0, 200));
    expect(container.textContent).toContain("json");
  });

  it("shows a huge open fence as a code well with its language, not raw markers", () => {
    const text = `Here it is:\n\n\`\`\`json\n${json}\n`;
    const { container, rerender } = render(<Markdown text={text} streaming />);
    expect(container.textContent).not.toContain("```");
    expect(container.querySelector("pre code")?.textContent).toBe(json);
    expect(container.textContent).toContain("json");
    rerender(<Markdown text={`${text}\`\`\``} />);
    expect(container.textContent).not.toContain("```");
    expect(container.querySelector("pre code")?.textContent).toBe(json);
  });

  it("keeps a huge open block plain while it streams, and parses it once it is done", () => {
    const text = `- ${"item text ".repeat(4_000)}`;
    const { container, rerender } = render(<Markdown text={text} streaming />);
    expect(container.querySelector("ul")).toBeNull();
    expect(container.querySelector("p")?.style.whiteSpace).toBe("pre-wrap");
    rerender(<Markdown text={text} />);
    expect(container.querySelector("ul")).not.toBeNull();
  });
});
