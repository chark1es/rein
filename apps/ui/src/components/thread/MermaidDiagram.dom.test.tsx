// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { closeThreadFind, openThreadFind } from "@/features/threadFind/store";
import { ensureNamespaces } from "@/lib/i18n";
import { clearDrawings, DIAGRAM_MAX_CHARS, type Drawing } from "@/lib/mermaid/drawings";
import { setTheme } from "@/lib/store/appStore";

type Ask = { source: string; theme: string; answer: (drawing: Drawing | null) => void };
const draws = vi.hoisted(() => ({ loads: 0, asks: [] as Ask[] }));

vi.mock("@/lib/mermaid/draw", () => {
  draws.loads += 1;
  return {
    drawDiagram: (source: string, theme: string) =>
      new Promise<Drawing | null>((answer) => draws.asks.push({ source, theme, answer })),
  };
});

import { Markdown } from "./Markdown";
import { MessageThreadContext } from "./MessageMedia";

await ensureNamespaces(["thread"]);

const SOURCE = "flowchart LR\n  A --> B";
const FENCE = `\`\`\`mermaid\n${SOURCE}\n\`\`\``;
const drawing: Drawing = { svg: "<svg><script>alert(1)</script></svg>", width: 400, height: 200 };

const image = () => document.querySelector("img");
const source = () => document.querySelector("pre")?.textContent ?? null;

/** Lets the lazy import and its effects run. */
async function settle() {
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 20));
  });
}

async function answer(index: number, result: Drawing | null) {
  await act(async () => draws.asks[index]?.answer(result));
}

beforeEach(() => {
  let next = 0;
  URL.createObjectURL = vi.fn(() => `blob:rein/${++next}`);
  URL.revokeObjectURL = vi.fn();
  setTheme("light");
});

afterEach(() => {
  cleanup();
  closeThreadFind();
  clearDrawings();
  draws.asks = [];
});

describe("a mermaid block", () => {
  // First: the module mock counts the import once.
  it("stays source and loads nothing while it streams, or when it is another language", async () => {
    render(<Markdown text={FENCE} streaming />);
    render(<Markdown text={"```ts\nconst a = 1;\n```"} />);
    render(<Markdown text={`\`\`\`mermaid\n${"x".repeat(DIAGRAM_MAX_CHARS + 1)}\n\`\`\``} />);
    await settle();
    expect(draws.loads).toBe(0);
    expect(image()).toBeNull();
    expect(source()).toContain("A --> B");
  });

  it("keeps its source until the drawing is ready, then shows it through an <img> blob", async () => {
    const view = render(<Markdown text={FENCE} />);
    await settle();
    expect(source()).toContain("A --> B");
    expect(screen.queryByRole("radiogroup")).toBeNull();
    await answer(0, drawing);
    expect(image()?.getAttribute("src")).toMatch(/^blob:/);
    expect(document.querySelector("svg script, .stream-prose script")).toBeNull();
    expect(source()).toBeNull();
    view.unmount();
    expect(URL.revokeObjectURL).toHaveBeenCalledTimes(1);
  });

  it("switches between the diagram and its code", async () => {
    render(<Markdown text={FENCE} />);
    await settle();
    await answer(0, drawing);
    fireEvent.click(screen.getByRole("radio", { name: "Code" }));
    expect(image()).toBeNull();
    expect(source()).toContain("A --> B");
    fireEvent.click(screen.getByRole("radio", { name: "Diagram" }));
    expect(image()).not.toBeNull();
  });

  it("keeps its source when it cannot be drawn, or the image does not open", async () => {
    const first = render(<Markdown text={FENCE} />);
    await settle();
    await answer(0, null);
    expect(source()).toContain("A --> B");
    expect(screen.queryByRole("radiogroup")).toBeNull();
    first.unmount();

    render(<Markdown text={FENCE} />);
    await settle();
    await answer(1, drawing);
    fireEvent.error(image() as HTMLImageElement);
    expect(image()).toBeNull();
    expect(source()).toContain("A --> B");
  });

  it("is drawn again for the other theme, keeping the old drawing meanwhile", async () => {
    render(<Markdown text={FENCE} />);
    await settle();
    await answer(0, drawing);
    act(() => setTheme("dark"));
    await settle();
    expect(draws.asks.map((ask) => ask.theme)).toEqual(["light", "dark"]);
    expect(image()).not.toBeNull();
    const before = image()?.getAttribute("src");
    await answer(1, { ...drawing, svg: "<svg/>" });
    expect(image()?.getAttribute("src")).not.toBe(before);
  });

  it("shows its source while find in thread matches it", async () => {
    render(
      <MessageThreadContext.Provider
        value={{ threadId: "thread_1", workspace: "/work", streaming: false }}
      >
        <Markdown text={FENCE} interceptHtmlLinks />
      </MessageThreadContext.Provider>,
    );
    await settle();
    await answer(0, drawing);
    act(() => openThreadFind("thread_1", "a -->"));
    expect(source()).toContain("A --> B");
    act(() => openThreadFind("thread_1", "elsewhere"));
    expect(image()).not.toBeNull();
    act(() => openThreadFind("thread_2", "a -->"));
    expect(image()).not.toBeNull();
  });
});
