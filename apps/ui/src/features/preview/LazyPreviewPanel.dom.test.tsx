// @vitest-environment jsdom
import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

/*
 * The Preview tab loads on first use (ADR-158). When its code does not arrive
 * (a deploy renamed it and the one reload did not help, or the network is
 * down), the tab says so with Retry; the app around it stays.
 */

vi.mock("./PreviewPanel", () => {
  throw new Error("Failed to fetch dynamically imported module");
});

import "@/lib/i18n";
import type { ThreadSummary } from "@/gen";
import { PreviewPanel } from "./LazyPreviewPanel";

afterEach(() => cleanup());

describe("the Preview tab loaded on first use", () => {
  it("shows Retry inside the tab when its code does not arrive", async () => {
    vi.spyOn(console, "error").mockImplementation(() => undefined);
    const thread = { thread_id: "t1", workspace_path: "/w", host: "h" } as ThreadSummary;
    const { container } = render(
      <main aria-label="app">
        <p>the thread</p>
        <PreviewPanel thread={thread} path={null} variant="phone" />
      </main>,
    );
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("This screen didn't load");
    expect(screen.getByRole("button", { name: "Retry" })).toBeTruthy();
    // The failure keeps the tab's frame, and the rest of the app still shows.
    expect(alert.closest(".q-pv.q-pv-phone")).not.toBeNull();
    expect(container.textContent).toContain("the thread");
  });
});
