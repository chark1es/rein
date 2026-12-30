// @vitest-environment jsdom
import { cleanup, render, screen } from "@testing-library/react";
import type { Components } from "react-markdown";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";
import { Markdown } from "./Markdown";

await ensureNamespaces(["thread"]);

beforeEach(() => {
  vi.spyOn(console, "error").mockImplementation(() => {});
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

describe("Markdown blocks", () => {
  it("draws a block that fails as its text and keeps the rest of the message", () => {
    // Stands in for a parser or plugin edge case on one block of a reply.
    const components: Components = {
      p: ({ children }) => {
        if (String(children).includes("boom")) throw new Error("plugin edge case");
        return <p>{children}</p>;
      },
    };
    render(
      <Markdown
        text={"First paragraph.\n\nThis one goes boom.\n\nLast one."}
        components={components}
      />,
    );
    expect(screen.getByText("First paragraph.")).toBeTruthy();
    expect(screen.getByText("Last one.")).toBeTruthy();
    expect(document.querySelector("[data-block-fallback]")?.textContent?.trim()).toBe(
      "This one goes boom.",
    );
  });
});
