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
    savedData: null as { savedAt: number; hostKey: string } | null,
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
import {
  DesktopReconnectToast,
  forgetReconnectToast,
  LOADING_TOAST_AFTER_MS,
  PhoneReconnectToast,
  RECONNECT_TOAST_AFTER_MS,
} from "./ReconnectToast";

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
  mock.state.savedData = null;
  mock.reconnectNow.mockReset();
  forgetReconnectToast();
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

  it("follows the cause within one outage: Retry now comes and goes with the network", async () => {
    const onLine = vi.spyOn(window.navigator, "onLine", "get").mockReturnValue(false);
    try {
      const downSince = Date.now() - RECONNECT_TOAST_AFTER_MS - 1_000;
      const view = render(shell());
      connection({ downSince });
      view.rerender(shell());
      await settle();
      expect(shown(TITLE)?.textContent).toContain("This device is offline · rein keeps trying");
      expect(shown(TITLE)?.querySelector("[data-action]")).toBeNull();

      // The same outage: the network is back, the computer still isn't. The
      // client gets a fresh try first, so the toast waits again.
      onLine.mockReturnValue(true);
      act(() => {
        window.dispatchEvent(new Event("online"));
      });
      connection({ downSince, attempt: 4 });
      view.rerender(shell());
      await settle();
      expect(shown(TITLE)).toBeNull();
      await act(() => vi.advanceTimersByTimeAsync(RECONNECT_TOAST_AFTER_MS));
      await settle();
      expect(shown(TITLE)?.textContent).not.toContain("This device is offline");
      expect(shown(TITLE)?.textContent).toContain("rein keeps trying");
      expect(shown(TITLE)?.querySelector("[data-action]")?.textContent).toBe("Retry now");

      // And the network goes again: Retry now goes with it.
      onLine.mockReturnValue(false);
      act(() => {
        window.dispatchEvent(new Event("offline"));
      });
      connection({ downSince, attempt: 5 });
      view.rerender(shell());
      await settle();
      expect(shown(TITLE)?.textContent).toContain("This device is offline");
      expect(shown(TITLE)?.querySelector("[data-action]")).toBeNull();
    } finally {
      onLine.mockRestore();
    }
  });

  it("waits again after the bar's Retry sets a stopped client going", async () => {
    const downSince = Date.now() - 3 * RECONNECT_TOAST_AFTER_MS;
    const view = render(shell());
    // Stopped retrying: the bar's, not the toast's.
    connection({ status: "offline", downSince, error: clientProto("internal", "noAnswer") });
    view.rerender(shell());
    await settle();
    expect(shown(TITLE)).toBeNull();

    // Retry now on the bar: connecting again, down since long ago.
    connection({ status: "connecting", attempt: 0, downSince });
    view.rerender(shell());
    await settle();
    expect(shown(TITLE)).toBeNull();
    await act(() => vi.advanceTimersByTimeAsync(RECONNECT_TOAST_AFTER_MS));
    await settle();
    expect(shown(TITLE)).not.toBeNull();
  });

  it("keeps a closed toast closed when the phone layout comes back", async () => {
    const downSince = Date.now() - RECONNECT_TOAST_AFTER_MS - 1_000;
    connection({ downSince });
    const first = render(shell());
    await settle();
    fireEvent.click(screen.getByRole("button", { name: "Dismiss" }));
    await settle();
    // Turned past the phone breakpoint and back.
    first.unmount();
    render(shell());
    await settle();
    expect(shown(TITLE)).toBeNull();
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

  it("updates its words in place when only they change", async () => {
    mock.state.localHostId = null;
    try {
      const view = render(shell());
      connection({ downSince: Date.now() - RECONNECT_TOAST_AFTER_MS - 1_000 });
      view.rerender(shell());
      await settle();
      const before = shown("Can't reconnect to your computer");
      expect(before).not.toBeNull();

      // The computer's name arrives: same outage, same action.
      mock.state.localHostId = "host_atlas";
      connection({ downSince: mock.state.connection.downSince as number, attempt: 3 });
      view.rerender(shell());
      await settle();
      expect(shown(TITLE)).toBe(before);
    } finally {
      mock.state.localHostId = "host_atlas";
    }
  });

  it("gives a resume from the background a fresh wait instead of flashing", async () => {
    const view = render(shell());
    connection({ downSince: Date.now() - 5 * 60_000 });
    // The phone comes back to the foreground before anything renders the old outage.
    act(() => {
      document.dispatchEvent(new Event("visibilitychange", { bubbles: true }));
    });
    view.rerender(shell());
    await settle();
    expect(shown(TITLE)).toBeNull();
    await act(() => vi.advanceTimersByTimeAsync(RECONNECT_TOAST_AFTER_MS));
    await settle();
    expect(shown(TITLE)).not.toBeNull();
  });

  it("stays closed through a resume in the same outage", async () => {
    const view = render(shell());
    const downSince = Date.now() - RECONNECT_TOAST_AFTER_MS - 1_000;
    connection({ downSince });
    view.rerender(shell());
    await settle();
    fireEvent.click(screen.getByRole("button", { name: "Dismiss" }));
    await settle();

    act(() => {
      document.dispatchEvent(new Event("visibilitychange", { bubbles: true }));
    });
    connection({ downSince, attempt: 9 });
    view.rerender(shell());
    await act(() => vi.advanceTimersByTimeAsync(RECONNECT_TOAST_AFTER_MS + 1_000));
    await settle();
    expect(shown(TITLE)).toBeNull();
  });

  it("gives another computer in front its own wait, even one down a while", async () => {
    const view = render(shell());
    act(() => {
      for (const listener of mock.clientListeners) listener();
    });
    connection({ downSince: Date.now() - 30_000 });
    view.rerender(shell());
    await settle();
    expect(shown(TITLE)).toBeNull();
    await act(() => vi.advanceTimersByTimeAsync(RECONNECT_TOAST_AFTER_MS));
    await settle();
    expect(shown(TITLE)).not.toBeNull();
  });

  it("treats a wait timer that fires far too late as the device waking up", async () => {
    const view = render(shell());
    connection({ downSince: Date.now() - 1_000 });
    view.rerender(shell());
    await settle();
    // The device sleeps for a minute: the wait's timer fires long after it was due.
    vi.setSystemTime(Date.now() + 60_000);
    await act(() => vi.advanceTimersByTimeAsync(RECONNECT_TOAST_AFTER_MS));
    await settle();
    expect(shown(TITLE)).toBeNull();
    await act(() => vi.advanceTimersByTimeAsync(RECONNECT_TOAST_AFTER_MS));
    await settle();
    expect(shown(TITLE)).not.toBeNull();
  });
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

  it("shows on the phone after a few seconds and gives way to the error", async () => {
    connection({ downSince: Date.now() });
    render(shell());
    await act(() => vi.advanceTimersByTimeAsync(LOADING_TOAST_AFTER_MS - 100));
    expect(shown(RECONNECTING)).toBeNull();
    await act(() => vi.advanceTimersByTimeAsync(200));
    await settle();
    expect(shown(RECONNECTING)).not.toBeNull();
    expect(shown(TITLE)).toBeNull();

    await act(() => vi.advanceTimersByTimeAsync(RECONNECT_TOAST_AFTER_MS));
    await settle();
    expect(shown(RECONNECTING)).toBeNull();
    expect(shown(TITLE)).not.toBeNull();
  });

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
    await act(() => vi.advanceTimersByTimeAsync(RECONNECT_TOAST_AFTER_MS));
    await settle();
    expect(shown(RECONNECTING)).toBeNull();
    expect(shown(TITLE)).toBeNull();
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

  it.each([
    ["desktop", desktop],
    ["phone", shell],
  ])("keeps the %s's toast up when the first dial fails", async (_name, ui) => {
    mock.state.savedData = { savedAt: Date.now(), hostKey: "host" };
    connection({ status: "connecting", attempt: 0, lastConnectedAt: null, downSince: null });
    const view = render(ui());
    await act(() => vi.advanceTimersByTimeAsync(LOADING_TOAST_AFTER_MS + 100));
    await settle();
    const before = shown("Connecting to atlas");
    expect(before).not.toBeNull();

    connection({ lastConnectedAt: null, downSince: Date.now() });
    view.rerender(ui());
    await settle();
    expect(shown("Connecting to atlas")).toBe(before);
    expect(shown(RECONNECTING)).toBeNull();
    // Past the hook's own delay, when the failure becomes a problem.
    await act(() => vi.advanceTimersByTimeAsync(1_500));
    expect(shown("Connecting to atlas")).toBe(before);
  });
});
