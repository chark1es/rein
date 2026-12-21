// @vitest-environment jsdom
import { readdirSync, readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";

import {
  addLightsRoom,
  addTouchDragStyle,
  bootWindowChrome,
  chromeKind,
  createSnapHover,
  inDragRegion,
  installSystemMenu,
  installWindowDrag,
  type NumberedPress,
  PRESS_REPORT_MS,
  type PressNumber,
  TOUCH_SLOP_PX,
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
  for (const style of document.querySelectorAll("style[data-touch-drag]")) style.remove();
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
    await bridge.dragPress({ page: 7, seq: 3, pressedAt: 1_000_000.5 });
    await bridge.reportPress({ page: 7, seq: 4 }, true);
    await bridge.touchDrag({ page: 7, seq: 5, pressedAt: 1_000_000.5 });
    await bridge.touchMove({ page: 7, seq: 5 }, 15, -9);
    await bridge.touchEnd({ page: 7, seq: 5 }, { x: 20, y: -9 });
    await bridge.touchEnd({ page: 7, seq: 6 }, null);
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
      // Windows drags through the shell's own command, naming its press (ADR-137).
      ["window_start_drag", { pressedAt: 1_000_000.5, page: 7, seq: 3 }],
      ["window_press", { page: 7, seq: 4, down: true }],
      // A finger is followed by the shell, offset by offset.
      ["window_start_drag", { pressedAt: 1_000_000.5, page: 7, seq: 5, touch: true }],
      ["window_touch_move", { page: 7, seq: 5, x: 15, y: -9 }],
      // Its end: a lift moves the window to its last offset, a cancel nothing.
      ["window_touch_move", { page: 7, seq: 5, x: 20, y: -9, end: "lift" }],
      ["window_touch_move", { page: 7, seq: 6, x: 0, y: 0, end: "cancel" }],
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
        <div class="q-banner q-conn" id="banner">
          <span class="grow" id="banner-text">Can't reach local</span>
          <button type="button" id="banner-more">Details</button>
          <section class="q-conn-details" data-no-drag id="banner-details"><p id="banner-step">Open rein</p></section>
        </div>
        <div class="q-notice-float">
          <section class="q-device-notice" id="notice">
            <div class="q-device-notice-row" id="notice-row">
              <span class="q-device-notice-text" id="notice-text">local signed in to your account.</span>
              <span class="q-device-notice-actions"><button type="button" id="notice-ok">It's me</button></span>
            </div>
          </section>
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
    dragPress: vi.fn(async (_press: NumberedPress) => undefined),
    touchDrag: vi.fn(async (_press: NumberedPress) => undefined),
    touchMove: vi.fn(async (_press: PressNumber, _x: number, _y: number) => undefined),
    touchEnd: vi.fn(
      async (_press: PressNumber, _last: { x: number; y: number } | null) => undefined,
    ),
    reportPress: vi.fn(async (_press: PressNumber, _down: boolean) => undefined),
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
    for (const id of ["banner", "banner-text"]) {
      expect(inDragRegion(el(id)), id).toBe(true);
    }
    for (const id of ["banner-more", "banner-details", "banner-step", "column"]) {
      expect(inDragRegion(el(id)), id).toBe(false);
    }
  });

  it("leave out the new-device notice, which floats over the pane", () => {
    const el = renderShell();
    for (const id of ["notice", "notice-row", "notice-text", "notice-ok"]) {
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
    const stop = installWindowDrag(bridge, "linux");
    const event = press(el("title"), { detail: 1 });
    expect(bridge.startDragging).toHaveBeenCalledTimes(1);
    expect(event.defaultPrevented).toBe(true);
    stop();
  });

  it("drags from the strip over a headerless pane, and leaves the pane's blank space alone", () => {
    const el = renderShell();
    const bridge = fakeBridge();
    const stop = installWindowDrag(bridge, "linux");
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
    const stop = installWindowDrag(bridge, "linux");
    expect(press(el("glyph"), { detail: 1 }).defaultPrevented).toBe(false);
    press(el("field"), { detail: 1 });
    press(el("stream"), { detail: 1 });
    expect(bridge.startDragging).not.toHaveBeenCalled();
    stop();
  });

  it("ignores any button but the primary one", () => {
    const el = renderShell();
    const bridge = fakeBridge();
    const stop = installWindowDrag(bridge, "linux");
    press(el("head"), { button: 2, detail: 1 });
    press(el("head"), { button: 1, detail: 1 });
    expect(bridge.startDragging).not.toHaveBeenCalled();
    stop();
  });

  it("toggles maximize on a double-click (Linux)", () => {
    const el = renderShell();
    const bridge = fakeBridge();
    const stop = installWindowDrag(bridge, "linux");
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
    macPress(el("banner"), 0);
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
    expect(bridge.startDrag).not.toHaveBeenCalled();
    stop();
  });

  // DeepSeek round 2: a triple-click's third press is a press like the
  // first, on every platform; only the second press is the double-click.
  it("drags from a triple-click's third press, on every platform", () => {
    freezeClocks();
    const el = renderShell();
    const linux = fakeBridge();
    let stop = installWindowDrag(linux, "linux");
    for (const detail of [1, 2, 3, 4]) press(el("head"), { detail });
    expect(linux.startDragging).toHaveBeenCalledTimes(3);
    expect(linux.toggleMaximize).toHaveBeenCalledTimes(1);
    stop();

    const windows = fakeBridge();
    stop = installWindowDrag(windows, "windows");
    for (const detail of [1, 2, 3]) winDown(el("head"), 49_996, { detail });
    expect(windows.dragPress.mock.calls.map(([named]) => named.seq)).toEqual([1, 3]);
    expect(windows.toggleMaximize).toHaveBeenCalledTimes(1);
    stop();

    const mac = fakeBridge();
    stop = installWindowDrag(mac, "macos");
    for (const detail of [1, 2, 3]) {
      macPress(el("head"), 4, { detail, clientX: 40, clientY: 20 });
      press(el("head"), { detail, clientX: 40, clientY: 20 }, "mouseup");
    }
    expect(mac.startDrag).toHaveBeenCalledTimes(2);
    expect(mac.titleDoubleClick).toHaveBeenCalledTimes(1);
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
    const stop = installWindowDrag(bridge, "linux");
    press(el("head"), { detail: 1 });
    press(el("head"), { buttons: 1 }, "mousemove");
    expect(bridge.startDragging).toHaveBeenCalledTimes(1);
    expect(bridge.startDrag).not.toHaveBeenCalled();
    stop();
  });

  /** `event`, stamped `at` on the page's monotonic clock. */
  const stamped = <E extends Event>(event: E, at: number): E => {
    Object.defineProperty(event, "timeStamp", { value: at });
    return event;
  };
  /** The mouse's pointer, as Chromium reports it. */
  const MOUSE = { pointerId: 1, pointerType: "mouse", isPrimary: true } as const;
  /** A primary press as Chromium dispatches it: pointerdown, then mousedown, both stamped `at`. */
  const winDown = (target: HTMLElement, at: number, init: MouseEventInit = {}) => {
    const pointer = { bubbles: true, cancelable: true, button: 0, ...init };
    target.dispatchEvent(stamped(new PointerEvent("pointerdown", { ...MOUSE, ...pointer }), at));
    const down = stamped(new MouseEvent("mousedown", { detail: 1, ...pointer }), at);
    target.dispatchEvent(down);
    return down;
  };
  const winUp = (target: HTMLElement, at: number, type = "pointerup") =>
    target.dispatchEvent(
      stamped(new PointerEvent(type, { ...MOUSE, bubbles: true, button: 0 }), at),
    );

  it("names the press it asks to drag from, and reports presses only after one (Windows)", () => {
    freezeClocks();
    const el = renderShell();
    const bridge = fakeBridge();
    const stop = installWindowDrag(bridge, "windows");
    // A press on a button, with no request before it: nothing goes to the shell.
    winDown(el("action"), 49_000);
    winUp(el("action"), 49_050);
    expect(bridge.reportPress).not.toHaveBeenCalled();
    // A press on the header's empty part asks to drag, naming press 2 and
    // when it went down (4 ms ago).
    expect(winDown(el("title"), 49_996).defaultPrevented).toBe(true);
    expect(bridge.dragPress).toHaveBeenCalledTimes(1);
    const [named] = bridge.dragPress.mock.calls[0] ?? [];
    expect(named).toEqual({ page: expect.any(Number), seq: 2, pressedAt: 999_996 });
    const page = named?.page;
    expect(Number.isInteger(page) && (page ?? -1) >= 0 && (page ?? 0) < 2 ** 32).toBe(true);
    // The request is the press's own report; its release goes to the shell.
    expect(bridge.reportPress).not.toHaveBeenCalled();
    winUp(el("title"), 50_010);
    expect(bridge.reportPress.mock.calls).toEqual([[{ page, seq: 2 }, false]]);
    expect(bridge.startDragging).not.toHaveBeenCalled();
    expect(bridge.startDrag).not.toHaveBeenCalled();
    stop();
    winDown(el("title"), 50_000);
    winUp(el("title"), 50_005);
    expect(bridge.dragPress).toHaveBeenCalledTimes(1);
    expect(bridge.reportPress).toHaveBeenCalledTimes(1);
  });

  /*
   * GPT and DeepSeek round 2: a quick click on the header is released and a
   * button pressed before the window's loop gets to the click's request. The
   * shell sees the button held, but the page has told it the click was
   * released and press 2 is newer, so the request for press 1 never drags
   * (the shell's `a_windows_request_never_drags_from_a_newer_press` runs this
   * same sequence through its decision).
   */
  it("tells the shell of a release and a newer press, so a late request never drags a control's press (Windows)", () => {
    freezeClocks();
    const el = renderShell();
    const bridge = fakeBridge();
    const stop = installWindowDrag(bridge, "windows");
    winDown(el("title"), 49_900);
    winUp(el("title"), 49_940);
    expect(winDown(el("action"), 49_980).defaultPrevented).toBe(false);
    const page = bridge.dragPress.mock.calls[0]?.[0].page;
    expect(bridge.dragPress.mock.calls).toEqual([[{ page, seq: 1, pressedAt: 999_900 }]]);
    expect(bridge.reportPress.mock.calls).toEqual([
      [{ page, seq: 1 }, false],
      [{ page, seq: 2 }, true],
    ]);
    // A cancelled press is released too.
    winUp(el("action"), 49_990, "pointercancel");
    expect(bridge.reportPress.mock.calls.at(-1)).toEqual([{ page, seq: 2 }, false]);
    stop();
  });

  it("reports presses by when they happened, not when the page got to them (Windows)", () => {
    freezeClocks();
    const el = renderShell();
    const bridge = fakeBridge();
    const stop = installWindowDrag(bridge, "windows");
    winDown(el("title"), 49_000);
    const page = bridge.dragPress.mock.calls[0]?.[0].page;
    // Dispatched now, a second after the request, but it happened within
    // the reporting window: it goes.
    winUp(el("title"), 49_000 + PRESS_REPORT_MS);
    // One that happened after the window: it costs nothing.
    winDown(el("stream"), 49_001 + PRESS_REPORT_MS);
    winUp(el("stream"), 49_002 + PRESS_REPORT_MS);
    expect(bridge.reportPress.mock.calls).toEqual([[{ page, seq: 1 }, false]]);
    stop();
  });

  it("never asks from a mousedown without its own primary pointer-down (Windows)", () => {
    freezeClocks();
    const el = renderShell();
    const bridge = fakeBridge();
    const stop = installWindowDrag(bridge, "windows");
    // The primary button pressed while another is held: Chromium sends no
    // pointerdown for it, so the page cannot number it.
    el("title").dispatchEvent(
      stamped(
        new MouseEvent("mousedown", { bubbles: true, cancelable: true, button: 0, detail: 1 }),
        49_996,
      ),
    );
    // A press whose time makes no sense.
    winDown(el("title"), 51_000);
    expect(bridge.dragPress).not.toHaveBeenCalled();
    // The secondary button's pointer-down is not a press of its own.
    el("title").dispatchEvent(
      stamped(new PointerEvent("pointerdown", { ...MOUSE, bubbles: true, button: 2 }), 49_997),
    );
    winDown(el("title"), 49_998);
    expect(bridge.dragPress.mock.calls.map(([press]) => press.seq)).toEqual([2]);
    stop();
  });

  /*
   * GPT round 3: a header mousedown must never take an earlier press's
   * number. Left on a control, hold right, let left go, left on the header
   * while right is still held: the header's mousedown has no pointer-down of
   * its own (Chromium sends chorded pointermoves), so it asks nothing.
   */
  it("never lets a header mousedown take an earlier press's number (Windows)", () => {
    freezeClocks();
    const el = renderShell();
    const bridge = fakeBridge();
    const stop = installWindowDrag(bridge, "windows");
    const move = (target: HTMLElement, button: number, buttons: number, at: number) =>
      target.dispatchEvent(
        stamped(new PointerEvent("pointermove", { ...MOUSE, bubbles: true, button, buttons }), at),
      );
    const mouse = (target: HTMLElement, button: number, at: number) =>
      target.dispatchEvent(
        stamped(
          new MouseEvent("mousedown", { bubbles: true, cancelable: true, button, detail: 1 }),
          at,
        ),
      );
    // Its compatibility mousedown reaches the control (no request).
    winDown(el("action"), 49_990);
    move(el("action"), 2, 3, 49_991); // right joins
    mouse(el("action"), 2, 49_991);
    move(el("action"), 0, 2, 49_992); // left lets go
    move(el("title"), 0, 3, 49_993); // left again, on the header
    mouse(el("title"), 0, 49_993);
    expect(bridge.dragPress).not.toHaveBeenCalled();

    // The same with the control cancelling its pointer-down, so its own
    // mousedown never fires: the chorded moves still end the pairing.
    el("tab").addEventListener("pointerdown", (event) => event.preventDefault());
    el("tab").dispatchEvent(
      stamped(
        new PointerEvent("pointerdown", { ...MOUSE, bubbles: true, cancelable: true, button: 0 }),
        49_994,
      ),
    );
    move(el("tab"), 2, 3, 49_995);
    move(el("tab"), 0, 2, 49_996);
    move(el("title"), 0, 3, 49_997);
    mouse(el("title"), 0, 49_997);
    expect(bridge.dragPress).not.toHaveBeenCalled();

    // A mousedown elsewhere from the one its pointer-down was at is not its pair.
    el("title").dispatchEvent(
      stamped(
        new PointerEvent("pointerdown", { ...MOUSE, bubbles: true, button: 0, clientX: 10 }),
        49_998,
      ),
    );
    el("title").dispatchEvent(
      stamped(
        new MouseEvent("mousedown", { bubbles: true, cancelable: true, button: 0, clientX: 40 }),
        49_998,
      ),
    );
    expect(bridge.dragPress).not.toHaveBeenCalled();
    // A real press on the header still drags, as press 6 (each chorded left
    // press above counts as a press of its own, it just never drags).
    winDown(el("title"), 49_999);
    expect(bridge.dragPress.mock.calls.map(([press]) => press.seq)).toEqual([6]);
    stop();
  });

  /** A finger's pointer event: the first finger is primary, pointer 2. */
  const finger = (
    target: HTMLElement,
    type: string,
    at: number,
    init: PointerEventInit = {},
  ): PointerEvent => {
    const event = stamped(
      new PointerEvent(type, {
        bubbles: true,
        cancelable: true,
        pointerId: 2,
        pointerType: "touch",
        isPrimary: true,
        button: type === "pointermove" ? -1 : 0,
        buttons: type === "pointerup" || type === "pointercancel" ? 0 : 1,
        ...init,
      }),
      at,
    );
    target.dispatchEvent(event);
    return event;
  };
  const settle = () => new Promise((resolve) => setTimeout(resolve, 0));

  /*
   * DeepSeek round 3: Chromium sends no mousedown while a finger drags, and
   * the system's caption move follows no finger, so the touch's pointer-down
   * asks once and the page sends the shell the finger's offset.
   */
  it("drags the window with a finger from pointer events alone (Windows)", async () => {
    freezeClocks();
    vi.stubGlobal("devicePixelRatio", 1.5);
    const el = renderShell();
    const bridge = fakeBridge();
    const stop = installWindowDrag(bridge, "windows");
    finger(el("title"), "pointerdown", 49_996, { screenX: 100, screenY: 50 });
    expect(bridge.touchDrag).toHaveBeenCalledTimes(1);
    const [named] = bridge.touchDrag.mock.calls[0] ?? [];
    expect(named).toEqual({ page: expect.any(Number), seq: 1, pressedAt: 999_996 });
    const press = { page: named?.page, seq: 1 };
    // Within the slop: the window stays put, so a tap never nudges it.
    finger(el("title"), "pointermove", 49_997, { screenX: 102, screenY: 51 });
    await settle();
    expect(bridge.touchMove).not.toHaveBeenCalled();
    // Past it: the offset from where the finger went down, in physical pixels.
    finger(el("title"), "pointermove", 49_998, { screenX: 110, screenY: 44 });
    await settle();
    expect(bridge.touchMove.mock.calls).toEqual([[press, 15, -9]]);
    // Back inside the slop still moves: the window follows the finger home.
    finger(el("title"), "pointermove", 49_999, { screenX: 101, screenY: 50 });
    await settle();
    expect(bridge.touchMove.mock.calls.at(-1)).toEqual([press, 1.5, 0]);
    // The lift ends it with its last offset, in one call; later moves send nothing.
    finger(el("title"), "pointerup", 50_000, { screenX: 102, screenY: 50 });
    finger(el("title"), "pointermove", 50_001, { screenX: 140, screenY: 50 });
    await settle();
    expect(bridge.touchMove).toHaveBeenCalledTimes(2);
    expect(bridge.touchEnd.mock.calls).toEqual([[press, { x: 3, y: 0 }]]);
    expect(bridge.reportPress).not.toHaveBeenCalled();
    // One request, none of them the mouse's.
    expect(bridge.touchDrag).toHaveBeenCalledTimes(1);
    expect(bridge.dragPress).not.toHaveBeenCalled();
    expect(bridge.startDragging).not.toHaveBeenCalled();
    stop();
  });

  it("sends one offset at a time, after the request, with only the newest waiting (Windows)", async () => {
    freezeClocks();
    const el = renderShell();
    const bridge = fakeBridge();
    const resolvers: (() => void)[] = [];
    const later = async () => {
      await new Promise<void>((resolve) => resolvers.push(resolve));
      return undefined;
    };
    bridge.touchDrag.mockImplementation(later);
    bridge.touchMove.mockImplementation(later);
    const stop = installWindowDrag(bridge, "windows");
    finger(el("title"), "pointerdown", 49_990, { screenX: 0, screenY: 0 });
    finger(el("title"), "pointermove", 49_991, { screenX: 10, screenY: 0 });
    finger(el("title"), "pointermove", 49_992, { screenX: 20, screenY: 0 });
    await settle();
    // The request is still on its way: no move yet.
    expect(bridge.touchMove).not.toHaveBeenCalled();
    resolvers.shift()?.();
    await settle();
    expect(bridge.touchMove.mock.calls.map(([, x]) => x)).toEqual([20]);
    finger(el("title"), "pointermove", 49_993, { screenX: 30, screenY: 0 });
    finger(el("title"), "pointermove", 49_994, { screenX: 40, screenY: 0 });
    await settle();
    expect(bridge.touchMove).toHaveBeenCalledTimes(1);
    resolvers.shift()?.();
    await settle();
    expect(bridge.touchMove.mock.calls.map(([, x]) => x)).toEqual([20, 40]);
    resolvers.shift()?.();
    stop();
  });

  /**
   * The Windows shell's finger drag as `title_bar::PagePresses` keeps it:
   * the newest report wins; a start needs its press newest and held and
   * remembers where the window is; a move needs that touch newest and held,
   * and moves the window in its own command; an end (a lift's last offset,
   * or a cancel's nothing) closes it. Every call waits until the test
   * lets it reach the shell, in any order, as separate IPC requests may. The
   * window starts at 0, 0.
   */
  const touchShell = (bridge: ReturnType<typeof fakeBridge>) => {
    let latest: { seq: number; up: boolean } | null = null;
    let touch: { seq: number; origin: [number, number] } | null = null;
    const window = { x: 0, y: 0 };
    const queue: { name: string; run: () => void; done: () => void }[] = [];
    const report = (seq: number, up: boolean) => {
      if (!latest || seq > latest.seq || (seq === latest.seq && up && !latest.up)) {
        latest = { seq, up };
      }
    };
    const held = (seq: number) => latest?.seq === seq && !latest.up;
    const hold = (name: string, run: () => void) =>
      new Promise<undefined>((resolve) => {
        queue.push({ name, run, done: () => resolve(undefined) });
      });
    bridge.touchDrag.mockImplementation((press) =>
      hold("start", () => {
        report(press.seq, false);
        if (held(press.seq)) touch = { seq: press.seq, origin: [window.x, window.y] };
      }),
    );
    const move = (seq: number, x: number, y: number) => {
      if (touch?.seq === seq && held(seq)) {
        [window.x, window.y] = [touch.origin[0] + x, touch.origin[1] + y];
      }
    };
    bridge.touchMove.mockImplementation((press, x, y) => hold("move", () => move(press.seq, x, y)));
    bridge.touchEnd.mockImplementation((press, last) =>
      hold("end", () => {
        if (last) move(press.seq, last.x, last.y);
        report(press.seq, true);
        if (touch?.seq === press.seq) touch = null;
      }),
    );
    bridge.reportPress.mockImplementation((press, down) =>
      hold("press", () => report(press.seq, !down)),
    );
    return {
      window,
      /** Lets the oldest waiting call named `name` reach the shell, if there is one. */
      async let(name: string) {
        const index = queue.findIndex((call) => call.name === name);
        const [call] = index < 0 ? [] : queue.splice(index, 1);
        call?.run();
        call?.done();
        await settle();
      },
      /** Lets every call through in order. */
      async flush() {
        for (let call = queue.shift(); call; call = queue.shift()) {
          call.run();
          call.done();
          await settle();
        }
      },
    };
  };

  // GPT round 4: the lift's own last offset still moves the window.
  it("keeps a finger's last offset when it lifts before the request is through, and drops it on a cancel (Windows)", async () => {
    freezeClocks();
    const el = renderShell();
    const bridge = fakeBridge();
    const shell = touchShell(bridge);
    const stop = installWindowDrag(bridge, "windows");
    finger(el("title"), "pointerdown", 49_990, { screenX: 0, screenY: 0 });
    finger(el("title"), "pointermove", 49_991, { screenX: 40, screenY: 0 });
    finger(el("title"), "pointerup", 49_992, { screenX: 40, screenY: 0 });
    await settle();
    // The request is still on its way; nothing else has gone.
    expect(bridge.touchMove).not.toHaveBeenCalled();
    expect(bridge.touchEnd).not.toHaveBeenCalled();
    await shell.let("start");
    // The lift goes once the request is through, carrying its last offset.
    await shell.let("end");
    expect(shell.window).toEqual({ x: 40, y: 0 });
    const press = { page: bridge.touchDrag.mock.calls[0]?.[0].page, seq: 1 };
    expect(bridge.touchEnd.mock.calls).toEqual([[press, { x: 40, y: 0 }]]);
    expect(bridge.touchMove).not.toHaveBeenCalled();

    // A cancel drops what was waiting and tells the shell at once.
    finger(el("title"), "pointerdown", 49_995, { screenX: 40, screenY: 0 });
    finger(el("title"), "pointermove", 49_996, { screenX: 90, screenY: 0 });
    finger(el("title"), "pointercancel", 49_997, { screenX: 90, screenY: 0 });
    expect(bridge.touchEnd.mock.calls.at(-1)).toEqual([{ ...press, seq: 2 }, null]);
    await shell.flush();
    expect(bridge.touchMove).not.toHaveBeenCalled();
    expect(shell.window).toEqual({ x: 40, y: 0 });
    stop();
  });

  /*
   * GPT and DeepSeek round 5: a lift and a cancel are two different ends,
   * each sent once. Neither waits for a move still on its way, and whichever
   * order the shell hears them in, nothing moves the window after the end.
   */
  it("ends a finger once, by its lift or a cancel, with a move still on its way (Windows)", async () => {
    freezeClocks();
    const el = renderShell();
    const bridge = fakeBridge();
    const shell = touchShell(bridge);
    const stop = installWindowDrag(bridge, "windows");
    // A lift while a move is out: the end goes at once with the last offset,
    // and the move that reaches the shell after it does nothing.
    finger(el("title"), "pointerdown", 49_990, { screenX: 0, screenY: 0 });
    await shell.let("start");
    finger(el("title"), "pointermove", 49_991, { screenX: 30, screenY: 0 });
    finger(el("title"), "pointerup", 49_992, { screenX: 40, screenY: 0 });
    await settle();
    expect(bridge.touchEnd).toHaveBeenCalledTimes(1);
    await shell.let("end");
    await shell.let("move");
    expect(shell.window).toEqual({ x: 40, y: 0 });

    // A cancel while a move is out: the cancel moves nothing, and the move
    // that reaches the shell after it does nothing either.
    finger(el("title"), "pointerdown", 49_995, { screenX: 0, screenY: 0 });
    await shell.let("start");
    finger(el("title"), "pointermove", 49_996, { screenX: 25, screenY: 0 });
    finger(el("title"), "pointercancel", 49_997, { screenX: 25, screenY: 0 });
    await shell.let("end");
    await shell.let("move");
    expect(shell.window).toEqual({ x: 40, y: 0 });

    // A tap that never leaves the slop ends without moving the window.
    finger(el("title"), "pointerdown", 49_998, { screenX: 0, screenY: 0 });
    finger(el("title"), "pointerup", 49_999, { screenX: 2, screenY: 1 });
    await shell.flush();
    expect(shell.window).toEqual({ x: 40, y: 0 });
    const ends = bridge.touchEnd.mock.calls.map(([{ seq }, last]) => [seq, last]);
    expect(ends).toEqual([
      [1, { x: 40, y: 0 }],
      [2, null],
      [3, null],
    ]);
    stop();
  });

  // GPT round 4: one gesture's calls coming back never act for the next.
  it("never lets one finger's late call send or drop the next finger's offset (Windows)", async () => {
    freezeClocks();
    const el = renderShell();
    const bridge = fakeBridge();
    const shell = touchShell(bridge);
    const stop = installWindowDrag(bridge, "windows");
    finger(el("title"), "pointerdown", 49_990, { screenX: 0, screenY: 0 });
    await shell.let("start");
    finger(el("title"), "pointermove", 49_991, { screenX: 20, screenY: 0 });
    finger(el("title"), "pointerup", 49_992, { screenX: 20, screenY: 0 });
    // The next finger goes down and moves while the first one's move is out.
    finger(el("title"), "pointerdown", 49_995, { screenX: 100, screenY: 0 });
    finger(el("title"), "pointermove", 49_996, { screenX: 130, screenY: 0 });
    await shell.let("move");
    expect(shell.window).toEqual({ x: 20, y: 0 });
    // Nothing of the second finger reaches the shell before its request.
    await shell.let("move");
    await shell.flush();
    finger(el("title"), "pointerup", 49_997, { screenX: 130, screenY: 0 });
    await shell.flush();
    expect(shell.window).toEqual({ x: 50, y: 0 });
    const seqs = bridge.touchMove.mock.calls.map(([{ seq }, x]) => [seq, x]);
    expect(seqs).toEqual([
      [1, 20],
      [2, 30],
    ]);
    stop();
  });

  // GPT round 4: a newer press ends a finger held past the reporting window.
  it("ends a held finger's drag when a newer press goes down, and tells the shell (Windows)", async () => {
    freezeClocks();
    const el = renderShell();
    const bridge = fakeBridge();
    const shell = touchShell(bridge);
    const stop = installWindowDrag(bridge, "windows");
    finger(el("title"), "pointerdown", 49_000, { screenX: 0, screenY: 0 });
    finger(el("title"), "pointermove", 49_001, { screenX: 30, screenY: 0 });
    await shell.flush();
    expect(shell.window).toEqual({ x: 30, y: 0 });
    // Over a second later, the mouse presses a header control: the shell
    // hears of that press, however late, and it ends the finger's drag.
    winDown(el("action"), 50_500);
    const page = bridge.touchDrag.mock.calls[0]?.[0].page;
    expect(bridge.reportPress.mock.calls).toEqual([[{ page, seq: 2 }, true]]);
    // The finger still on the glass can no longer move the window.
    finger(el("title"), "pointermove", 50_501, { screenX: 80, screenY: 0 });
    finger(el("title"), "pointerup", 50_502, { screenX: 80, screenY: 0 });
    await shell.flush();
    expect(shell.window).toEqual({ x: 30, y: 0 });
    expect(bridge.touchMove).toHaveBeenCalledTimes(1);
    expect(bridge.touchEnd).not.toHaveBeenCalled();
    // Only the press right after a finger goes whatever its age.
    winUp(el("action"), 50_600);
    winDown(el("action"), 50_700);
    expect(bridge.reportPress).toHaveBeenCalledTimes(1);
    stop();
  });

  /*
   * GPT round 6: a finger drags, the right mouse button is held, then the
   * left one is pressed on a header control. Chromium sends that left press
   * as a chorded pointermove, with no pointer-down: it still ends the
   * finger's drag, and its mousedown asks for no caption drag.
   */
  it("ends a finger's drag on a chorded left press, and asks no caption drag (Windows)", async () => {
    freezeClocks();
    const el = renderShell();
    const bridge = fakeBridge();
    const shell = touchShell(bridge);
    const stop = installWindowDrag(bridge, "windows");
    finger(el("title"), "pointerdown", 49_000, { screenX: 0, screenY: 0 });
    finger(el("title"), "pointermove", 49_001, { screenX: 30, screenY: 0 });
    await shell.flush();
    expect(shell.window).toEqual({ x: 30, y: 0 });
    // Right button down (not a primary press), then left joins it.
    el("action").dispatchEvent(
      stamped(
        new PointerEvent("pointerdown", { ...MOUSE, bubbles: true, button: 2, buttons: 2 }),
        50_500,
      ),
    );
    el("action").dispatchEvent(
      stamped(
        new PointerEvent("pointermove", { ...MOUSE, bubbles: true, button: 0, buttons: 3 }),
        50_501,
      ),
    );
    el("action").dispatchEvent(
      stamped(
        new MouseEvent("mousedown", { bubbles: true, cancelable: true, button: 0, detail: 1 }),
        50_501,
      ),
    );
    const page = bridge.touchDrag.mock.calls[0]?.[0].page;
    expect(bridge.reportPress.mock.calls).toEqual([[{ page, seq: 2 }, true]]);
    expect(bridge.dragPress).not.toHaveBeenCalled();
    // The finger still on the glass can no longer move the window.
    finger(el("title"), "pointermove", 50_502, { screenX: 80, screenY: 0 });
    finger(el("title"), "pointerup", 50_503, { screenX: 80, screenY: 0 });
    await shell.flush();
    expect(shell.window).toEqual({ x: 30, y: 0 });
    expect(bridge.touchMove).toHaveBeenCalledTimes(1);
    expect(bridge.touchEnd).not.toHaveBeenCalled();
    stop();
  });

  /*
   * GPT round 5: a finger drags for over a second and lifts with a move
   * still on its way, then a header control is pressed after the page's
   * reporting window. The shell hears of that press, and nothing of the
   * finger's lands after it, in whatever order the calls reach the shell.
   */
  it("lets nothing of a lifted finger land after a newer press, past the reporting window (Windows)", async () => {
    freezeClocks();
    const el = renderShell();
    const bridge = fakeBridge();
    const shell = touchShell(bridge);
    const stop = installWindowDrag(bridge, "windows");
    finger(el("title"), "pointerdown", 49_000, { screenX: 0, screenY: 0 });
    await shell.let("start");
    finger(el("title"), "pointermove", 49_200, { screenX: 30, screenY: 0 });
    finger(el("title"), "pointerup", 50_500, { screenX: 45, screenY: 0 });
    winDown(el("action"), 50_600);
    const page = bridge.touchDrag.mock.calls[0]?.[0].page;
    expect(bridge.reportPress.mock.calls).toEqual([[{ page, seq: 2 }, true]]);
    // The newer press reaches the shell first; the finger's lift and its
    // last move come after it and move nothing.
    await shell.let("press");
    await shell.let("end");
    await shell.let("move");
    expect(shell.window).toEqual({ x: 0, y: 0 });

    // Lifted while its request is still on its way, then the control: the
    // lift that was waiting for the request never goes.
    freezeClocks(1_000_000, 50_800);
    finger(el("title"), "pointerdown", 50_700, { screenX: 0, screenY: 0 });
    finger(el("title"), "pointermove", 50_710, { screenX: 30, screenY: 0 });
    finger(el("title"), "pointerup", 50_720, { screenX: 30, screenY: 0 });
    winDown(el("action"), 50_730);
    expect(bridge.touchDrag).toHaveBeenCalledTimes(2);
    expect(bridge.reportPress.mock.calls.at(-1)).toEqual([{ page, seq: 4 }, true]);
    await shell.flush();
    expect(bridge.touchEnd).toHaveBeenCalledTimes(1);
    expect(bridge.touchMove).toHaveBeenCalledTimes(1);
    expect(shell.window).toEqual({ x: 0, y: 0 });
    stop();
  });

  // DeepSeek round 4: each move counts at the scale it happened at.
  it("adds each move at the pixel ratio of its own monitor (Windows)", async () => {
    freezeClocks();
    vi.stubGlobal("devicePixelRatio", 1);
    const el = renderShell();
    const bridge = fakeBridge();
    const shell = touchShell(bridge);
    const stop = installWindowDrag(bridge, "windows");
    finger(el("title"), "pointerdown", 49_990, { screenX: 0, screenY: 0 });
    finger(el("title"), "pointermove", 49_991, { screenX: 100, screenY: 10 });
    await shell.flush();
    expect(shell.window).toEqual({ x: 100, y: 10 });
    // The window crosses onto a 150% monitor.
    vi.stubGlobal("devicePixelRatio", 1.5);
    finger(el("title"), "pointermove", 49_992, { screenX: 120, screenY: 10 });
    finger(el("title"), "pointerup", 49_993, { screenX: 120, screenY: 14 });
    await shell.flush();
    expect(shell.window).toEqual({ x: 130, y: 16 });
    stop();
  });

  it("tells of a finger's lift however long it was held (Windows)", () => {
    freezeClocks();
    const el = renderShell();
    const bridge = fakeBridge();
    const stop = installWindowDrag(bridge, "windows");
    finger(el("title"), "pointerdown", 49_000);
    const page = bridge.touchDrag.mock.calls[0]?.[0].page;
    // Lifted (cancelled, here) long after the reporting window.
    finger(el("title"), "pointercancel", 49_000 + 3 * PRESS_REPORT_MS);
    expect(bridge.touchEnd.mock.calls).toEqual([[{ page, seq: 1 }, null]]);
    stop();
  });

  it("never follows a finger on a control, a second finger or a cancelled pointer-down (Windows)", async () => {
    freezeClocks();
    const el = renderShell();
    const bridge = fakeBridge();
    const stop = installWindowDrag(bridge, "windows");
    for (const id of ["action", "glyph", "field", "tab", "notice-ok", "popup-text", "stream"]) {
      finger(el(id), "pointerdown", 49_990);
      finger(el(id), "pointerup", 49_991);
    }
    // A second finger on the header while the first is down elsewhere.
    finger(el("stream"), "pointerdown", 49_992);
    finger(el("title"), "pointerdown", 49_993, { pointerId: 3, isPrimary: false });
    finger(el("stream"), "pointerup", 49_994);
    // The header itself cancels this one.
    const cancel = (event: Event) => event.preventDefault();
    el("head").addEventListener("pointerdown", cancel);
    finger(el("title"), "pointerdown", 49_995);
    finger(el("title"), "pointerup", 49_996);
    el("head").removeEventListener("pointerdown", cancel);
    // A press too old to name.
    finger(el("title"), "pointerdown", 48_000);
    finger(el("title"), "pointermove", 48_001, { screenX: 50 });
    finger(el("title"), "pointerup", 48_002);
    await settle();
    expect(bridge.touchDrag).not.toHaveBeenCalled();
    expect(bridge.touchMove).not.toHaveBeenCalled();
    expect(bridge.dragPress).not.toHaveBeenCalled();
    stop();
  });

  it("leaves a tap's late mousedown alone, and toggles maximize on a double tap (Windows)", () => {
    freezeClocks();
    const el = renderShell();
    const bridge = fakeBridge();
    const stop = installWindowDrag(bridge, "windows");
    // Chromium's tap: pointerdown, pointerup, then the mouse events.
    for (const detail of [1, 2]) {
      finger(el("title"), "pointerdown", 49_990 + detail);
      finger(el("title"), "pointerup", 49_990 + detail);
      el("title").dispatchEvent(
        stamped(
          new MouseEvent("mousedown", { bubbles: true, cancelable: true, button: 0, detail }),
          49_990 + detail,
        ),
      );
    }
    expect(bridge.touchDrag).toHaveBeenCalledTimes(2);
    expect(bridge.dragPress).not.toHaveBeenCalled();
    expect(bridge.toggleMaximize).toHaveBeenCalledTimes(1);
    stop();
  });

  it("drags with a pen through its mousedown, once per press (Windows)", () => {
    freezeClocks();
    const el = renderShell();
    const bridge = fakeBridge();
    const stop = installWindowDrag(bridge, "windows");
    const pen = { bubbles: true, cancelable: true, button: 0, detail: 1 };
    el("title").dispatchEvent(
      stamped(
        new PointerEvent("pointerdown", {
          ...pen,
          pointerId: 4,
          pointerType: "pen",
          isPrimary: true,
        }),
        49_996,
      ),
    );
    el("title").dispatchEvent(stamped(new MouseEvent("mousedown", pen), 49_996));
    expect(bridge.dragPress.mock.calls.map(([press]) => press.seq)).toEqual([1]);
    expect(bridge.touchDrag).not.toHaveBeenCalled();
    stop();
  });

  it("keeps a finger on a drag region from panning the page (Windows)", () => {
    const el = renderShell();
    const remove = addTouchDragStyle();
    const style = document.querySelector("style[data-touch-drag]");
    expect(style?.textContent).toMatch(/touch-action: none/);
    expect(getComputedStyle(el("head")).touchAction).toBe("none");
    expect(getComputedStyle(el("strip")).touchAction).toBe("none");
    expect(getComputedStyle(el("pane")).touchAction).not.toBe("none");
    remove();
    expect(document.querySelector("style[data-touch-drag]")).toBeNull();
    expect(TOUCH_SLOP_PX).toBeGreaterThan(0);
  });

  // DeepSeek round 3: only the primary pointer is numbered and reported.
  it("numbers only the primary pointer: a second finger never bumps the count or ends the press (Windows)", () => {
    freezeClocks();
    const el = renderShell();
    const bridge = fakeBridge();
    const stop = installWindowDrag(bridge, "windows");
    winDown(el("title"), 49_990);
    const page = bridge.dragPress.mock.calls[0]?.[0].page;
    const finger = (type: string, pointerId: number, isPrimary: boolean, at: number) =>
      el("stream").dispatchEvent(
        stamped(
          new PointerEvent(type, {
            bubbles: true,
            button: 0,
            pointerId,
            pointerType: "touch",
            isPrimary,
          }),
          at,
        ),
      );
    // A finger down and up beside the held press: not primary, so nothing.
    finger("pointerdown", 7, false, 49_992);
    finger("pointerup", 7, false, 49_993);
    finger("pointercancel", 7, false, 49_994);
    expect(bridge.reportPress).not.toHaveBeenCalled();
    // The held press's own release is press 1's, and is told once.
    winUp(el("title"), 49_995);
    winUp(el("title"), 49_996, "pointercancel");
    expect(bridge.reportPress.mock.calls).toEqual([[{ page, seq: 1 }, false]]);
    // The next primary press is 2, not 3.
    winDown(el("title"), 49_997);
    expect(bridge.dragPress.mock.calls.map(([press]) => press.seq)).toEqual([1, 2]);
    stop();
  });

  it("hears a primary button let go while another stays down as the press's release (Windows)", () => {
    freezeClocks();
    const el = renderShell();
    const bridge = fakeBridge();
    const stop = installWindowDrag(bridge, "windows");
    winDown(el("title"), 49_990);
    const page = bridge.dragPress.mock.calls[0]?.[0].page;
    const move = (button: number, buttons: number, at: number) =>
      el("title").dispatchEvent(
        stamped(new PointerEvent("pointermove", { ...MOUSE, bubbles: true, button, buttons }), at),
      );
    move(-1, 1, 49_991); // plain motion, still held
    move(2, 3, 49_992); // the right button joins
    expect(bridge.reportPress).not.toHaveBeenCalled();
    move(0, 2, 49_993); // the left one lets go, the right stays
    expect(bridge.reportPress.mock.calls).toEqual([[{ page, seq: 1 }, false]]);
    // The pointerup with the right button's release tells nothing more.
    winUp(el("title"), 49_994);
    expect(bridge.reportPress).toHaveBeenCalledTimes(1);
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
    expect(rightClick(el("banner")).defaultPrevented).toBe(true);
    expect(bridge.systemMenu).toHaveBeenCalledTimes(2);
    for (const id of [
      "action",
      "field",
      "tab",
      "popup-text",
      "banner-more",
      "notice-row",
      "stream",
      "pane",
    ]) {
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

  // DeepSeek round 2: Shift+F10 or the menu key on a focused header part
  // fires a contextmenu with no right button and no spot (0, 0); the menu
  // must not open at the window's corner.
  it("leaves a keyboard context menu to the page (Windows)", () => {
    const el = renderShell();
    const bridge = fakeBridge();
    const stop = installSystemMenu(bridge);
    expect(rightClick(el("title"), { button: 0, clientX: 0, clientY: 0 }).defaultPrevented).toBe(
      false,
    );
    expect(rightClick(el("head"), { button: 1 }).defaultPrevented).toBe(false);
    expect(bridge.systemMenu).not.toHaveBeenCalled();
    expect(rightClick(el("title"), { button: 2 }).defaultPrevented).toBe(true);
    expect(bridge.systemMenu).toHaveBeenCalledTimes(1);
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
    // A finger on a drag region is the page's to follow, not the browser's to pan.
    expect(document.querySelector("style[data-touch-drag]")).not.toBeNull();
    const types = listen.mock.calls.map(([type]) => type);
    expect(types).toContain("mousedown");
    expect(types).toContain("contextmenu");
    expect(types).toContain("pointerdown");
    expect(types).toContain("pointerup");
    expect(types).not.toContain("mouseup");

    vi.spyOn(Date, "now").mockReturnValue(1_000_000);
    vi.spyOn(performance, "now").mockReturnValue(50_000);
    /** Chromium's pointerdown then mousedown for one primary press, 4 ms ago. */
    const press = (target: HTMLElement, detail = 1) => {
      const init = { bubbles: true, cancelable: true, button: 0, detail };
      const pointer = new PointerEvent("pointerdown", {
        ...init,
        pointerId: 1,
        pointerType: "mouse",
        isPrimary: true,
      });
      Object.defineProperty(pointer, "timeStamp", { value: 49_996 });
      target.dispatchEvent(pointer);
      const down = new MouseEvent("mousedown", init);
      Object.defineProperty(down, "timeStamp", { value: 49_996 });
      target.dispatchEvent(down);
      return down;
    };
    const el = renderShell();
    const commands = () => calls.map(([command]) => command);
    // A press on an empty part of the header drags, once, naming the press.
    expect(press(el("title")).defaultPrevented).toBe(true);
    await settleCalls();
    expect(commands()).toEqual(["window_start_drag"]);
    expect(calls[0]?.[1]).toEqual({ pressedAt: 999_996, page: expect.any(Number), seq: 1 });
    // A button, a field and the pane keep their presses; while the drag's
    // request is young the page tells the shell of each newer press.
    for (const id of ["action", "glyph", "field", "tab", "popup-text", "stream"]) {
      expect(press(el(id)).defaultPrevented, id).toBe(false);
    }
    await settleCalls();
    expect(commands().filter((command) => command !== "window_press")).toEqual([
      "window_start_drag",
    ]);
    expect(calls.at(-1)?.[1]).toEqual({ page: expect.any(Number), seq: 7, down: true });
    // The second press of a double-click toggles maximize.
    calls.length = 0;
    press(el("head"), 2);
    await settleCalls();
    expect(commands()).toEqual(["window_press", "plugin:window|toggle_maximize"]);
    calls.length = 0;
    // A right-click on the header opens the system menu, on a button the button's own.
    expect(
      fire(el("title"), "contextmenu", { button: 2, clientX: 40, clientY: 20 }).defaultPrevented,
    ).toBe(true);
    expect(fire(el("action"), "contextmenu", { button: 2 }).defaultPrevented).toBe(false);
    await settleCalls();
    expect(calls).toEqual([["window_system_menu", { x: 40, y: 20 }]]);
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
    expect(document.querySelector("style[data-touch-drag]")).toBeNull();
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
