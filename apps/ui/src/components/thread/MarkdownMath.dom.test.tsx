// @vitest-environment jsdom
import { readFileSync } from "node:fs";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";

import { ensureNamespaces } from "@/lib/i18n";
import { copyMath, setMathRendering } from "@/lib/math/detect";

const loads = vi.hoisted(() => ({ count: 0 }));

// Counts every load of the lazy math chunk; the module itself is real.
vi.mock("./MathMarkdownBlock", async (importOriginal) => {
  loads.count += 1;
  return importOriginal();
});

import { copyKeepingTex } from "@/lib/math/copy";

import { Markdown } from "./Markdown";

await ensureNamespaces(["thread"]);

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let roots: Root[] = [];

async function render(text: string, math = true, thread = true): Promise<HTMLElement> {
  const container = document.createElement("div");
  document.body.appendChild(container);
  const root = createRoot(container);
  await act(async () => {
    root.render(<Markdown text={text} interceptHtmlLinks={thread} math={math} />);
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
    const container = await render(
      "Energy $E = mc^2$.\n\nInline \\(x^2\\) and display:\n\n\\[\\frac{a}{b}\\]",
    );
    for (let tries = 0; tries < 50 && !container.textContent?.includes("\\("); tries += 1) {
      await act(async () => {
        await new Promise((resolve) => setTimeout(resolve, 20));
      });
    }
    expect(container.querySelector(".katex")).toBeNull();
    expect(container.textContent).toContain("$E = mc^2$");
    // Markdown would have eaten the backslashes: (x^2) and [\frac{a}{b}].
    expect(container.textContent).toContain("Inline \\(x^2\\) and display:");
    expect(container.textContent).toContain("\\[\\frac{a}{b}\\]");
  });

  it("leaves link destinations and citations alone", async () => {
    const container = await render(
      "See [docs](https://example.com/\\(a\\)) and [edit](https://e.com/items/$id$/edit), " +
        "as [1] says \\[1\\] and \\[2, 3\\]. Also <https://example.com/$a$> and $y$.",
    );
    await typeset(container);
    const links = [...container.querySelectorAll("a")].map((a) => a.getAttribute("href"));
    expect(links).toEqual([
      "https://example.com/(a)",
      "https://e.com/items/$id$/edit",
      "https://example.com/$a$",
    ]);
    // The citations stay text; only $y$ is a formula.
    expect(container.textContent).toContain("says [1] and [2, 3].");
    const formulas = container.querySelectorAll<HTMLElement>("[data-tex-source]");
    expect([...formulas].map((formula) => formula.dataset.texSource)).toEqual(["$y$"]);
  });

  for (const math of [true, false]) {
    it(`keeps links whole after an earlier dollar and bare URLs with math ${math ? "on" : "off"}`, async () => {
      setMathRendering(math);
      // Outside a thread, so a site-relative link is a plain link (a thread
      // makes it a file reference); the formulas are found the same way.
      const container = await render(
        "Set $TOKEN, then [edit](/items/$id$/edit)\n\n" +
          "Open https://example.com/items/$id$/edit now, then $y$.",
        true,
        false,
      );
      if (math) await typeset(container);
      else {
        for (let tries = 0; tries < 50 && !container.textContent?.includes("$y$"); tries += 1) {
          await act(async () => {
            await new Promise((resolve) => setTimeout(resolve, 20));
          });
        }
      }
      const links = [...container.querySelectorAll("a")].map((a) => a.getAttribute("href"));
      expect(links).toEqual(["/items/$id$/edit", "https://example.com/items/$id$/edit"]);
      expect(container.textContent).toContain("Set $TOKEN, then edit");
      expect(container.innerHTML).not.toMatch(/%EE%80|\u{E000}/u);
      const sources = [...container.querySelectorAll<HTMLElement>("[data-tex-source]")].map(
        (formula) => formula.dataset.texSource,
      );
      expect(sources).toEqual(math ? ["$y$"] : []);
      if (!math) expect(container.textContent).toContain("then $y$.");
    });
  }

  it("copies prose around inline TeX with the TeX exactly as written", async () => {
    const container = await render("Sum   is $a  +  b$ here,\nand \\(c\\;\\;d\\) too.");
    await typeset(container);
    expect(copyAll(container)).toBe("Sum is $a  +  b$ here, and \\(c\\;\\;d\\) too.");
  });

  it("copies a fenced formula in a list item as the fence its author wrote", async () => {
    const container = await render("- one\n- ```math\n  x^2\n  ```\n- three");
    await typeset(container);
    const formula = container.querySelector<HTMLElement>("[data-tex-source]");
    expect(formula?.dataset.texSource).toBe("```math\nx^2\n```");
    expect(copyAll(container)).toContain("one\n\n```math\nx^2\n```\n\nthree");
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
    expect(copied).toBe("A $x^2$ b.");
    expect(event.preventDefault).toHaveBeenCalled();
  });

  /** Selects everything in `container` and returns what copying puts out. */
  function copyAll(container: HTMLElement): string {
    const range = document.createRange();
    range.selectNodeContents(container);
    const selection = window.getSelection();
    selection?.removeAllRanges();
    selection?.addRange(range);
    let copied = "";
    // The handler Markdown calls; the math chunk installed the real one.
    copyMath({
      clipboardData: {
        setData: (_type: string, value: string) => {
          copied = value;
        },
      },
      preventDefault: vi.fn(),
    } as unknown as Parameters<typeof copyKeepingTex>[0]);
    return copied;
  }

  it("keeps paragraph and list breaks when copying across math", async () => {
    const container = await render("Para A $x$.\n\nPara B.\n\n1. $a$ one\n2. $b$ two");
    await typeset(container);
    expect(copyAll(container)).toBe("Para A $x$.\n\nPara B.\n\n$a$ one\n$b$ two");
  });

  it("copies a fenced formula as the fence its author wrote", async () => {
    const fence = "~~~~math\n\\int_0^1 x\\,dx\n~~~~";
    const container = await render(`Before.\n\n${fence}\n\nAfter.`);
    await typeset(container);
    const formula = container.querySelector<HTMLElement>("[data-tex-source]");
    expect(formula?.dataset.texSource).toBe(fence);
    expect(formula?.classList.contains("rein-math-display")).toBe(true);
    expect(copyAll(container)).toBe(`Before.\n\n${fence}\n\nAfter.`);
  });

  it("keeps KaTeX out of the startup code", () => {
    // Only a dynamic import may name the math chunk; a static import would
    // put KaTeX in the startup bundle (docs/performance.md).
    const source = readFileSync(`${process.cwd()}/src/components/thread/Markdown.tsx`, "utf8");
    expect(source).not.toMatch(
      /from "katex"|from "\.\/MathMarkdownBlock"|from "@\/lib\/math\/(markdownMath|copy)"/,
    );
    // Loaded through `lazyChunk`, so a chunk that does not arrive falls back
    // to plain Markdown and the next block asks again (ADR-222).
    expect(source).toMatch(/lazyChunk\(\(\) => import\("\.\/MathMarkdownBlock"\)/);
    // The scanner's chunk never names KaTeX; only its own nested chunk does,
    // so math turned off never loads it.
    const block = readFileSync(
      `${process.cwd()}/src/components/thread/MathMarkdownBlock.tsx`,
      "utf8",
    );
    expect(block).not.toMatch(/from "katex"|katex\.min\.css/);
    expect(block).toMatch(/import\("@\/lib\/math\/katexRender"\)/);
  });
});
