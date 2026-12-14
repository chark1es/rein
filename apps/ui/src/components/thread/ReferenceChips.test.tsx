// @vitest-environment jsdom

import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";

// The app sets up translations in main.tsx; a component test loads them itself.
import "@/lib/i18n";

import { ReferenceChips } from "./ReferenceChips";

await ensureNamespaces(["composer"]);

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
});

describe("ReferenceChips", () => {
  it("names each chip's card trigger after the chip, so the tooltip has an accessible name", () => {
    vi.useFakeTimers();
    const warn = vi.spyOn(console, "warn").mockImplementation(() => undefined);
    render(
      <ReferenceChips
        references={[
          { kind: "thread", threadId: "thr_1", host: "h", title: "Billing retries" },
          {
            kind: "pr",
            number: 12,
            title: "Fix retries",
            url: "https://example.com/pr/12",
            repo: "acme/app",
          },
        ]}
        onRemove={() => undefined}
      />,
    );
    // The tooltip checks its trigger's name on the next tick.
    act(() => {
      vi.runAllTimers();
    });
    const messages = warn.mock.calls.map((call) => call.map(String).join(" "));
    expect(messages.filter((message) => message.includes("no accessible name"))).toEqual([]);
    expect(screen.getByLabelText("Billing retries")).toBeTruthy();
    expect(screen.getByLabelText("#12 Fix retries")).toBeTruthy();
  });
});
