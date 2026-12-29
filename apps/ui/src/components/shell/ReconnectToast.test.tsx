// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { toast } from "sonner";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { ConnectionSnapshot } from "@/lib/client/types";

const mock = vi.hoisted(() => ({
  state: {
    connection: {} as Record<string, unknown>,
    noComputer: false,
    localHostId: "host_atlas" as string | null,
    savedData: null as { savedAt: number; hostKey: string } | null,
    hosts: { host_atlas: { host_id: "host_atlas", name: "atlas" } } as Record<string, unknown>,
  },
  reconnectNow: vi.fn(),
  wake: vi.fn(),
  navigate: vi.fn(),
}));

vi.mock("@/lib/store/appStore", () => ({
  useApp: (selector: (state: unknown) => unknown) => selector(mock.state),
  getClient: () => ({ reconnectNow: mock.reconnectNow, wake: mock.wake }),
  navigate: mock.navigate,
}));

import { Toaster } from "@/components/ui/sonner";
import { DesktopReconnectToast, LOADING_TOAST_AFTER_MS } from "./ReconnectToast";
import { RECONNECT_GRACE_MS } from "./useConnectionProblem";

function connection(next: Partial<ConnectionSnapshot>): void {
  mock.state.connection = {
    status: "degraded",
    attempt: 1,
    transport: "encrypted",
    lastConnectedAt: 1,
    lastEventAt: null,
    latencyMs: null,
    error: null,
    downSince: Date.now(),
    nextRetryAt: null,
    lastClose: null,
    ...next,
  };
}

function online(): void {
  connection({ status: "online", attempt: 0, downSince: null });
}

/** The toast on screen with this title; a dismissed one leaving does not count. */
function shown(title: string): HTMLElement | null {
  const items = screen
    .queryAllByText(title)
    .map((each) => each.closest<HTMLElement>("[data-sonner-toast]"))
    .filter((item): item is HTMLElement => item !== null && item.dataset.removed !== "true");
  expect(items.length).toBeLessThanOrEqual(1);
  return items[0] ?? null;
}

/** Sonner draws a new or dismissed toast on its next timer turn. */
function settle() {
  return act(() => vi.advanceTimersByTimeAsync(500));
}

beforeEach(() => {
  vi.useFakeTimers({ shouldAdvanceTime: false });
  online();
  mock.state.savedData = null;
  mock.reconnectNow.mockReset();
});

afterEach(() => {
  act(() => {
    toast.dismiss();
  });
  cleanup();
  vi.useRealTimers();
});

describe("the loading toast while rein connects", () => {
  const RECONNECTING = "Reconnecting to atlas";

  function desktop(threadsOnScreen = true) {
    return (
      <>
        <Toaster />
        <DesktopReconnectToast threadsOnScreen={threadsOnScreen} />
      </>
    );
  }

  it("never shows on the desktop for a drop that heals quickly", async () => {
    connection({ downSince: Date.now() });
    const view = render(desktop());
    await act(() => vi.advanceTimersByTimeAsync(LOADING_TOAST_AFTER_MS - 500));
    online();
    view.rerender(desktop());
    await act(() => vi.advanceTimersByTimeAsync(LOADING_TOAST_AFTER_MS));
    await settle();
    expect(shown(RECONNECTING)).toBeNull();
  });

  it("leaves the desktop to the banner once reconnecting takes too long", async () => {
    connection({ downSince: Date.now() });
    render(desktop());
    await act(() => vi.advanceTimersByTimeAsync(LOADING_TOAST_AFTER_MS + 100));
    await settle();
    expect(shown(RECONNECTING)).not.toBeNull();
    await act(() => vi.advanceTimersByTimeAsync(RECONNECT_GRACE_MS));
    await settle();
    expect(shown(RECONNECTING)).toBeNull();
  });

  it("says a slow first connect is showing saved threads, only where threads are", async () => {
    mock.state.savedData = {
      savedAt: new Date(2026, 11, 6, 13, 58).getTime(),
      hostKey: "host",
    };
    connection({ status: "connecting", attempt: 0, lastConnectedAt: null, downSince: null });
    const view = render(desktop());
    await act(() => vi.advanceTimersByTimeAsync(LOADING_TOAST_AFTER_MS + 100));
    await settle();
    expect(shown("Connecting to atlas")?.textContent).toContain("Showing saved threads from 13:58");

    view.rerender(desktop(false));
    await settle();
    expect(shown("Connecting to atlas")?.textContent).not.toContain("saved threads");
  });

  it("keeps the desktop toast up when the first dial fails", async () => {
    mock.state.savedData = { savedAt: Date.now(), hostKey: "host" };
    connection({ status: "connecting", attempt: 0, lastConnectedAt: null, downSince: null });
    const view = render(desktop());
    await act(() => vi.advanceTimersByTimeAsync(LOADING_TOAST_AFTER_MS + 100));
    await settle();
    const before = shown("Connecting to atlas");
    expect(before).not.toBeNull();

    connection({ lastConnectedAt: null, downSince: Date.now() });
    view.rerender(desktop());
    await settle();
    expect(shown("Connecting to atlas")).toBe(before);
    expect(shown(RECONNECTING)).toBeNull();
    // Past the hook's own delay, when the failure becomes a problem.
    await act(() => vi.advanceTimersByTimeAsync(1_500));
    expect(shown("Connecting to atlas")).toBe(before);
    fireEvent.click(screen.getByRole("button", { name: "Dismiss" }));
    await settle();
    expect(shown("Connecting to atlas")).toBeNull();
    view.rerender(desktop(false));
    await settle();
    expect(shown("Connecting to atlas")).toBeNull();
  });
});
