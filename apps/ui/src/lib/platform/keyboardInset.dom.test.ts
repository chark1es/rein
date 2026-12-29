// @vitest-environment jsdom
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { isSoftwareKeyboardOpen } from "@/lib/softwareKeyboard";
import {
  bootKeyboardInset,
  KEYBOARD_CHANGE_EVENT,
  type KeyboardMetrics,
  type KeyboardState,
  keyboardState,
  revealDelta,
} from "./keyboardInset";

const CLOSED: KeyboardState = { inset: 0, open: false };

function metrics(over: Partial<KeyboardMetrics> = {}): KeyboardMetrics {
  return {
    editing: true,
    height: 800,
    restHeight: 800,
    viewport: { height: 800, scale: 1 },
    ...over,
  };
}

describe("keyboardState", () => {
  it("takes what the keyboard covers when only the visual viewport shrank", () => {
    expect(keyboardState(metrics({ viewport: { height: 463.6, scale: 1 } }), CLOSED)).toEqual({
      inset: 336,
      open: true,
    });
  });

  it("takes nothing off twice when the window itself shrank", () => {
    const shrunk = metrics({ height: 460, viewport: { height: 460, scale: 1 } });
    expect(keyboardState(shrunk, CLOSED)).toEqual({ inset: 0, open: true });
  });

  it("is closed while nothing is being typed in", () => {
    const covered = metrics({ editing: false, viewport: { height: 460, scale: 1 } });
    expect(keyboardState(covered, { inset: 340, open: true })).toEqual(CLOSED);
  });

  it("ignores a browser bar, and a hidden page's empty viewport", () => {
    expect(keyboardState(metrics({ viewport: { height: 770, scale: 1 } }), CLOSED)).toEqual(CLOSED);
    expect(keyboardState(metrics({ height: 744 }), CLOSED)).toEqual(CLOSED);
    expect(keyboardState(metrics({ viewport: { height: 0, scale: 1 } }), CLOSED)).toEqual(CLOSED);
  });

  it("makes room for a hardware keyboard's toolbar without calling it a keyboard", () => {
    expect(keyboardState(metrics({ viewport: { height: 731, scale: 1 } }), CLOSED)).toEqual({
      inset: 69,
      open: false,
    });
  });

  it("keeps the last answer through a pinch zoom", () => {
    const zoomed = metrics({ viewport: { height: 230, scale: 2 } });
    expect(keyboardState(zoomed, CLOSED)).toEqual(CLOSED);
    const open = { inset: 340, open: true };
    expect(keyboardState(zoomed, open)).toEqual(open);
  });
});

describe("revealDelta", () => {
  const area = { top: 100, bottom: 400 };

  it("leaves a field that shows where it is", () => {
    expect(revealDelta({ top: 200, bottom: 244 }, area)).toBe(0);
  });

  it("moves a hidden field just inside the nearer edge, with a margin", () => {
    expect(revealDelta({ top: 500, bottom: 544 }, area)).toBe(156);
    expect(revealDelta({ top: 60, bottom: 104 }, area)).toBe(-52);
  });

  it("never scrolls a tall field past its own top", () => {
    expect(revealDelta({ top: 150, bottom: 900 }, area)).toBe(38);
    expect(revealDelta({ top: 50, bottom: 900 }, area)).toBe(0);
  });
});

/** A phone's visual viewport the test can shrink, zoom and pan. */
class FakeViewport extends EventTarget {
  height = 800;
  scale = 1;
  pageTop = 0;
}

describe("bootKeyboardInset", () => {
  const root = document.documentElement;
  let viewport: FakeViewport;
  let input: HTMLInputElement;
  let stop: () => void = () => undefined;

  function boot(coarse = true): void {
    vi.stubGlobal("matchMedia", (query: string) => ({
      matches: coarse && query === "(pointer: coarse)",
    }));
    stop = bootKeyboardInset();
  }

  /** The module works in the next frame; this resolves after it. */
  function frame(): Promise<void> {
    return new Promise((resolve) => requestAnimationFrame(() => resolve()));
  }

  async function viewportHeight(height: number): Promise<void> {
    viewport.height = height;
    viewport.dispatchEvent(new Event("resize"));
    await frame();
  }

  async function windowHeight(height: number): Promise<void> {
    vi.stubGlobal("innerHeight", height);
    viewport.height = height;
    window.dispatchEvent(new Event("resize"));
    await frame();
  }

  const inset = () => root.style.getPropertyValue("--rein-keyboard");
  const open = () => root.getAttribute("data-keyboard");

  beforeEach(() => {
    viewport = new FakeViewport();
    vi.stubGlobal("visualViewport", viewport);
    vi.stubGlobal("innerHeight", 800);
    vi.stubGlobal("innerWidth", 390);
    vi.stubGlobal("scrollTo", vi.fn());
    input = document.createElement("input");
    document.body.append(input);
  });

  afterEach(() => {
    stop();
    stop = () => undefined;
    document.body.replaceChildren();
    vi.unstubAllGlobals();
  });

  function withDock() {
    const dock = document.createElement("div");
    dock.className = "q-dock";
    dock.append(input);
    document.body.append(dock);
    const cancel = vi.fn();
    const animate = vi.fn().mockReturnValue({ cancel });
    dock.animate = animate;
    input.focus();
    return { animate, cancel };
  }

  function willChange(height: number, durationMs = 250) {
    const detail = { height, durationMs, curve: 2 };
    window.dispatchEvent(new CustomEvent("rein-keyboard-will-change", { detail }));
    return frame();
  }

  it("lays out the dock once and slides it from its old place on show and hide", async () => {
    boot();
    const { animate, cancel } = withDock();
    await willChange(340);
    expect(inset()).toBe("340px");
    expect(animate).toHaveBeenCalledWith(
      [{ transform: "translateY(340px)" }, { transform: "translateY(0)" }],
      { duration: 200, easing: "ease-out" },
    );
    await viewportHeight(620);
    await viewportHeight(460);
    expect(animate).toHaveBeenCalledTimes(1);
    await willChange(0);
    expect(inset()).toBe("");
    expect(cancel).toHaveBeenCalledTimes(1);
    expect(animate.mock.calls[1]?.[0][0].transform).toBe("translateY(-340px)");
  });

  it("stops moving a dock that left the screen", async () => {
    boot();
    const { cancel } = withDock();
    await willChange(340);
    input.parentElement?.remove();
    await viewportHeight(800);
    expect(inset()).toBe("");
    expect(cancel).toHaveBeenCalledTimes(1);
  });

  it("returns to the measured viewport if the change never comes", async () => {
    vi.useFakeTimers();
    try {
      boot();
      withDock();
      const shown = willChange(340, 100);
      vi.advanceTimersToNextFrame();
      await shown;
      expect(inset()).toBe("340px");
      vi.advanceTimersByTime(180);
      expect(inset()).toBe("");
    } finally {
      vi.useRealTimers();
    }
  });

  it("falls back for a toolbar, zero duration, reduced motion and interactive dismissal", async () => {
    boot();
    const { animate } = withDock();
    await willChange(60);
    await willChange(340, 0);
    expect(inset()).toBe("");
    vi.stubGlobal("matchMedia", () => ({ matches: true }));
    await willChange(340);
    expect(inset()).toBe("");
    await viewportHeight(460);
    expect(inset()).toBe("340px");
    vi.stubGlobal("matchMedia", () => ({ matches: false }));
    document.dispatchEvent(new Event("touchstart"));
    await willChange(0);
    expect(inset()).toBe("340px");
    expect(animate).not.toHaveBeenCalled();
  });

  it("does nothing on a desktop", async () => {
    boot(false);
    input.focus();
    await viewportHeight(460);
    expect(inset()).toBe("");
    expect(open()).toBeNull();
  });

  it("makes room while the keyboard is up, and says so once per change", async () => {
    boot();
    const changed = vi.fn();
    window.addEventListener(KEYBOARD_CHANGE_EVENT, changed);
    input.focus();
    await viewportHeight(460);
    expect(inset()).toBe("340px");
    expect(open()).toBe("open");
    await viewportHeight(460);
    expect(changed).toHaveBeenCalledTimes(1);

    input.blur();
    await frame();
    expect(inset()).toBe("");
    expect(open()).toBeNull();
    expect(changed).toHaveBeenCalledTimes(2);
    window.removeEventListener(KEYBOARD_CHANGE_EVENT, changed);
  });

  it("keeps the room as the focus moves from one field to another", async () => {
    boot();
    const next = document.createElement("textarea");
    document.body.append(next);
    input.focus();
    await viewportHeight(460);
    const changed = vi.fn();
    window.addEventListener(KEYBOARD_CHANGE_EVENT, changed);
    next.focus();
    await frame();
    expect(inset()).toBe("340px");
    expect(changed).not.toHaveBeenCalled();
    window.removeEventListener(KEYBOARD_CHANGE_EVENT, changed);
  });

  it("pads the bottom on Android without animating the entire WebView and its header", () => {
    const activity = readFileSync(
      resolve(
        __dirname,
        "../../../../mobile/native/android/app/src/main/java/dev/spwnd/rein/MainActivity.kt",
      ),
      "utf8",
    );
    expect(activity).toContain("view.setPadding(0, 0, 0, keyboard)");
    expect(activity).not.toContain("setWindowInsetsAnimationCallback(content,");
    expect(activity).not.toContain("content.translationY");
  });

  it("knows the keyboard is up when the Android app shrank the window", async () => {
    boot();
    input.focus();
    await windowHeight(460);
    expect(inset()).toBe("");
    expect(open()).toBe("open");
    // Enter on that keyboard still adds a line (ADR-180).
    expect(isSoftwareKeyboardOpen()).toBe(true);

    await windowHeight(800);
    expect(open()).toBeNull();
    expect(isSoftwareKeyboardOpen()).toBe(false);
  });

  it("still knows it after the phone is turned, until the window grows again", async () => {
    boot();
    input.focus();
    await windowHeight(460);
    vi.stubGlobal("innerWidth", 800);
    await windowHeight(180);
    expect(open()).toBe("open");
    // The keyboard's suggestion bar folds away; the keyboard stays.
    await windowHeight(210);
    expect(open()).toBe("open");
    await windowHeight(390);
    expect(open()).toBeNull();
  });

  it("says when little is left over the keyboard, and only then", async () => {
    const tight = () => root.hasAttribute("data-keyboard-tight");
    boot();
    input.focus();
    await viewportHeight(460);
    expect(tight()).toBe(false);
    // A phone's layout stacks more over the box than a wider one.
    await viewportHeight(360);
    expect(tight()).toBe(true);
    vi.stubGlobal("innerWidth", 1024);
    await viewportHeight(350);
    expect(tight()).toBe(false);
    await viewportHeight(200);
    expect(tight()).toBe(true);

    // A picker drawn inside what the page would hide keeps its search field.
    const sheet = document.createElement("div");
    sheet.setAttribute("role", "dialog");
    const search = document.createElement("input");
    sheet.append(search);
    document.body.append(sheet);
    search.focus();
    await frame();
    expect(tight()).toBe(false);
    expect(open()).toBe("open");
    search.blur();
    await viewportHeight(800);
    expect(tight()).toBe(false);
  });

  it("holds where the typing is until the next frame, past the tap that ends it", async () => {
    const header = document.createElement("header");
    header.append(input);
    document.body.append(header);
    boot();
    input.focus();
    await viewportHeight(460);
    expect(header.hasAttribute("data-typing")).toBe(true);
    // iOS blurs the field before the tapped button hears its click.
    input.blur();
    expect(header.hasAttribute("data-typing")).toBe(true);
    await frame();
    expect(header.hasAttribute("data-typing")).toBe(false);
    expect(input.hasAttribute("data-typing")).toBe(false);
  });

  it("knows when turning the phone closed the keyboard", async () => {
    boot();
    input.focus();
    await windowHeight(460);
    vi.stubGlobal("innerWidth", 800);
    await windowHeight(390);
    expect(open()).toBeNull();
  });

  it("does not take a window made shorter for a keyboard", async () => {
    boot();
    await windowHeight(400);
    input.focus();
    await frame();
    expect(open()).toBeNull();
  });

  it("undoes the page's pan once the layout made room, but not under a finger", async () => {
    boot();
    input.focus();
    document.dispatchEvent(new Event("touchstart"));
    viewport.pageTop = 120;
    await viewportHeight(460);
    expect(window.scrollTo).not.toHaveBeenCalled();

    document.dispatchEvent(Object.assign(new Event("touchend"), { touches: [] }));
    await frame();
    expect(window.scrollTo).toHaveBeenCalledTimes(1);
    expect(window.scrollTo).toHaveBeenCalledWith(0, 0);

    viewport.pageTop = 0;
    viewport.dispatchEvent(new Event("scroll"));
    await frame();
    expect(window.scrollTo).toHaveBeenCalledTimes(1);
  });

  it("scrolls the field into sight in its own scroller, once, not while typing", async () => {
    const scroller = document.createElement("div");
    scroller.style.overflowY = "auto";
    document.body.append(scroller);
    scroller.append(input);
    Object.defineProperty(scroller, "scrollHeight", { value: 2000 });
    Object.defineProperty(scroller, "clientHeight", { value: 700 });
    const box = (top: number, bottom: number) => () =>
      ({ top, bottom, height: bottom - top }) as DOMRect;
    scroller.getBoundingClientRect = box(100, 800);
    input.getBoundingClientRect = box(600, 644);

    boot();
    input.focus();
    await viewportHeight(460);
    // Its end and the margin (656) come up to the keyboard's edge (460).
    expect(scroller.scrollTop).toBe(196);

    viewport.dispatchEvent(new Event("scroll"));
    await frame();
    expect(scroller.scrollTop).toBe(196);
  });
});
