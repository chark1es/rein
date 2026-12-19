import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { APP_AWAY_AFTER_MS, watchAppAway } from "./appAway";

function page(initial: "visible" | "hidden" = "visible") {
  const target = new EventTarget();
  const doc = Object.assign(target, { visibilityState: initial as DocumentVisibilityState });
  const show = (state: "visible" | "hidden") => {
    doc.visibilityState = state;
    doc.dispatchEvent(new Event("visibilitychange"));
  };
  return { doc: doc as unknown as Document, show };
}

describe("the Android app put away (ADR-221)", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  it("counts as away only after the page stays hidden a while, and is back once shown", () => {
    const { doc, show } = page();
    const calls: boolean[] = [];
    const stop = watchAppAway({ document: doc, setAway: (away) => calls.push(away) });

    show("hidden");
    vi.advanceTimersByTime(APP_AWAY_AFTER_MS - 1);
    expect(calls).toEqual([]);
    vi.advanceTimersByTime(1);
    expect(calls).toEqual([true]);
    // Still hidden: nothing more.
    show("hidden");
    vi.advanceTimersByTime(APP_AWAY_AFTER_MS * 2);
    expect(calls).toEqual([true]);

    show("visible");
    expect(calls).toEqual([true, false]);
    stop();
  });

  it("never puts the app away for a short trip such as a photo picker", () => {
    const { doc, show } = page();
    const setAway = vi.fn();
    const stop = watchAppAway({ document: doc, setAway });
    show("hidden");
    vi.advanceTimersByTime(2_000);
    show("visible");
    vi.advanceTimersByTime(APP_AWAY_AFTER_MS * 2);
    expect(setAway).not.toHaveBeenCalled();
    stop();
  });

  it("is back on the shell's resume event too", () => {
    const { doc, show } = page();
    const win = new EventTarget() as unknown as Window;
    const calls: boolean[] = [];
    const stop = watchAppAway({ document: doc, window: win, setAway: (away) => calls.push(away) });
    show("hidden");
    vi.advanceTimersByTime(APP_AWAY_AFTER_MS);
    win.dispatchEvent(new Event("rein-app-resumed"));
    expect(calls).toEqual([true, false]);
    stop();
  });

  it("starts counting at once for a launch into the background, and stopping brings it back", () => {
    const { doc } = page("hidden");
    const calls: boolean[] = [];
    const stop = watchAppAway({ document: doc, setAway: (away) => calls.push(away) });
    vi.advanceTimersByTime(APP_AWAY_AFTER_MS);
    expect(calls).toEqual([true]);
    stop();
    expect(calls).toEqual([true, false]);
  });
});
