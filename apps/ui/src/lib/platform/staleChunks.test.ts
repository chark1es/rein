import { describe, expect, it, vi } from "vitest";

import { addBusyCheck } from "./otaSafeApply";
import { followImport, RELOAD_WINDOW_MS, recoverFromStaleChunks } from "./staleChunks";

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
function preloadError(payload?: Error): Event {
  return Object.assign(new Event("vite:preloadError", { cancelable: true }), { payload });
}

/** An import as Vite wraps it: it tells the window, then fails, unless that was handled. */
async function failingImport(win: ReturnType<typeof fakeWindow>, after = 0): Promise<undefined> {
  await new Promise((resolve) => setTimeout(resolve, after));
  const error = new Error("404");
  const event = preloadError(error);
  win.dispatchEvent(event);
  if (!event.defaultPrevented) throw error;
  return undefined;
}
/** What a screen's loader does with one of its imports. */
function follow(load: Promise<unknown>, wanted: () => boolean): Promise<unknown> {
  followImport(load, wanted);
  return load.catch(() => undefined);
}
const passed = () => new Promise((resolve) => setTimeout(resolve, 5));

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

  it("keeps a working page when a screen fetched ahead is missing, its texts too", async () => {
    const win = fakeWindow();
    let now = 1_000_000;
    const stop = recoverFromStaleChunks(win, () => now);
    for (let round = 0; round < 3; round += 1) {
      // The texts fail well after the code did.
      await Promise.all([
        follow(failingImport(win), () => false),
        follow(failingImport(win, 10), () => false),
      ]);
      await passed();
      now += RELOAD_WINDOW_MS;
    }
    expect(win.location.reload).not.toHaveBeenCalled();
    stop();
  });

  it("reloads for a screen somebody opened, beside such a load or on the same one", async () => {
    const win = fakeWindow();
    let now = 1_000_000;
    const stop = recoverFromStaleChunks(win, () => now);
    const idle = follow(failingImport(win), () => false);
    await failingImport(win).catch(() => undefined);
    await idle;
    await passed();
    expect(win.location.reload).toHaveBeenCalledTimes(1);

    now += RELOAD_WINDOW_MS;
    let wanted = false;
    const shared = follow(failingImport(win), () => wanted);
    wanted = true;
    await shared;
    await passed();
    expect(win.location.reload).toHaveBeenCalledTimes(2);

    // Texts two screens wait for, one of them opened.
    now += RELOAD_WINDOW_MS;
    const texts = failingImport(win);
    await Promise.all([follow(texts, () => false), follow(texts, () => true)]);
    await passed();
    expect(win.location.reload).toHaveBeenCalledTimes(3);
    stop();
  });

  it("never reloads over unfinished work, which would be lost", () => {
    const win = fakeWindow();
    const stop = recoverFromStaleChunks(win, () => 1_000_000);
    const release = addBusyCheck(() => true);
    const event = preloadError();
    win.dispatchEvent(event);
    release();
    expect(win.location.reload).not.toHaveBeenCalled();
    // The import fails as it would have, so its screen offers Retry.
    expect(event.defaultPrevented).toBe(false);
    win.dispatchEvent(preloadError());
    expect(win.location.reload).toHaveBeenCalledTimes(1);
    stop();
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
