// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";

import {
  bootWindowChrome,
  customChrome,
  inDragRegion,
  installWindowDrag,
  type WindowBridge,
  windowBridge,
} from "./windowChrome";

const WINDOWS_UA =
  "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0";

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
      return null;
    },
  });
  vi.spyOn(navigator, "userAgent", "get").mockReturnValue(userAgent);
  vi.spyOn(navigator, "platform", "get").mockReturnValue(platform as Navigator["platform"]);
  return { calls, listeners };
}

afterEach(() => {
  document.documentElement.style.removeProperty("--chrome-strip-h");
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  delete document.documentElement.dataset.chrome;
  document.body.innerHTML = "";
});

describe("customChrome", () => {
  const desktop = { shell: "desktop" as const };

  it("is on in the desktop shell on Windows", () => {
    expect(customChrome({ ...desktop, platform: "Win32", userAgent: WINDOWS_UA })).toBe(true);
    // Only the user agent says so.
    expect(customChrome({ ...desktop, platform: "", userAgent: WINDOWS_UA })).toBe(true);
  });

  it("leaves macOS and Linux their native frames", () => {
    expect(
      customChrome({
        ...desktop,
        platform: "MacIntel",
        userAgent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 15_2) AppleWebKit/605.1.15",
      }),
    ).toBe(false);
    expect(
      customChrome({
        ...desktop,
        platform: "Linux x86_64",
        userAgent: "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/605.1.15",
      }),
    ).toBe(false);
  });

  it("is off in the browser and on the phone, even on Windows", () => {
    expect(customChrome({ shell: "web", platform: "Win32", userAgent: WINDOWS_UA })).toBe(false);
    expect(customChrome({ shell: "mobile", platform: "Win32", userAgent: WINDOWS_UA })).toBe(false);
  });

  it("reads the page it runs in", () => {
    expect(customChrome()).toBe(false);
    stubShell();
    expect(customChrome()).toBe(true);
    stubShell("Mozilla/5.0 (Macintosh; Intel Mac OS X 15_2)", "MacIntel");
    expect(customChrome()).toBe(false);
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
    expect(await bridge.isMaximized()).toBe(true);
    const resized = vi.fn();
    const stop = await bridge.onResize(resized);
    expect(calls).toEqual([
      ["plugin:window|minimize", undefined],
      ["plugin:window|toggle_maximize", undefined],
      ["plugin:window|close", undefined],
      ["plugin:window|start_dragging", undefined],
      ["plugin:window|is_maximized", undefined],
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
    startDragging: vi.fn(async () => undefined),
    onResize: vi.fn(async () => () => undefined),
  } satisfies WindowBridge;
}

describe("drag regions", () => {
  it("are a header's empty parts and its plain text", () => {
    const el = renderShell();
    expect(inDragRegion(el("head"), 10)).toBe(true);
    expect(inDragRegion(el("titles"), 10)).toBe(true);
    expect(inDragRegion(el("title"), 10)).toBe(true);
  });

  it("leave buttons, fields, tabs and opted-out parts to their own press", () => {
    const el = renderShell();
    for (const id of ["action", "glyph", "field", "tab", "tab-label", "opt-out"]) {
      expect(inDragRegion(el(id), 10), id).toBe(false);
    }
  });

  it("are not the pane's content", () => {
    const el = renderShell();
    expect(inDragRegion(el("stream"), 10)).toBe(false);
    expect(inDragRegion(el("text"), 10)).toBe(false);
  });

  it("include a headerless pane's top strip, and only that", () => {
    const el = renderShell();
    document.documentElement.style.setProperty("--chrome-strip-h", "48px");
    expect(inDragRegion(el("pane"), 10)).toBe(true);
    expect(inDragRegion(el("pane"), 47)).toBe(true);
    expect(inDragRegion(el("pane"), 48)).toBe(false);
    expect(inDragRegion(el("pane"), 400)).toBe(false);
  });

  it("leave a pane alone when the page sets no strip", () => {
    const el = renderShell();
    expect(inDragRegion(el("pane"), 10)).toBe(false);
  });
});

describe("installWindowDrag", () => {
  const press = (target: HTMLElement, init: MouseEventInit = {}) => {
    const event = new MouseEvent("mousedown", { bubbles: true, cancelable: true, ...init });
    target.dispatchEvent(event);
    return event;
  };

  it("starts a drag from a header's empty area", () => {
    const el = renderShell();
    const bridge = fakeBridge();
    const stop = installWindowDrag(bridge);
    const event = press(el("title"), { detail: 1 });
    expect(bridge.startDragging).toHaveBeenCalledTimes(1);
    expect(event.defaultPrevented).toBe(true);
    stop();
  });

  it("ignores buttons and inputs inside the header", () => {
    const el = renderShell();
    const bridge = fakeBridge();
    const stop = installWindowDrag(bridge);
    expect(press(el("glyph"), { detail: 1 }).defaultPrevented).toBe(false);
    press(el("field"), { detail: 1 });
    press(el("stream"), { detail: 1 });
    expect(bridge.startDragging).not.toHaveBeenCalled();
    stop();
  });

  it("ignores any button but the primary one", () => {
    const el = renderShell();
    const bridge = fakeBridge();
    const stop = installWindowDrag(bridge);
    press(el("head"), { button: 2, detail: 1 });
    press(el("head"), { button: 1, detail: 1 });
    expect(bridge.startDragging).not.toHaveBeenCalled();
    stop();
  });

  it("drags from a headerless pane's top strip, and leaves a press lower down alone", () => {
    const el = renderShell();
    document.documentElement.style.setProperty("--chrome-strip-h", "48px");
    const bridge = fakeBridge();
    const stop = installWindowDrag(bridge);
    expect(press(el("pane"), { detail: 1, clientY: 20 }).defaultPrevented).toBe(true);
    expect(bridge.startDragging).toHaveBeenCalledTimes(1);
    const lower = press(el("pane"), { detail: 1, clientY: 300 });
    expect(lower.defaultPrevented).toBe(false);
    press(el("pane"), { detail: 2, clientY: 300 });
    expect(bridge.startDragging).toHaveBeenCalledTimes(1);
    expect(bridge.toggleMaximize).not.toHaveBeenCalled();
    stop();
  });

  it("toggles maximize on a double-click", () => {
    const el = renderShell();
    const bridge = fakeBridge();
    const stop = installWindowDrag(bridge);
    press(el("head"), { detail: 1 });
    press(el("head"), { detail: 2 });
    expect(bridge.startDragging).toHaveBeenCalledTimes(1);
    expect(bridge.toggleMaximize).toHaveBeenCalledTimes(1);
    stop();
    press(el("head"), { detail: 1 });
    expect(bridge.startDragging).toHaveBeenCalledTimes(1);
  });
});

describe("bootWindowChrome", () => {
  it("marks the custom frame on <html> in the Windows desktop shell", () => {
    stubShell();
    const listen = vi.spyOn(document, "addEventListener");
    bootWindowChrome();
    expect(document.documentElement.dataset.chrome).toBe("custom");
    expect(listen).toHaveBeenCalledWith("mousedown", expect.any(Function));
    document.removeEventListener("mousedown", listen.mock.calls[0]?.[1] as EventListener);
  });

  it("leaves the page alone everywhere else", () => {
    const listen = vi.spyOn(document, "addEventListener");
    bootWindowChrome();
    expect(document.documentElement.dataset.chrome).toBeUndefined();
    expect(listen).not.toHaveBeenCalled();
  });
});
