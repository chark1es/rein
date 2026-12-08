import { describe, expect, it, vi } from "vitest";

import { RELOAD_WINDOW_MS, recoverFromStaleChunks } from "./staleChunks";

/** A window with its own session storage and a reload that only counts. */
function fakeWindow(storage: Pick<Storage, "getItem" | "setItem"> = memoryStorage()) {
  const target = new EventTarget();
  return {
    addEventListener: target.addEventListener.bind(target),
    removeEventListener: target.removeEventListener.bind(target),
    dispatchEvent: target.dispatchEvent.bind(target),
    sessionStorage: storage as Storage,
    location: { reload: vi.fn() },
  };
}

function memoryStorage(): Pick<Storage, "getItem" | "setItem"> {
  const values = new Map<string, string>();
  return {
    getItem: (key) => values.get(key) ?? null,
    setItem: (key, value) => void values.set(key, value),
  };
}

/** Vite's event for a chunk that did not load; cancelling it means "handled". */
function preloadError(): Event {
  return new Event("vite:preloadError", { cancelable: true });
}

describe("recovering from code a deploy renamed (ADR-114)", () => {
  it("reloads once, then lets the screen offer Retry instead of reloading in a loop", () => {
    const win = fakeWindow();
    let now = 1_000_000;
    const stop = recoverFromStaleChunks(win, () => now);

    const first = preloadError();
    win.dispatchEvent(first);
    expect(win.location.reload).toHaveBeenCalledTimes(1);
    expect(first.defaultPrevented).toBe(true);

    // The reloaded page fails again at once: a real outage, not a stale name.
    now += 5_000;
    const second = preloadError();
    win.dispatchEvent(second);
    expect(win.location.reload).toHaveBeenCalledTimes(1);
    expect(second.defaultPrevented).toBe(false);

    // Much later, another deploy: one more reload.
    now += RELOAD_WINDOW_MS;
    win.dispatchEvent(preloadError());
    expect(win.location.reload).toHaveBeenCalledTimes(2);

    stop();
    now += RELOAD_WINDOW_MS;
    win.dispatchEvent(preloadError());
    expect(win.location.reload).toHaveBeenCalledTimes(2);
  });

  it("never reloads when it cannot remember having reloaded", () => {
    const win = fakeWindow({
      getItem: () => {
        throw new Error("storage refused");
      },
      setItem: () => undefined,
    });
    recoverFromStaleChunks(win, () => 1_000_000);
    const event = preloadError();
    win.dispatchEvent(event);
    expect(win.location.reload).not.toHaveBeenCalled();
    expect(event.defaultPrevented).toBe(false);
  });
});
