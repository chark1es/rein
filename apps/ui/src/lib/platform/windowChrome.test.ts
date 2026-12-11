// @vitest-environment jsdom
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";

import {
  bootWindowChrome,
  chromeKind,
  createSnapHover,
  DRAG_REGION_LIST,
  type DragProbe,
  inDragRegion,
  installWindowDrag,
  NO_DRAG_LIST,
  PRESS_WAIT_MS,
  trackFullscreen,
  type WindowBridge,
  windowBridge,
} from "./windowChrome";

const WINDOWS_UA =
  "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0";
const MAC_UA =
  "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko)";
const LINUX_UA = "Mozilla/5.0 (X11; Ubuntu; Linux x86_64) AppleWebKit/605.1.15 (KHTML, like Gecko)";
const ANDROID_UA =
  "Mozilla/5.0 (Linux; Android 15; Pixel 9) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36";

type Call = [string, Record<string, unknown> | undefined];

/** The Tauri IPC as the desktop shell injects it; records every call. */
function stubShell(userAgent: string = WINDOWS_UA, platform: string = "Win32") {
  const calls: Call[] = [];
  const listeners = new Map<number, (message: { payload: unknown }) => void>();
  let next = 1;
  vi.stubGlobal("__TAURI_INTERNALS__", {
    transformCallback(callback: (message: { payload: unknown }) => void) {
      const id = next++;
      listeners.set(id, callback);
      return id;
    },
    async invoke(command: string, args?: Record<string, unknown>) {
      calls.push([command, args]);
      if (command === "plugin:event|listen") return 99;
      if (command === "plugin:window|is_maximized") return true;
      if (command === "plugin:window|is_fullscreen") return false;
      return null;
    },
  });
  vi.spyOn(navigator, "userAgent", "get").mockReturnValue(userAgent);
  vi.spyOn(navigator, "platform", "get").mockReturnValue(platform as Navigator["platform"]);
  return { calls, listeners };
}

afterEach(() => {
  delete window.__reinWindowDragProbe;
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  delete document.documentElement.dataset.chrome;
  delete document.documentElement.dataset.fullscreen;
  delete document.documentElement.dataset.drag;
  vi.useRealTimers();
  document.body.innerHTML = "";
});

describe("chromeKind", () => {
  const desktop = { shell: "desktop" as const };

  it("draws the window's buttons on Windows and Linux", () => {
    expect(chromeKind({ ...desktop, platform: "Win32", userAgent: WINDOWS_UA })).toBe("controls");
    // Only the user agent says so.
    expect(chromeKind({ ...desktop, platform: "", userAgent: WINDOWS_UA })).toBe("controls");
    expect(chromeKind({ ...desktop, platform: "Linux x86_64", userAgent: LINUX_UA })).toBe(
      "controls",
    );
    expect(chromeKind({ ...desktop, platform: "", userAgent: LINUX_UA })).toBe("controls");
  });

  it("insets the native traffic lights on macOS", () => {
    expect(chromeKind({ ...desktop, platform: "MacIntel", userAgent: MAC_UA })).toBe("inset");
    expect(chromeKind({ ...desktop, platform: "", userAgent: MAC_UA })).toBe("inset");
  });

  it("is off in the browser and on the phone", () => {
    expect(chromeKind({ shell: "web", platform: "Win32", userAgent: WINDOWS_UA })).toBeNull();
    expect(chromeKind({ shell: "web", platform: "MacIntel", userAgent: MAC_UA })).toBeNull();
    expect(chromeKind({ shell: "mobile", platform: "Win32", userAgent: WINDOWS_UA })).toBeNull();
  });

  it("is off in the Android app, whose user agent names Linux", () => {
    expect(chromeKind()).toBeNull();
    stubShell(ANDROID_UA, "Linux armv8l");
    expect(chromeKind()).toBeNull();
  });

  it("reads the page it runs in", () => {
    expect(chromeKind()).toBeNull();
    stubShell();
    expect(chromeKind()).toBe("controls");
    stubShell(MAC_UA, "MacIntel");
    expect(chromeKind()).toBe("inset");
    stubShell(LINUX_UA, "Linux x86_64");
    expect(chromeKind()).toBe("controls");
  });
});

describe("windowBridge", () => {
  it("is null outside the desktop shell", () => {
    expect(windowBridge()).toBeNull();
  });

  it("calls the window plugin's commands on the window that sent them", async () => {
    const { calls, listeners } = stubShell();
    const bridge = windowBridge();
    if (!bridge) throw new Error("no bridge");
    await bridge.minimize();
    await bridge.toggleMaximize();
    await bridge.close();
    await bridge.startDragging();
    await bridge.startDrag(7);
    await bridge.snapLayouts();
    await bridge.titleDoubleClick();
    expect(await bridge.isMaximized()).toBe(true);
    expect(await bridge.isFullscreen()).toBe(false);
    const resized = vi.fn();
    const stop = await bridge.onResize(resized);
    expect(calls).toEqual([
      ["plugin:window|minimize", undefined],
      ["plugin:window|toggle_maximize", undefined],
      ["plugin:window|close", undefined],
      ["plugin:window|start_dragging", undefined],
      ["window_start_drag", { press: 7 }],
      ["window_snap_layouts", undefined],
      ["window_title_double_click", undefined],
      ["plugin:window|is_maximized", undefined],
      ["plugin:window|is_fullscreen", undefined],
      ["plugin:event|listen", { event: "tauri://resize", target: { kind: "Any" }, handler: 1 }],
    ]);
    listeners.get(1)?.({ payload: { width: 1440, height: 900 } });
    expect(resized).toHaveBeenCalledTimes(1);
    stop();
    expect(calls.at(-1)).toEqual([
      "plugin:event|unlisten",
      { event: "tauri://resize", eventId: 99 },
    ]);
  });
});

/** A thread header and the pane under it, as the app renders them. */
function renderShell() {
  document.body.innerHTML = `
    <div class="q-app">
      <div data-slot="resizable-panel" id="column">
        <section class="q-device-notice" id="notice">
          <div class="q-device-notice-row" id="notice-row">
            <span class="q-device-notice-text" id="notice-text">local signed in to your account.</span>
            <span class="q-device-notice-actions"><button type="button" id="notice-ok">It's me</button></span>
          </div>
        </section>
        <div class="q-banner q-conn" id="banner">
          <span class="grow" id="banner-text">Can't reach local</span>
          <button type="button" id="banner-more">Details</button>
          <section class="q-conn-details" data-no-drag id="banner-details"><p id="banner-step">Open rein</p></section>
        </div>
      </div>
      <div class="q-pane-strip" id="strip"></div>
      <main class="q-main" id="pane">
        <header class="q-th-head" id="head">
          <div class="q-th-titles" id="titles"><span id="title">Fix flaky auth test</span></div>
          <button type="button" id="action"><svg id="glyph"></svg></button>
          <input id="field" />
          <div role="tab" id="tab"><span id="tab-label">Changes</span></div>
          <span data-no-drag id="opt-out">kept</span>
        </header>
        <div class="q-stream" id="stream"><p id="text">A reply</p></div>
      </main>
    </div>`;
  const el = (id: string) => document.getElementById(id) as HTMLElement;
  return el;
}

function fakeBridge() {
  return {
    minimize: vi.fn(async () => undefined),
    toggleMaximize: vi.fn(async () => undefined),
    close: vi.fn(async () => undefined),
    isMaximized: vi.fn(async () => false),
    isFullscreen: vi.fn(async () => false),
    startDragging: vi.fn(async () => undefined),
    startDrag: vi.fn(async () => undefined),
    snapLayouts: vi.fn(async () => undefined),
    titleDoubleClick: vi.fn(async () => undefined),
    onResize: vi.fn(async () => () => undefined),
  } satisfies WindowBridge;
}

describe("drag regions", () => {
  it("are a header's empty parts and its plain text", () => {
    const el = renderShell();
    expect(inDragRegion(el("head"))).toBe(true);
    expect(inDragRegion(el("titles"))).toBe(true);
    expect(inDragRegion(el("title"))).toBe(true);
  });

  it("leave buttons, fields, tabs and opted-out parts to their own press", () => {
    const el = renderShell();
    for (const id of ["action", "glyph", "field", "tab", "tab-label", "opt-out"]) {
      expect(inDragRegion(el(id)), id).toBe(false);
    }
  });

  it("are not the pane's content or its blank space", () => {
    const el = renderShell();
    expect(inDragRegion(el("stream"))).toBe(false);
    expect(inDragRegion(el("text"))).toBe(false);
    expect(inDragRegion(el("pane"))).toBe(false);
  });

  it("include the strip over a headerless pane's top", () => {
    const el = renderShell();
    expect(inDragRegion(el("strip"))).toBe(true);
  });

  it("include a banner across the top of the main column, but not its buttons or details", () => {
    const el = renderShell();
    for (const id of ["notice-row", "notice-text", "banner", "banner-text"]) {
      expect(inDragRegion(el(id)), id).toBe(true);
    }
    for (const id of ["notice-ok", "banner-more", "banner-details", "banner-step", "column"]) {
      expect(inDragRegion(el(id)), id).toBe(false);
    }
  });
});

/** The selectors inside the `nth` `:is(...)` after `marker` in quiet.css. */
function cssList(marker: string, nth = 0): string[] {
  const css = readFileSync(resolve(__dirname, "../../styles/quiet.css"), "utf8");
  let at = css.indexOf(marker);
  expect(at, marker).toBeGreaterThan(-1);
  for (let i = 0; i <= nth; i++) at = css.indexOf(":is(", at + 1);
  const items: string[] = [];
  let depth = 0;
  let current = "";
  for (const char of css.slice(at + 4)) {
    if (char === "(") depth++;
    if (char === ")") {
      if (depth === 0) break;
      depth--;
    }
    if (char === "," && depth === 0) {
      items.push(current.trim());
      current = "";
    } else current += char;
  }
  items.push(current.trim());
  return normal(items.filter(Boolean));
}

const normal = (list: readonly string[]) =>
  list.map((selector) => selector.replace(/"/g, "'").replace(/=(\w+)\]/g, "='$1']"));

describe("Windows app-region rules in quiet.css", () => {
  it("mark exactly DRAG_REGION_LIST as drag, and reset the regions' children", () => {
    expect(cssList("/* drag-regions */", 0)).toEqual(normal(DRAG_REGION_LIST));
    expect(cssList("/* drag-regions */", 1)).toEqual(normal(DRAG_REGION_LIST));
  });

  it("mark exactly NO_DRAG_LIST as no-drag", () => {
    expect(cssList("/* no-drag */", 0)).toEqual(normal(NO_DRAG_LIST));
  });
});

describe("installWindowDrag", () => {
  const press = (target: HTMLElement, init: MouseEventInit = {}, type = "mousedown") => {
    const event = new MouseEvent(type, { bubbles: true, cancelable: true, ...init });
    target.dispatchEvent(event);
    return event;
  };

  it("starts a drag from a header's empty area", () => {
    const el = renderShell();
    const bridge = fakeBridge();
    const stop = installWindowDrag(bridge, "maximize");
    const event = press(el("title"), { detail: 1 });
    expect(bridge.startDragging).toHaveBeenCalledTimes(1);
    expect(event.defaultPrevented).toBe(true);
    stop();
  });

  it("drags from the strip over a headerless pane, and leaves the pane's blank space alone", () => {
    const el = renderShell();
    const bridge = fakeBridge();
    const stop = installWindowDrag(bridge, "maximize");
    expect(press(el("strip"), { detail: 1 }).defaultPrevented).toBe(true);
    expect(bridge.startDragging).toHaveBeenCalledTimes(1);
    const blank = press(el("pane"), { detail: 1 });
    expect(blank.defaultPrevented).toBe(false);
    press(el("pane"), { detail: 2 });
    expect(bridge.startDragging).toHaveBeenCalledTimes(1);
    expect(bridge.toggleMaximize).not.toHaveBeenCalled();
    stop();
  });

  it("ignores buttons and inputs inside the header", () => {
    const el = renderShell();
    const bridge = fakeBridge();
    const stop = installWindowDrag(bridge, "maximize");
    expect(press(el("glyph"), { detail: 1 }).defaultPrevented).toBe(false);
    press(el("field"), { detail: 1 });
    press(el("stream"), { detail: 1 });
    expect(bridge.startDragging).not.toHaveBeenCalled();
    stop();
  });

  it("ignores any button but the primary one", () => {
    const el = renderShell();
    const bridge = fakeBridge();
    const stop = installWindowDrag(bridge, "maximize");
    press(el("head"), { button: 2, detail: 1 });
    press(el("head"), { button: 1, detail: 1 });
    expect(bridge.startDragging).not.toHaveBeenCalled();
    stop();
  });

  it("toggles maximize on a double-click (Linux)", () => {
    const el = renderShell();
    const bridge = fakeBridge();
    const stop = installWindowDrag(bridge, "maximize");
    press(el("head"), { detail: 1 });
    press(el("head"), { detail: 2 });
    expect(bridge.startDragging).toHaveBeenCalledTimes(1);
    expect(bridge.toggleMaximize).toHaveBeenCalledTimes(1);
    expect(bridge.titleDoubleClick).not.toHaveBeenCalled();
    stop();
    press(el("head"), { detail: 1 });
    expect(bridge.startDragging).toHaveBeenCalledTimes(1);
  });

  /** The macOS shell's question about press `id` at (`x`, `y`) CSS px, as `answerProbe` takes it. */
  const ask = (id: number, x: number, y: number, more: Partial<DragProbe> = {}, scale = 1) => {
    const probe = window.__reinWindowDragProbe;
    if (!probe) throw new Error("no probe");
    probe({
      id,
      x: x * scale,
      y: y * scale,
      width: window.innerWidth * scale,
      height: window.innerHeight * scale,
      clicks: 1,
      drag: true,
      page: true,
      at: Date.now(),
      ...more,
    });
  };
  /** The page's own primary mousedown at (`x`, `y`). */
  const down = (target: HTMLElement, x: number, y: number, detail = 1) =>
    press(target, { detail, clientX: x, clientY: y });

  it("never asks to drag from the page's own mousedown on macOS, only when the shell asks about that press", () => {
    vi.useFakeTimers({ now: 1_000_000 });
    const el = renderShell();
    const bridge = fakeBridge();
    const at = vi.spyOn(document, "elementFromPoint");
    const stop = installWindowDrag(bridge, "macos");
    // The page's own mousedown still keeps text selection off, but asks nothing.
    expect(down(el("head"), 300, 20).defaultPrevented).toBe(true);
    expect(bridge.startDrag).not.toHaveBeenCalled();
    ask(41, 300, 20, { at: 1_000_000 });
    expect(bridge.startDrag.mock.calls).toEqual([[41]]);
    // The shell's points are scaled to CSS px (the page zoomed to 50%).
    down(el("notice-row"), 500, 30);
    ask(42, 500, 30, { at: 1_000_000 }, 0.5);
    expect(bridge.startDrag.mock.calls).toEqual([[41], [42]]);
    expect(bridge.startDragging).not.toHaveBeenCalled();
    // An active window's press is never read from the live layout.
    expect(at).not.toHaveBeenCalled();
    stop();
    expect(window.__reinWindowDragProbe).toBeUndefined();
  });

  it("answers a press on a control, the pane, a double-click or nonsense with no drag (macOS)", () => {
    vi.useFakeTimers({ now: 1_000_000 });
    const el = renderShell();
    const bridge = fakeBridge();
    const stop = installWindowDrag(bridge, "macos");
    for (const [id, target] of [
      el("notice-ok"),
      el("banner-more"),
      el("action"),
      el("stream"),
    ].entries()) {
      down(target, 150, 10);
      ask(id + 1, 150, 10);
    }
    // A press the shell says may not drag (fullscreen), or a second click.
    down(el("title"), 150, 10);
    ask(10, 150, 10, { drag: false });
    down(el("title"), 150, 10, 2);
    ask(11, 150, 10, { clicks: 2, drag: false });
    const probe = window.__reinWindowDragProbe;
    if (!probe) throw new Error("no probe");
    for (const nonsense of [
      null,
      7,
      { id: 12, x: 150, y: 10, width: 0, height: 1, clicks: 1, drag: true, page: true, at: 1 },
      { id: 2.5, x: 150, y: 10, width: 1, height: 1, clicks: 1, drag: true, page: true, at: 1 },
      {
        id: 12,
        x: Number.NaN,
        y: 10,
        width: 1,
        height: 1,
        clicks: 1,
        drag: true,
        page: true,
        at: 1,
      },
      { id: 12, x: 150, y: 10, width: 1, height: 1, clicks: 1, drag: "yes", page: true, at: 1 },
    ]) {
      down(el("title"), 150, 10);
      probe(nonsense);
    }
    expect(bridge.startDrag).not.toHaveBeenCalled();
    stop();
  });

  /*
   * GPT round 3: the shell's question is queued at the press and may run
   * after the page has changed under it. The answer is the page's own
   * mousedown for that press, decided as it was dispatched, never the
   * layout when the question runs.
   */
  it("keeps the decision of the press when the banner under it goes before the question arrives (macOS)", () => {
    vi.useFakeTimers({ now: 1_000_000 });
    const el = renderShell();
    const bridge = fakeBridge();
    const stop = installWindowDrag(bridge, "macos");
    const at = vi.spyOn(document, "elementFromPoint").mockReturnValue(el("title"));
    // The press lands on the notice's button, and the page sees it there.
    down(el("notice-ok"), 900, 30);
    // The notice goes (a device approval expired) and the header is under
    // the point by the time the shell's question runs.
    el("notice").remove();
    vi.advanceTimersByTime(40);
    ask(20, 900, 30, { at: 1_000_000 });
    press(el("head"), { buttons: 1, clientX: 960, clientY: 60 }, "mousemove");
    expect(bridge.startDrag).not.toHaveBeenCalled();
    expect(at).not.toHaveBeenCalled();
    // A later press on the header there drags, in one press.
    down(el("head"), 900, 30);
    ask(21, 900, 30, { at: Date.now() });
    expect(bridge.startDrag.mock.calls).toEqual([[21]]);
    stop();
  });

  it("waits for the page's own mousedown when the shell's question comes first (macOS)", () => {
    vi.useFakeTimers({ now: 1_000_000 });
    const el = renderShell();
    const bridge = fakeBridge();
    const stop = installWindowDrag(bridge, "macos");
    // The question first: nothing until the page sees the press.
    ask(30, 300, 20);
    expect(bridge.startDrag).not.toHaveBeenCalled();
    down(el("head"), 300, 20);
    expect(bridge.startDrag.mock.calls).toEqual([[30]]);
    // On a button: no drag, whatever happens to the button after.
    ask(31, 900, 30);
    down(el("notice-ok"), 900, 30);
    el("notice").remove();
    expect(bridge.startDrag.mock.calls).toEqual([[30]]);
    // The page never sees the press (it went to an iframe): the question
    // gives up, and the mousedown of the next press is that press's.
    ask(32, 300, 20);
    vi.advanceTimersByTime(PRESS_WAIT_MS);
    down(el("head"), 300, 20);
    expect(bridge.startDrag.mock.calls).toEqual([[30]]);
    ask(33, 300, 20, { at: 1_000_000 + PRESS_WAIT_MS });
    expect(bridge.startDrag.mock.calls).toEqual([[30], [33]]);
    // A mousedown elsewhere while a question waits is a later press's: the
    // waiting one stays undragged and the next question takes it.
    ask(34, 300, 20);
    down(el("head"), 600, 20);
    ask(35, 600, 20);
    expect(bridge.startDrag.mock.calls).toEqual([[30], [33], [35]]);
    stop();
  });

  /*
   * A mousedown kept because its own question gave up waiting is never
   * taken for a newer press on the same spot: it went down before it.
   */
  it("never answers a press with an older press's mousedown (macOS)", () => {
    vi.useFakeTimers({ now: 1_000_000 });
    const el = renderShell();
    const bridge = fakeBridge();
    const stop = installWindowDrag(bridge, "macos");
    ask(40, 300, 20, { at: 1_000_000 });
    vi.advanceTimersByTime(PRESS_WAIT_MS + 1);
    // Press 40's mousedown, very late, on the header...
    down(el("head"), 300, 20);
    // ...then press 41 on the same spot, now a banner's button (the page
    // has not dispatched it yet when the shell's question runs).
    vi.advanceTimersByTime(100);
    ask(41, 300, 20, { at: Date.now() });
    expect(bridge.startDrag).not.toHaveBeenCalled();
    down(el("banner-more"), 300, 20);
    expect(bridge.startDrag).not.toHaveBeenCalled();
    // A stale kept mousedown is dropped, however it got there.
    down(el("head"), 300, 20);
    vi.advanceTimersByTime(2000);
    ask(42, 300, 20, { at: 1_000_000 });
    expect(bridge.startDrag).not.toHaveBeenCalled();
    stop();
  });

  /*
   * An inactive window's first press never reaches the page: the page
   * reads its layout under the press when the question arrives, but only if
   * no element entered or left the page since the press went down.
   */
  it("answers an inactive window's first press from the layout only if nothing changed since (macOS)", async () => {
    vi.useFakeTimers({ now: 1_000_000 });
    const el = renderShell();
    const bridge = fakeBridge();
    const stop = installWindowDrag(bridge, "macos");
    const at = vi.spyOn(document, "elementFromPoint").mockReturnValue(el("title"));
    ask(50, 300, 20, { page: false, at: Date.now() - 5 });
    expect(at).toHaveBeenLastCalledWith(300, 20);
    expect(bridge.startDrag.mock.calls).toEqual([[50]]);
    // On a button: no drag.
    at.mockReturnValue(el("notice-ok"));
    ask(51, 900, 30, { page: false, at: Date.now() - 5 });
    expect(bridge.startDrag.mock.calls).toEqual([[50]]);
    // The notice went between the press and the question: no drag, though
    // the header is under the point now.
    const pressed = Date.now();
    vi.advanceTimersByTime(10);
    el("notice").remove();
    await Promise.resolve();
    at.mockReturnValue(el("title"));
    ask(52, 900, 30, { page: false, at: pressed });
    expect(bridge.startDrag.mock.calls).toEqual([[50]]);
    // A press the shell could not date, or may not drag: no drag.
    vi.advanceTimersByTime(100);
    ask(53, 300, 20, { page: false, at: null });
    ask(54, 300, 20, { page: false, drag: false, at: Date.now() });
    expect(bridge.startDrag.mock.calls).toEqual([[50]]);
    // Once the change is older than the press, the layout is the pressed one.
    ask(55, 300, 20, { page: false, at: Date.now() });
    expect(bridge.startDrag.mock.calls).toEqual([[50], [55]]);
    // If WebKit hands the page that press after all, it is not kept for
    // the next press's question.
    down(el("head"), 300, 20);
    ask(56, 300, 20, { at: Date.now() - 1 });
    expect(bridge.startDrag.mock.calls).toEqual([[50], [55]]);
    stop();
  });

  it("leaves no probe on Linux", () => {
    const stop = installWindowDrag(fakeBridge(), "maximize");
    expect(window.__reinWindowDragProbe).toBeUndefined();
    stop();
  });

  it("asks once more on the first move while the press is held, if the drag did not take (macOS)", () => {
    vi.useFakeTimers({ now: 1_000_000 });
    const el = renderShell();
    const bridge = fakeBridge();
    const stop = installWindowDrag(bridge, "macos");
    down(el("head"), 40, 20);
    ask(60, 40, 20);
    press(el("head"), { buttons: 1 }, "mousemove");
    expect(bridge.startDrag.mock.calls).toEqual([[60], [60]]);
    // Once per press.
    press(el("head"), { buttons: 1 }, "mousemove");
    expect(bridge.startDrag).toHaveBeenCalledTimes(2);
    press(el("head"), { detail: 1 }, "mouseup");

    // A move after the release, or with the button already up, asks nothing.
    down(el("head"), 40, 20);
    ask(61, 40, 20);
    press(el("head"), { detail: 1 }, "mouseup");
    press(el("head"), { buttons: 1 }, "mousemove");
    down(el("head"), 40, 20);
    ask(62, 40, 20);
    press(el("head"), { buttons: 0 }, "mousemove");
    press(el("head"), { buttons: 1 }, "mousemove");
    expect(bridge.startDrag.mock.calls).toEqual([[60], [60], [61], [62]]);

    // A press outside the drag regions arms nothing.
    down(el("stream"), 40, 400);
    ask(63, 40, 400);
    press(el("stream"), { buttons: 1 }, "mousemove");
    expect(bridge.startDrag).toHaveBeenCalledTimes(4);
    stop();
    press(el("head"), { buttons: 1 }, "mousemove");
    expect(bridge.startDrag).toHaveBeenCalledTimes(4);
  });

  /*
   * GPT round 2: two presses at adjacent pixels, or the same pixel, are told
   * apart by the shell's ids. Each request and its retry name only the press
   * the shell asked about, never a newer one; the shell drags only the press
   * holding that id (title_bar.rs tests the shell's side).
   */
  it("names only its own press in a request and its retry, however close the next press is (macOS)", () => {
    vi.useFakeTimers({ now: 1_000_000 });
    const el = renderShell();
    const bridge = fakeBridge();
    const stop = installWindowDrag(bridge, "macos");
    // A quick click on the header at x = 300...
    down(el("head"), 300, 20);
    ask(70, 300, 20);
    press(el("head"), { detail: 1, clientX: 300, clientY: 20 }, "mouseup");
    // ...then a held press on a button at x = 301: no request names it, and
    // the click's retry is gone with the click's release.
    down(el("notice-ok"), 301, 20);
    ask(71, 301, 20);
    press(el("notice-ok"), { buttons: 1, clientX: 320, clientY: 20 }, "mousemove");
    expect(bridge.startDrag.mock.calls).toEqual([[70]]);
    stop();
  });

  it("never retries on Linux, where the plugin drags from the press itself", () => {
    const el = renderShell();
    const bridge = fakeBridge();
    const stop = installWindowDrag(bridge, "maximize");
    press(el("head"), { detail: 1 });
    press(el("head"), { buttons: 1 }, "mousemove");
    expect(bridge.startDragging).toHaveBeenCalledTimes(1);
    expect(bridge.startDrag).not.toHaveBeenCalled();
    stop();
  });

  it("asks the shell on the second release of a still double-click (macOS)", () => {
    const el = renderShell();
    const bridge = fakeBridge();
    const stop = installWindowDrag(bridge, "macos");
    press(el("head"), { detail: 1, clientX: 40, clientY: 20 });
    press(el("head"), { detail: 1, clientX: 40, clientY: 20 }, "mouseup");
    press(el("head"), { detail: 2, clientX: 40, clientY: 20 });
    // Nothing yet: AppKit acts on the release.
    expect(bridge.titleDoubleClick).not.toHaveBeenCalled();
    expect(bridge.toggleMaximize).not.toHaveBeenCalled();
    press(el("head"), { detail: 2, clientX: 40, clientY: 20 }, "mouseup");
    expect(bridge.titleDoubleClick).toHaveBeenCalledTimes(1);
    expect(bridge.toggleMaximize).not.toHaveBeenCalled();
    stop();
  });

  it("drops a macOS double-click whose pointer moved before the release", () => {
    const el = renderShell();
    const bridge = fakeBridge();
    const stop = installWindowDrag(bridge, "macos");
    press(el("head"), { detail: 2, clientX: 40, clientY: 20 });
    press(el("head"), { detail: 2, clientX: 52, clientY: 20 }, "mouseup");
    expect(bridge.titleDoubleClick).not.toHaveBeenCalled();
    press(el("action"), { detail: 2, clientX: 40, clientY: 20 });
    press(el("action"), { detail: 2, clientX: 40, clientY: 20 }, "mouseup");
    expect(bridge.titleDoubleClick).not.toHaveBeenCalled();
    stop();
  });
});

describe("createSnapHover", () => {
  it("opens the snap menu after the pointer rests on maximize, once per hover", () => {
    vi.useFakeTimers();
    const open = vi.fn();
    const hover = createSnapHover(open, () => true, 500);
    hover.enter(0);
    vi.advanceTimersByTime(499);
    expect(open).not.toHaveBeenCalled();
    vi.advanceTimersByTime(1);
    expect(open).toHaveBeenCalledTimes(1);
    // Still on the button: no second menu.
    hover.enter(0);
    vi.advanceTimersByTime(1000);
    expect(open).toHaveBeenCalledTimes(1);
    // A new hover may open it again.
    hover.leave();
    hover.enter(0);
    vi.advanceTimersByTime(500);
    expect(open).toHaveBeenCalledTimes(2);
  });

  it("is cancelled by leaving, pressing or the window losing focus", () => {
    vi.useFakeTimers();
    const open = vi.fn();
    const hover = createSnapHover(open, () => true, 500);
    hover.enter(0);
    vi.advanceTimersByTime(300);
    hover.leave();
    vi.advanceTimersByTime(500);
    hover.enter(0);
    vi.advanceTimersByTime(300);
    hover.press();
    vi.advanceTimersByTime(500);
    hover.leave();
    hover.enter(0);
    vi.advanceTimersByTime(300);
    hover.blur();
    vi.advanceTimersByTime(500);
    expect(open).not.toHaveBeenCalled();
  });

  it("waits while a mouse button is down or the window is not focused", () => {
    vi.useFakeTimers();
    const open = vi.fn();
    let focused = false;
    const hover = createSnapHover(open, () => focused, 500);
    hover.enter(0);
    vi.advanceTimersByTime(600);
    focused = true;
    hover.enter(1);
    vi.advanceTimersByTime(600);
    expect(open).not.toHaveBeenCalled();
    hover.enter(0);
    vi.advanceTimersByTime(500);
    expect(open).toHaveBeenCalledTimes(1);
  });
});

describe("trackFullscreen", () => {
  it("marks <html> while the window is fullscreen, and unmarks it after", async () => {
    let fullscreen = false;
    let resized: () => void = () => undefined;
    const unlisten = vi.fn();
    const bridge = {
      ...fakeBridge(),
      isFullscreen: vi.fn(async () => fullscreen),
      onResize: vi.fn(async (listener: () => void) => {
        resized = listener;
        return unlisten;
      }),
    };
    const root = document.documentElement;
    const settle = () => new Promise((resolve) => setTimeout(resolve, 0));
    const stop = trackFullscreen(bridge, root);
    await settle();
    expect(root.dataset.fullscreen).toBeUndefined();

    fullscreen = true;
    resized();
    await settle();
    expect(root.dataset.fullscreen).toBe("");

    fullscreen = false;
    resized();
    await settle();
    expect(root.dataset.fullscreen).toBeUndefined();

    stop();
    await settle();
    expect(unlisten).toHaveBeenCalledTimes(1);
  });
});

describe("bootWindowChrome", () => {
  it("leaves dragging to Windows itself: app-region, no script listener", () => {
    stubShell(WINDOWS_UA, "Win32");
    const listen = vi.spyOn(document, "addEventListener");
    bootWindowChrome();
    expect(document.documentElement.dataset.chrome).toBe("controls");
    expect(document.documentElement.dataset.drag).toBe("native");
    expect(listen.mock.calls.map(([type]) => type)).not.toContain("mousedown");
    expect(listen.mock.calls.map(([type]) => type)).not.toContain("mouseup");
  });

  it("drags through the shell on Linux", () => {
    stubShell(LINUX_UA, "Linux x86_64");
    const listen = vi.spyOn(document, "addEventListener");
    bootWindowChrome();
    expect(document.documentElement.dataset.chrome).toBe("controls");
    expect(document.documentElement.dataset.drag).toBeUndefined();
    expect(listen).toHaveBeenCalledWith("mousedown", expect.any(Function));
    document.removeEventListener("mousedown", listen.mock.calls[0]?.[1] as EventListener);
  });

  it("marks the inset traffic lights on macOS, follows fullscreen and the double-click setting", async () => {
    const { calls } = stubShell(MAC_UA, "MacIntel");
    const listen = vi.spyOn(document, "addEventListener");
    bootWindowChrome();
    expect(document.documentElement.dataset.chrome).toBe("inset");
    const types = listen.mock.calls.map(([type]) => type);
    expect(types).toContain("mousedown");
    expect(types).toContain("mousemove");
    expect(types).toContain("mouseup");
    for (const [type, listener, options] of listen.mock.calls) {
      document.removeEventListener(type, listener as EventListener, options);
    }
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(calls.map(([command]) => command)).toContain("plugin:window|is_fullscreen");
  });

  it("leaves the page alone everywhere else", () => {
    const listen = vi.spyOn(document, "addEventListener");
    bootWindowChrome();
    expect(document.documentElement.dataset.chrome).toBeUndefined();
    expect(listen).not.toHaveBeenCalled();
  });
});
