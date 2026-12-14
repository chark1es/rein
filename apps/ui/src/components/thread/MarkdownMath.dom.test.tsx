// @vitest-environment jsdom
import { readFileSync } from "node:fs";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";

import { setMathRendering } from "@/lib/math/detect";

const loads = vi.hoisted(() => ({ count: 0 }));

// Counts every load of the lazy math chunk; the module itself is real.
vi.mock("./MathMarkdownBlock", async (importOriginal) => {
  loads.count += 1;
  return importOriginal();
});

import { copyKeepingTex, Markdown } from "./Markdown";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let roots: Root[] = [];

async function render(text: string, math = true): Promise<HTMLElement> {
  const container = document.createElement("div");
  document.body.appendChild(container);
  const root = createRoot(container);
  await act(async () => {
    root.render(<Markdown text={text} interceptHtmlLinks math={math} />);
  });
  roots.push(root);
  return container;
}

/** Waits for the lazy chunk (and KaTeX) to arrive and render. */
async function typeset(container: HTMLElement): Promise<void> {
  for (let tries = 0; tries < 100 && !container.querySelector(".katex"); tries += 1) {
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 20));
    });
  }
}

afterEach(() => {
  act(() => {
    for (const root of roots) root.unmount();
  });
  roots = [];
  document.body.innerHTML = "";
  setMathRendering(true);
});

describe("math in replies", () => {
  it("never loads KaTeX for a reply without math, prices included", async () => {
    const before = loads.count;
    const container = await render("It costs $5 and $10.\n\nOne $ alone.");
    expect(loads.count).toBe(before);
    expect(container.querySelector(".katex")).toBeNull();
    expect(container.textContent).toContain("It costs $5 and $10.");
  });

  it("typesets inline and display math and keeps the source for copying", async () => {
    const container = await render("Energy $E = mc^2$.\n\n$$\\frac{a}{b}$$");
    await typeset(container);
    expect(loads.count).toBeGreaterThan(0);
    const formulas = container.querySelectorAll<HTMLElement>("[data-tex-source]");
    expect([...formulas].map((formula) => formula.dataset.texSource)).toEqual([
      "$E = mc^2$",
      "$$\\frac{a}{b}$$",
    ]);
    expect(formulas[0]?.querySelector(".katex")).not.toBeNull();
    expect(formulas[1]?.classList.contains("rein-math-display")).toBe(true);
  });

  it("keeps a backslash TeX would lose to Markdown", async () => {
    const container = await render("Sets: \\(\\{1, 2\\}\\)");
    await typeset(container);
    const annotation = container.querySelector("annotation");
    expect(annotation?.textContent).toBe("\\{1, 2\\}");
  });

  it("shows the TeX as written when math is off on this device", async () => {
    setMathRendering(false);
    const container = await render("Energy $E = mc^2$.");
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 50));
    });
    expect(container.querySelector(".katex")).toBeNull();
    expect(container.textContent).toContain("$E = mc^2$");
  });

  it("does not typeset a message that did not ask for math", async () => {
    const container = await render("Energy $E = mc^2$.", false);
    expect(container.querySelector(".katex")).toBeNull();
  });

  it("copies formulas as their TeX source", async () => {
    const container = await render("A $x^2$ b.");
    await typeset(container);
    const paragraph = container.querySelector("p");
    if (!paragraph) throw new Error("no paragraph");
    const range = document.createRange();
    range.selectNodeContents(paragraph);
    const selection = window.getSelection();
    selection?.removeAllRanges();
    selection?.addRange(range);
    let copied = "";
    const event = {
      clipboardData: {
        setData: (_type: string, value: string) => {
          copied = value;
        },
      },
      preventDefault: vi.fn(),
    } as unknown as Parameters<typeof copyKeepingTex>[0];
    copyKeepingTex(event);
    expect(copied.replace(/\s+/g, " ").trim()).toBe("A $x^2$ b.");
    expect(event.preventDefault).toHaveBeenCalled();
  });

  it("keeps KaTeX out of the startup code", () => {
    // Only a dynamic import may name the math chunk; a static import would
    // put KaTeX in the startup bundle (docs/performance.md).
    const source = readFileSync(`${process.cwd()}/src/components/thread/Markdown.tsx`, "utf8");
    expect(source).not.toMatch(/from "katex"|from "\.\/MathMarkdownBlock"|markdownMath"/);
    expect(source).toMatch(/lazy\(\(\) => import\("\.\/MathMarkdownBlock"\)\)/);
  });
});
