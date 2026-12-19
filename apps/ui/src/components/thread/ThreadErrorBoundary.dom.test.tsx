// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";

import type { ThreadSummary } from "@/gen";
import {
  HEALTHY_AFTER_MS,
  resetRenderHealthForTests,
  waitForQuietRender,
} from "@/lib/renderHealth";
import { getState, store } from "@/lib/store/appStore";
import { installPopupStubs, stubPhoneLayout } from "@/test/popups";
import { ThreadErrorBoundary } from "./ThreadErrorBoundary";

const title = "Fix the parser";

function seed(): void {
  store.setState({
    ...getState(),
    threads: {
      thread_1: { thread_id: "thread_1", title } as ThreadSummary,
    },
  });
}

/** A thread screen that fails to draw while `broken.now` is true. */
const broken = { now: true };
function Pane({ label }: { label: string }) {
  if (broken.now) throw new Error("item.attachments is undefined");
  return <main aria-label={label}>{label}</main>;
}

beforeAll(installPopupStubs);
afterEach(() => {
  cleanup();
  broken.now = true;
});

describe("ThreadErrorBoundary", () => {
  it("fails the phone's OTA probation when a thread cannot be drawn", async () => {
    stubPhoneLayout(true);
    seed();
    vi.spyOn(console, "error").mockImplementation(() => undefined);
    resetRenderHealthForTests();
    vi.useFakeTimers();
    try {
      // Probation is running when the restored thread route fails to draw.
      const quiet = waitForQuietRender(HEALTHY_AFTER_MS);
      const settled = quiet.then(
        () => "healthy",
        () => "rejected",
      );
      render(
        <ThreadErrorBoundary threadId="thread_1">
          <Pane label="thread one" />
        </ThreadErrorBoundary>,
      );
      await vi.advanceTimersByTimeAsync(HEALTHY_AFTER_MS + 100);
      expect(await settled).toBe("rejected");
    } finally {
      vi.useRealTimers();
      resetRenderHealthForTests();
    }
  });

  for (const phone of [true, false]) {
    it(`keeps the header and offers a retry when the screen fails to draw (${phone ? "phone" : "desktop"})`, async () => {
      stubPhoneLayout(phone);
      seed();
      vi.spyOn(console, "error").mockImplementation(() => undefined);
      render(
        <ThreadErrorBoundary threadId="thread_1">
          <Pane label="thread one" />
        </ThreadErrorBoundary>,
      );
      // Not a blank window: where the person is, what happened, a way on.
      expect(screen.getAllByText(title).length).toBeGreaterThan(0);
      expect(screen.getByRole("alert").textContent).toContain("This thread couldn’t be shown");
      // The raw failure is not body copy; it sits behind Details for a report.
      expect(screen.getByRole("alert").textContent).toContain("The thread itself is fine");
      const details = screen.getByRole("button", { name: "Details" });
      await act(async () => {
        fireEvent.click(details);
      });
      expect(screen.getByRole("alert").textContent).toContain("item.attachments is undefined");
      expect(screen.getByRole("button", { name: "Copy diagnostics" })).toBeTruthy();
      expect(screen.getByRole("button", { name: "Back to inbox" })).toBeTruthy();

      broken.now = false;
      await act(async () => {
        fireEvent.click(screen.getByRole("button", { name: "Retry" }));
      });
      expect(screen.getByRole("main", { name: "thread one" })).toBeTruthy();
    });
  }

  it("draws another thread afresh", () => {
    stubPhoneLayout(true);
    seed();
    vi.spyOn(console, "error").mockImplementation(() => undefined);
    const { rerender } = render(
      <ThreadErrorBoundary threadId="thread_1">
        <Pane label="thread one" />
      </ThreadErrorBoundary>,
    );
    expect(screen.getByRole("alert")).toBeTruthy();
    broken.now = false;
    rerender(
      <ThreadErrorBoundary threadId="thread_2">
        <Pane label="thread two" />
      </ThreadErrorBoundary>,
    );
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.getByRole("main", { name: "thread two" })).toBeTruthy();
  });
});
