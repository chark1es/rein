// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { clearBlockCache } from "@/lib/blockCache";
import { ensureNamespaces } from "@/lib/i18n";

const parses = vi.hoisted(() => ({ count: 0 }));
vi.mock("react-markdown", async (importOriginal) => {
  const actual = await importOriginal<typeof import("react-markdown")>();
  return {
    ...actual,
    default: (options: Parameters<typeof actual.default>[0]) => {
      parses.count += 1;
      return actual.default(options);
    },
  };
});

import { Markdown } from "./Markdown";

await ensureNamespaces(["thread", "ide"]);

const REPLY = [
  "# Heading",
  "Some **bold**, `code`, a [link](https://example.com) and `src/main.rs:12`.",
  "- one\n- two\n\n  - nested",
  "| a | b |\n| - | -: |\n| 1 | 2 |",
  '```tsx\nreturn <div title="x">1 < 2</div>;\n```',
  "> quoted\n\n1. first\n2. second",
].join("\n\n");

beforeEach(() => {
  clearBlockCache();
  parses.count = 0;
});
afterEach(cleanup);

describe("finished blocks kept across mounts", () => {
  it("parses nothing when a reply mounts again, and draws exactly the same", () => {
    const message = <Markdown text={REPLY} interceptHtmlLinks />;
    const first = render(message);
    const fresh = first.container.innerHTML;
    const parsed = parses.count;
    expect(parsed).toBeGreaterThan(3);
    first.unmount();
    expect(render(message).container.innerHTML).toBe(fresh);
    expect(parses.count).toBe(parsed);

    // And the same as with nothing kept.
    const kept = renderToStaticMarkup(message);
    clearBlockCache();
    expect(renderToStaticMarkup(message)).toBe(kept);
  });

  it("does not hand a thread's block to a view that shows links another way", () => {
    const text = "[report](reports/chart.png)";
    const thread = render(<Markdown text={text} interceptHtmlLinks />);
    expect(thread.container.querySelector(".md-file-ref")).toBeTruthy();
    const other = render(<Markdown text={text} />);
    expect(other.container.querySelector(".md-file-ref")).toBeNull();
    expect(other.container.querySelector("a")).toBeTruthy();
  });

  it("keeps nothing of a block still being written", () => {
    const view = render(<Markdown text="One" streaming />);
    for (const text of ["One t", "One tw", "One two"]) {
      view.rerender(<Markdown text={text} streaming />);
    }
    const parsed = parses.count;
    render(<Markdown text="One tw" />);
    expect(parses.count).toBe(parsed + 1);
  });

  it("keeps the same elements on the page when the open block finishes", () => {
    const view = render(<Markdown text="Some words" streaming />);
    const paragraph = view.container.querySelector("p");
    view.rerender(<Markdown text="Some words" />);
    expect(view.container.querySelector("p")).toBe(paragraph);
  });
});

describe("Copy on a code block", () => {
  it("lays out both labels, so pressing it changes no width", async () => {
    Object.defineProperty(navigator, "clipboard", {
      value: { writeText: vi.fn(async () => undefined) },
      configurable: true,
    });
    render(<Markdown text={"```ts\nconst a = 1;\n```"} />);
    const copy = screen.getByRole("button", { name: "Copy code" });
    const labels = () =>
      [...copy.querySelectorAll<HTMLElement>(".q-swap > .q-swap-i")].map((label) => [
        label.textContent,
        label.dataset.on !== undefined,
      ]);
    expect(labels()).toEqual([
      ["Copy", true],
      ["Copied", false],
    ]);
    fireEvent.click(copy);
    await waitFor(() =>
      expect(labels()).toEqual([
        ["Copy", false],
        ["Copied", true],
      ]),
    );
  });

  it("reads a right-to-left reply in its direction and its code left to right", () => {
    const { container } = render(
      <Markdown text={"שלום\n\n```ts\nconst a = 1;\n```"} interceptHtmlLinks />,
    );
    expect(container.querySelector(".stream-prose")?.getAttribute("dir")).toBe("auto");
    expect(container.querySelector("pre")?.closest("[dir]")?.getAttribute("dir")).toBe("ltr");
  });
});
