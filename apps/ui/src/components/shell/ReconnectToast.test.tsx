// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { StrictMode } from "react";
import { toast } from "sonner";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { ConnectionSnapshot } from "@/lib/client/types";

const mock = vi.hoisted(() => ({
  state: {
    connection: {} as Record<string, unknown>,
    noComputer: false,
    localHostId: "host_atlas" as string | null,
    hosts: { host_atlas: { host_id: "host_atlas", name: "atlas" } } as Record<string, unknown>,
  },
  reconnectNow: vi.fn(),
  wake: vi.fn(),
  navigate: vi.fn(),
  clientListeners: new Set<() => void>(),
}));

vi.mock("@/lib/store/appStore", () => ({
  useApp: (selector: (state: unknown) => unknown) => selector(mock.state),
  getClient: () => ({ reconnectNow: mock.reconnectNow, wake: mock.wake }),
  navigate: mock.navigate,
  onClientChange: (listener: () => void) => {
    mock.clientListeners.add(listener);
    return () => mock.clientListeners.delete(listener);
  },
}));

import { Toaster } from "@/components/ui/sonner";
import { clientProto } from "@/lib/client/errors";
import { PhoneReconnectToast, RECONNECT_TOAST_AFTER_MS } from "./ReconnectToast";

function connection(next: Partial<ConnectionSnapshot>): void {
  mock.state.connection = {
    status: "degraded",
    attempt: 1,
    transport: "encrypted",
    lastConnectedAt: null,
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

function shell() {
  return (
    <>
      <Toaster />
      <PhoneReconnectToast />
    </>
  );
}

const TITLE = "Can't reconnect to atlas";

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
  mock.reconnectNow.mockReset();
});

afterEach(() => {
  act(() => {
    toast.dismiss();
  });
  cleanup();
  vi.useRealTimers();
});

describe("the phone's reconnect toast (ADR-160)", () => {
  it("stays quiet while rein reconnects, then says it can't, with Retry now", async () => {
    const view = render(shell());
    connection({ downSince: Date.now() });
    view.rerender(shell());

    await act(() => vi.advanceTimersByTimeAsync(RECONNECT_TOAST_AFTER_MS - 500));
    expect(shown(TITLE)).toBeNull();

    await act(() => vi.advanceTimersByTimeAsync(600));
    await settle();
    expect(shown(TITLE)).not.toBeNull();
    expect(screen.getByText("rein keeps trying")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Retry now" }));
    expect(mock.reconnectNow).toHaveBeenCalledTimes(1);
  });

  it("goes away when the connection comes back", async () => {
    const view = render(shell());
    connection({ downSince: Date.now() - RECONNECT_TOAST_AFTER_MS - 1_000 });
    view.rerender(shell());
    await settle();
    expect(shown(TITLE)).not.toBeNull();

    online();
    view.rerender(shell());
    await act(() => vi.advanceTimersByTimeAsync(1_000));
    expect(shown(TITLE)).toBeNull();
  });

  it("says so again after a Retry that does not reconnect", async () => {
    const view = render(shell());
    connection({ downSince: Date.now() - RECONNECT_TOAST_AFTER_MS - 1_000 });
    view.rerender(shell());
    await settle();
    fireEvent.click(screen.getByRole("button", { name: "Retry now" }));
    await act(() => vi.advanceTimersByTimeAsync(1_000));
    expect(shown(TITLE)).toBeNull();

    // Still down, and the client keeps the outage's start through a retry.
    view.rerender(shell());
    await act(() => vi.advanceTimersByTimeAsync(RECONNECT_TOAST_AFTER_MS));
    await settle();
    expect(shown(TITLE)).not.toBeNull();
  });

  it("says why when the phone has no network", async () => {
    const onLine = vi.spyOn(window.navigator, "onLine", "get").mockReturnValue(false);
    try {
      const view = render(shell());
      connection({ downSince: Date.now() - RECONNECT_TOAST_AFTER_MS - 1_000 });
      view.rerender(shell());
      await settle();
      expect(shown(TITLE)).not.toBeNull();
      expect(screen.getByText("This device is offline · rein keeps trying")).toBeTruthy();
      // Nothing to retry until the network is back.
      expect(screen.queryByRole("button", { name: "Retry now" })).toBeNull();
    } finally {
      onLine.mockRestore();
    }
  });

  it("leaves a problem the person must fix to the bar", async () => {
    const view = render(shell());
    connection({
      status: "offline",
      downSince: Date.now() - RECONNECT_TOAST_AFTER_MS - 1_000,
      error: clientProto("unauthorized", "unauthorized"),
    });
    view.rerender(shell());
    await act(() => vi.advanceTimersByTimeAsync(RECONNECT_TOAST_AFTER_MS));
    expect(shown(TITLE)).toBeNull();
  });

  it("says Retry now once the phone's network is back and the computer still isn't", async () => {
    const onLine = vi.spyOn(window.navigator, "onLine", "get").mockReturnValue(false);
    try {
      const view = render(shell());
      connection({ downSince: Date.now() - RECONNECT_TOAST_AFTER_MS - 1_000 });
      view.rerender(shell());
      await settle();
      expect(screen.getByText("This device is offline · rein keeps trying")).toBeTruthy();

      onLine.mockReturnValue(true);
      window.dispatchEvent(new Event("online"));
      connection({ downSince: Date.now() - RECONNECT_TOAST_AFTER_MS - 2_000, attempt: 4 });
      view.rerender(shell());
      await settle();
      const toast = shown(TITLE);
      expect(toast?.textContent).not.toContain("This device is offline");
      expect(toast?.textContent).toContain("rein keeps trying");
      expect(toast?.querySelector("[data-action]")?.textContent).toBe("Retry now");
    } finally {
      onLine.mockRestore();
    }
  });

  it("stays closed for this outage once the person closes it", async () => {
    const view = render(shell());
    connection({ downSince: Date.now() - RECONNECT_TOAST_AFTER_MS - 1_000 });
    view.rerender(shell());
    await settle();
    fireEvent.click(screen.getByRole("button", { name: "Dismiss" }));
    await settle();
    expect(shown(TITLE)).toBeNull();

    connection({
      downSince: (mock.state.connection.downSince as number) ?? 0,
      attempt: 6,
    });
    view.rerender(shell());
    await settle();
    expect(shown(TITLE)).toBeNull();
  });

  it("takes the toast down when another computer comes to the front", async () => {
    const view = render(shell());
    connection({ downSince: Date.now() - RECONNECT_TOAST_AFTER_MS - 1_000 });
    view.rerender(shell());
    await settle();
    expect(shown(TITLE)).not.toBeNull();

    // The new computer's link is down too, but still inside its own wait.
    act(() => {
      for (const listener of mock.clientListeners) listener();
    });
    connection({ downSince: Date.now() - 2_000 });
    view.rerender(shell());
    await settle();
    expect(shown(TITLE)).toBeNull();
  });

  it("shows an outage that is already due under StrictMode", async () => {
    connection({ downSince: Date.now() - RECONNECT_TOAST_AFTER_MS - 1_000 });
    render(<StrictMode>{shell()}</StrictMode>);
    await settle();
    expect(shown(TITLE)).not.toBeNull();
  });

  it("leaves a client that stopped retrying to the bar, whose Retry stays on screen", async () => {
    const view = render(shell());
    connection({
      status: "offline",
      downSince: Date.now() - RECONNECT_TOAST_AFTER_MS - 1_000,
      error: clientProto("internal", "noAnswer"),
    });
    view.rerender(shell());
    await act(() => vi.advanceTimersByTimeAsync(RECONNECT_TOAST_AFTER_MS));
    expect(shown(TITLE)).toBeNull();
  });
});
