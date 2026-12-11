// @vitest-environment jsdom
import { readdirSync, readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";

import {
  addLightsRoom,
  bootWindowChrome,
  chromeKind,
  createSnapHover,
  inDragRegion,
  installSystemMenu,
  installWindowDrag,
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
    await bridge.startDrag(1_000_000.5);
    await bridge.snapLayouts();
    await bridge.systemMenu(61, 30);
    await bridge.titleDoubleClick();
    expect(await bridge.isMaximized()).toBe(true);
    expect(await bridge.isFullscreen()).toBe(false);
    const resized = vi.fn();
    const stop = await bridge.onResize(resized);
    expect(calls).toEqual([
      ["plugin:window|minimize", undefined],
      ["plugin:window|toggle_maximize", undefined],
      ["plugin:window|close", undefined],
      // Windows drags through the shell's own command (ADR-137).
      ["window_start_drag", undefined],
      ["window_start_drag", { pressedAt: 1_000_000.5 }],
      ["window_snap_layouts", undefined],
      ["window_system_menu", { x: 61, y: 30 }],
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

  it("drags with the window plugin's start_dragging on Linux", async () => {
    const { calls } = stubShell(LINUX_UA, "Linux x86_64");
    const bridge = windowBridge();
    if (!bridge) throw new Error("no bridge");
    await bridge.startDragging();
    expect(calls).toEqual([["plugin:window|start_dragging", undefined]]);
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
          <div popover="manual" id="popup"><p id="popup-text">A tooltip opened from the header</p></div>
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
    systemMenu: vi.fn(async (_x: number, _y: number) => undefined),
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

  it("leave a popup opened inside a header to its own press, even its empty parts", () => {
    const el = renderShell();
    expect(inDragRegion(el("popup"))).toBe(false);
    expect(inDragRegion(el("popup-text"))).toBe(false);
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

/** Every stylesheet in the app's source (`apps/ui/src`, any folder), as text. */
function stylesheets(): { file: string; css: string }[] {
  const dir = resolve(__dirname, "../..");
  return readdirSync(dir, { recursive: true })
    .map(String)
    .filter((file) => file.endsWith(".css"))
    .map((file) => ({ file, css: readFileSync(join(dir, file), "utf8") }));
}

describe("the stylesheets", () => {
  // ADR-137: WebView2 reads `app-region` by its own rules (it inherits and
  // starts as `no-drag`), which change with the installed runtime, and a
  // press it takes as caption never reaches the page. The drag regions are
  // DRAG_REGION_LIST, moved by script on every platform.
  it("never mark an app-region, so WebView2 never takes a press from the page", () => {
    const sheets = stylesheets();
    const files = sheets.map(({ file }) => file.replaceAll("\\", "/"));
    // DeepSeek round 1: every stylesheet the app ships, not only src/styles.
    expect(files).toContain("styles/quiet.css");
    expect(files).toContain("features/terminal/terminal.css");
    for (const { file, css } of sheets) {
      expect(css, file).not.toMatch(/app-region\s*:/);
    }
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

  /**
   * The page's own primary mousedown on macOS, stamped as WebKit stamps it:
   * `age` ms before now on the page's monotonic clock.
   */
  const macPress = (target: HTMLElement, age = 4, init: MouseEventInit = {}) => {
    const event = new MouseEvent("mousedown", {
      bubbles: true,
      cancelable: true,
      detail: 1,
      ...init,
    });
    Object.defineProperty(event, "timeStamp", { value: performance.now() - age });
    target.dispatchEvent(event);
    return event;
  };
  /** The page's clocks, frozen: `Date.now()` and `performance.now()`. */
  const freezeClocks = (now = 1_000_000, mono = 50_000) => {
    vi.spyOn(Date, "now").mockReturnValue(now);
    vi.spyOn(performance, "now").mockReturnValue(mono);
  };

  it("asks the shell once to drag, naming when the press went down (macOS)", () => {
    freezeClocks();
    const el = renderShell();
    const bridge = fakeBridge();
    const stop = installWindowDrag(bridge, "macos");
    const event = macPress(el("title"), 4);
    expect(event.defaultPrevented).toBe(true);
    expect(bridge.startDrag.mock.calls).toEqual([[1_000_000 - 4]]);
    // A banner's empty strip drags too.
    macPress(el("notice-row"), 0);
    expect(bridge.startDrag.mock.calls).toEqual([[999_996], [1_000_000]]);
    // No second request while the press moves: the shell retries itself.
    press(el("title"), { buttons: 1 }, "mousemove");
    expect(bridge.startDrag).toHaveBeenCalledTimes(2);
    expect(bridge.startDragging).not.toHaveBeenCalled();
    stop();
    macPress(el("title"));
    expect(bridge.startDrag).toHaveBeenCalledTimes(2);
  });

  it("never asks from a control, the pane, another button or a double-click (macOS)", () => {
    freezeClocks();
    const el = renderShell();
    const bridge = fakeBridge();
    const stop = installWindowDrag(bridge, "macos");
    for (const id of ["action", "glyph", "field", "tab", "notice-ok", "banner-more", "stream"]) {
      expect(macPress(el(id)).defaultPrevented, id).toBe(false);
    }
    macPress(el("head"), 4, { button: 2 });
    macPress(el("head"), 4, { detail: 2 });
    macPress(el("head"), 4, { detail: 3 });
    expect(bridge.startDrag).not.toHaveBeenCalled();
    stop();
  });

  /*
   * GPT rounds 2-3: the press is decided from the layout it landed on. The
   * request leaves during the mousedown's own dispatch (capture phase), so a
   * banner that goes away afterwards changes nothing, and nothing in the
   * page can answer for a press later.
   */
  it("decides at the press, before anything on the page can change under it (macOS)", () => {
    freezeClocks();
    const el = renderShell();
    const bridge = fakeBridge();
    const stop = installWindowDrag(bridge, "macos");
    // A handler on the button that removes the banner as it is pressed:
    // the press was already decided as a button press, so it never drags.
    el("banner-more").addEventListener("mousedown", (event) => {
      event.stopPropagation();
      el("banner").remove();
    });
    macPress(el("banner-more"));
    expect(bridge.startDrag).not.toHaveBeenCalled();
    // A handler that stops the press on its way cannot stop the request,
    // which left before it ran.
    el("title").addEventListener("mousedown", (event) => event.stopPropagation());
    macPress(el("title"));
    expect(bridge.startDrag).toHaveBeenCalledTimes(1);
    stop();
  });

  it("never names a press whose time makes no sense (macOS)", () => {
    freezeClocks();
    const el = renderShell();
    const bridge = fakeBridge();
    const stop = installWindowDrag(bridge, "macos");
    macPress(el("title"), -5);
    macPress(el("title"), 1001);
    macPress(el("title"), Number.NaN);
    expect(bridge.startDrag).not.toHaveBeenCalled();
    macPress(el("title"), 1000);
    expect(bridge.startDrag.mock.calls).toEqual([[999_000]]);
    stop();
  });

  it("never retries from the page on Linux either, where the plugin drags from the press itself", () => {
    const el = renderShell();
    const bridge = fakeBridge();
    const stop = installWindowDrag(bridge, "maximize");
    press(el("head"), { detail: 1 });
    press(el("head"), { buttons: 1 }, "mousemove");
    expect(bridge.startDragging).toHaveBeenCalledTimes(1);
    expect(bridge.startDrag).not.toHaveBeenCalled();
    stop();
  });

  it("covers the traffic lights' room with an empty drag region (macOS)", () => {
    const el = renderShell();
    const remove = addLightsRoom();
    const room = document.querySelector<HTMLElement>(".q-lights-room");
    if (!room) throw new Error("no room");
    expect(room.getAttribute("aria-hidden")).toBe("true");
    expect(room.children).toHaveLength(0);
    expect(inDragRegion(room)).toBe(true);
    // It sits outside the app's own tree, so nothing the app renders lands in it.
    expect(el("column").contains(room)).toBe(false);
    remove();
    expect(document.querySelector(".q-lights-room")).toBeNull();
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

describe("installSystemMenu", () => {
  const rightClick = (target: HTMLElement, init: MouseEventInit = {}) => {
    const event = new MouseEvent("contextmenu", {
      bubbles: true,
      cancelable: true,
      button: 2,
      ...init,
    });
    target.dispatchEvent(event);
    return event;
  };

  it("opens the window's system menu from a drag region's empty parts only (Windows)", () => {
    const el = renderShell();
    const bridge = fakeBridge();
    const stop = installSystemMenu(bridge);
    expect(rightClick(el("title")).defaultPrevented).toBe(true);
    expect(rightClick(el("notice-row")).defaultPrevented).toBe(true);
    expect(bridge.systemMenu).toHaveBeenCalledTimes(2);
    for (const id of ["action", "field", "tab", "popup-text", "banner-more", "stream", "pane"]) {
      expect(rightClick(el(id)).defaultPrevented, id).toBe(false);
    }
    expect(bridge.systemMenu).toHaveBeenCalledTimes(2);
    // A handler that already answered the right-click keeps it.
    el("titles").addEventListener("contextmenu", (event) => event.preventDefault());
    rightClick(el("title"));
    expect(bridge.systemMenu).toHaveBeenCalledTimes(2);
    stop();
    rightClick(el("head"));
    expect(bridge.systemMenu).toHaveBeenCalledTimes(2);
  });

  // GPT round 1: the menu opens where the right-click landed, in the
  // physical pixels the shell places it with, at any scale or zoom.
  it("opens the menu where the right-click landed, in physical pixels (Windows)", () => {
    const el = renderShell();
    const bridge = fakeBridge();
    const stop = installSystemMenu(bridge);
    vi.spyOn(window, "devicePixelRatio", "get").mockReturnValue(1.5);
    rightClick(el("title"), { clientX: 40, clientY: 20 });
    expect(bridge.systemMenu.mock.calls).toEqual([[60, 30]]);
    vi.spyOn(window, "devicePixelRatio", "get").mockReturnValue(1);
    rightClick(el("head"), { clientX: 300, clientY: 59 });
    expect(bridge.systemMenu.mock.calls.at(-1)).toEqual([300, 59]);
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
  /** Removes every document listener `listen` saw added. */
  const unlistenAll = (listen: { mock: { calls: unknown[][] } }) => {
    for (const [type, listener, options] of listen.mock.calls) {
      document.removeEventListener(
        type as string,
        listener as EventListener,
        options as boolean | undefined,
      );
    }
  };
  const fire = (target: HTMLElement, type: string, init: MouseEventInit = {}) => {
    const event = new MouseEvent(type, { bubbles: true, cancelable: true, ...init });
    target.dispatchEvent(event);
    return event;
  };
  const settleCalls = () => new Promise((resolve) => setTimeout(resolve, 0));

  it("drags through the shell on Windows: the system's caption move, not app-region", async () => {
    const { calls } = stubShell(WINDOWS_UA, "Win32");
    const listen = vi.spyOn(document, "addEventListener");
    bootWindowChrome();
    expect(document.documentElement.dataset.chrome).toBe("controls");
    expect(document.documentElement.dataset.drag).toBeUndefined();
    expect(document.querySelector(".q-lights-room")).toBeNull();
    const types = listen.mock.calls.map(([type]) => type);
    expect(types).toContain("mousedown");
    expect(types).toContain("contextmenu");
    expect(types).not.toContain("mouseup");

    const el = renderShell();
    const commands = () => calls.map(([command]) => command);
    // A press on an empty part of the header drags, once.
    expect(fire(el("title"), "mousedown", { detail: 1 }).defaultPrevented).toBe(true);
    await settleCalls();
    expect(commands()).toEqual(["window_start_drag"]);
    // A button, a field and the pane keep their presses.
    for (const id of ["action", "glyph", "field", "tab", "popup-text", "stream"]) {
      expect(fire(el(id), "mousedown", { detail: 1 }).defaultPrevented, id).toBe(false);
    }
    await settleCalls();
    expect(commands()).toEqual(["window_start_drag"]);
    // The second press of a double-click toggles maximize.
    fire(el("head"), "mousedown", { detail: 2 });
    await settleCalls();
    expect(commands()).toEqual(["window_start_drag", "plugin:window|toggle_maximize"]);
    // A right-click on the header opens the system menu, on a button the button's own.
    expect(
      fire(el("title"), "contextmenu", { button: 2, clientX: 40, clientY: 20 }).defaultPrevented,
    ).toBe(true);
    expect(fire(el("action"), "contextmenu", { button: 2 }).defaultPrevented).toBe(false);
    await settleCalls();
    expect(commands()).toEqual([
      "window_start_drag",
      "plugin:window|toggle_maximize",
      "window_system_menu",
    ]);
    expect(calls.at(-1)).toEqual(["window_system_menu", { x: 40, y: 20 }]);
    unlistenAll(listen);
  });

  it("drags through the shell on Linux", async () => {
    const { calls } = stubShell(LINUX_UA, "Linux x86_64");
    const listen = vi.spyOn(document, "addEventListener");
    bootWindowChrome();
    expect(document.documentElement.dataset.chrome).toBe("controls");
    expect(document.documentElement.dataset.drag).toBeUndefined();
    expect(document.querySelector(".q-lights-room")).toBeNull();
    expect(listen).toHaveBeenCalledWith("mousedown", expect.any(Function));
    // The system menu is Windows' own.
    expect(listen.mock.calls.map(([type]) => type)).not.toContain("contextmenu");
    const el = renderShell();
    fire(el("title"), "mousedown", { detail: 1 });
    await settleCalls();
    expect(calls.map(([command]) => command)).toEqual(["plugin:window|start_dragging"]);
    unlistenAll(listen);
  });

  it("marks the inset traffic lights on macOS, follows fullscreen and the double-click setting", async () => {
    const { calls } = stubShell(MAC_UA, "MacIntel");
    const listen = vi.spyOn(document, "addEventListener");
    bootWindowChrome();
    expect(document.documentElement.dataset.chrome).toBe("inset");
    expect(document.querySelectorAll(".q-lights-room")).toHaveLength(1);
    const types = listen.mock.calls.map(([type]) => type);
    expect(types).toContain("mousedown");
    expect(types).toContain("mouseup");
    expect(types).not.toContain("mousemove");
    unlistenAll(listen);
    await settleCalls();
    expect(calls.map(([command]) => command)).toContain("plugin:window|is_fullscreen");
  });

  it("leaves the page alone everywhere else", () => {
    const listen = vi.spyOn(document, "addEventListener");
    bootWindowChrome();
    expect(document.documentElement.dataset.chrome).toBeUndefined();
    expect(listen).not.toHaveBeenCalled();
  });
});
