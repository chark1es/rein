// @vitest-environment jsdom
import { renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("@/lib/store/appStore", () => ({ navigate: vi.fn() }));

import {
  entryMachine,
  forgetBehind,
  parseRoute,
  pushRoute,
  replaceRoute,
  stampEntry,
} from "@/lib/router";
import { navigate } from "@/lib/store/appStore";
import { stubPhoneLayout } from "@/test/popups";
import { pushBackLayer, useBackHold } from "./backStack";
import { canGoBack, goBack, goUp, leavePage } from "./goBack";

const INBOX = parseRoute("/");
const open = (path: string) => pushRoute(parseRoute(path));
const shown = () => window.location.pathname;

/** The browser has moved, and anything else it was asked to do has happened. */
async function moved(): Promise<void> {
  await new Promise((resolve) => window.addEventListener("popstate", resolve, { once: true }));
  await new Promise((resolve) => setTimeout(resolve, 20));
}

beforeEach(() => {
  stubPhoneLayout(true);
  vi.mocked(navigate)
    .mockReset()
    .mockImplementation((route, options) =>
      options?.replace ? replaceRoute(route) : pushRoute(route),
    );
  // A page just opened: what lies behind this entry is not known to be rein's.
  window.history.replaceState(null, "", "/");
});

afterEach(() => {
  vi.useRealTimers();
  stubPhoneLayout(false);
});

describe("Back", () => {
  it("walks to the screen before, and is done at the first one", async () => {
    open("/settings");
    open("/settings/general");
    for (const path of ["/settings", "/"]) {
      expect(canGoBack()).toBe(true);
      expect(goBack()).toBe(true);
      await moved();
      expect(shown()).toBe(path);
    }
    expect(canGoBack()).toBe(false);
    expect(goBack()).toBe(false);
    expect(navigate).not.toHaveBeenCalled();
  });

  it("goes up from a screen a link opened, never to what was there before rein", () => {
    window.history.pushState(null, "", "/settings/general");
    const entries = window.history.length;
    expect(goBack()).toBe(true);
    expect(shown()).toBe("/settings");
    expect(goBack()).toBe(true);
    expect(shown()).toBe("/");
    expect(goBack()).toBe(false);
    expect(window.history.length).toBe(entries);
  });

  it("closes what is open first", () => {
    open("/t/thr_1");
    const close = vi.fn();
    const off = pushBackLayer(close);
    expect(canGoBack()).toBe(true);
    expect(close).not.toHaveBeenCalled();
    expect(goBack()).toBe(true);
    expect(close).toHaveBeenCalledTimes(1);
    expect(shown()).toBe("/t/thr_1");
    off();
  });

  it("counts two quick presses as one, so the second cannot leave the app", async () => {
    open("/t/thr_1");
    expect(goBack()).toBe(true);
    expect(goBack()).toBe(true);
    goUp(INBOX);
    await moved();
    expect(shown()).toBe("/");
    expect(navigate).not.toHaveBeenCalled();
  });

  it("keeps an entry's place when its address is rewritten", async () => {
    open("/usage");
    open("/t/tmp_1");
    replaceRoute(parseRoute("/t/thr_1"));
    expect(goBack()).toBe(true);
    await moved();
    expect(shown()).toBe("/usage");
  });

  it("has nowhere to go from an inbox that took a finished screen's place", () => {
    open("/add");
    navigate(INBOX, { replace: true });
    expect(canGoBack()).toBe(false);
    expect(goBack()).toBe(false);
  });

  it("passes over that inbox's twin on the way further back", async () => {
    open("/usage");
    open("/");
    open("/add");
    navigate(INBOX, { replace: true });
    expect(goBack()).toBe(true);
    await moved();
    expect(shown()).toBe("/usage");
  });

  it("passes over every twin in a row", async () => {
    open("/usage");
    open("/");
    // Two errands that each ended on the inbox they were opened from.
    const screen = (path: string) => ({ path, machine: null });
    const trail = ["/", "/usage", "/"].map(screen);
    window.history.pushState({ rein: { machine: null, trail } }, "", "/");
    window.history.pushState({ rein: { machine: null, trail: [...trail, screen("/")] } }, "", "/");
    expect(goBack()).toBe(true);
    await moved();
    expect(shown()).toBe("/usage");
  });

  it("knows whose screen each entry shows, the first one too", async () => {
    window.history.replaceState(null, "", "/t/thr_a");
    // An alert opens a thread of another computer: the one left is noted first.
    stampEntry("desk");
    pushRoute(parseRoute("/t/thr_b"), "laptop");
    expect(entryMachine()).toBe("laptop");
    expect(goBack()).toBe(true);
    await moved();
    expect(shown()).toBe("/t/thr_a");
    expect(entryMachine()).toBe("desk");
    // Already known: a later front does not claim it.
    stampEntry("laptop");
    expect(entryMachine()).toBe("desk");
  });

  it("tells apart two computers' threads of one id", async () => {
    pushRoute(parseRoute("/t/t_1"), "desk");
    pushRoute(parseRoute("/t/t_1"), "laptop");
    expect(entryMachine()).toBe("laptop");
    pushRoute(parseRoute("/t/t_2"), "laptop");
    for (const machine of ["laptop", "desk"]) {
      expect(goBack()).toBe(true);
      await moved();
      expect(shown()).toBe("/t/t_1");
      expect(entryMachine()).toBe(machine);
    }
  });

  it("does not return to an errand that is done", () => {
    open("/add");
    open("/pairing");
    replaceRoute(INBOX);
    forgetBehind();
    expect(goBack()).toBe(false);
  });

  it("goes up when the browser no longer has the entry", () => {
    vi.useFakeTimers();
    vi.spyOn(window.history, "back").mockImplementation(() => undefined);
    open("/t/thr_1");
    expect(goBack()).toBe(true);
    expect(shown()).toBe("/t/thr_1");
    vi.advanceTimersByTime(1_000);
    expect(shown()).toBe("/");
    expect(goBack()).toBe(false);
  });

  it("stays on a screen that must be answered", () => {
    open("/t/thr_1");
    const hold = renderHook(() => useBackHold());
    expect(canGoBack()).toBe(false);
    expect(goBack()).toBe(false);
    expect(shown()).toBe("/t/thr_1");
    hold.unmount();
    expect(canGoBack()).toBe(true);
  });
});

describe("a back control on screen", () => {
  it("returns to the screen it names instead of adding another", async () => {
    open("/t/thr_1");
    goUp(INBOX);
    await moved();
    expect(shown()).toBe("/");
    expect(goBack()).toBe(false);
  });

  it("takes this screen's place when another one opened it", async () => {
    open("/usage");
    open("/t/thr_1");
    goUp(INBOX);
    expect(shown()).toBe("/");
    // The thread that was left is not what Back finds next.
    expect(goBack()).toBe(true);
    await moved();
    expect(shown()).toBe("/usage");
  });

  it("returns to wherever a screen without a fixed parent was opened from", async () => {
    open("/settings/hosts");
    open("/add");
    leavePage();
    await moved();
    expect(shown()).toBe("/settings/hosts");
  });
});
