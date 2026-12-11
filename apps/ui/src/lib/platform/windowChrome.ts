/**
 * The desktop window's own title bar (ADR-131), as in T3 Code.
 *
 * - **Windows** (`data-chrome="controls"`, `data-drag="native"`): the shell's
 *   main window has no native frame. The app's top rows reach the window's
 *   edge and `WindowControls` draws minimize, maximize and close at the top
 *   right. The drag regions are `app-region: drag` in quiet.css, which
 *   WebView2 turns into real caption area: Windows itself moves, snaps,
 *   shakes and maximizes the window and opens its system menu. Hovering
 *   maximize opens the snap-layout menu through the shell (`snapLayouts`).
 * - **Linux** (`data-chrome="controls"`): the same frame and buttons, but
 *   WebKitGTK has no `app-region`, so a press on a drag region asks the shell
 *   to move the window (`start_dragging`) and a double-click toggles
 *   maximize.
 * - **macOS** (`data-chrome="inset"`): the native traffic lights stay, inset
 *   over the header row at the top left, and the row there keeps room for
 *   them except in fullscreen (`data-fullscreen`). A press drags through the
 *   shell's own command (`startDrag`, ADR-133): the window plugin's
 *   `start_dragging` needs AppKit's current event to be the press, and by the
 *   time an IPC call arrives it no longer is. So the shell numbers each
 *   mouse-down and, as it goes down, asks the page whether that spot is an
 *   empty part of a drag region (`__reinWindowDragProbe`); the page's yes
 *   names the press by its id, and the shell drags only that press, if still
 *   held. The same question covers an inactive window's first press, which
 *   never reaches the page. A double-click does what the person's System
 *   Settings say (`titleDoubleClick`), on mouseup, as AppKit does.
 *
 * The phone, the hosted web app and the browser build have no window to
 * manage: no attribute, no listener. The view never imports
 * `@tauri-apps/api`: the window plugin's commands go through
 * `tauriInternals()` like every other shell call.
 */

import { secretShell } from "@/lib/platform/secrets";
import { listenOnShell, tauriInternals } from "@/lib/platform/tauri";

/** What `chromeKind` reads, passed in by tests. */
export type ChromeEnvironment = {
  shell: "desktop" | "mobile" | "web";
  platform: string;
  userAgent: string;
};

/** `controls`: the view draws the window's buttons; `inset`: macOS draws them over the view. */
export type ChromeKind = "controls" | "inset";

/** The desktop platform this page runs on. */
export type WindowPlatform = "windows" | "linux" | "macos";

function currentEnvironment(): ChromeEnvironment {
  const nav = typeof navigator === "undefined" ? null : navigator;
  return {
    shell: secretShell(),
    platform: nav?.platform ?? "",
    userAgent: nav?.userAgent ?? "",
  };
}

/**
 * The desktop shell's platform, or `null` outside it. The phone app's user
 * agent names Linux (Android) too, but `secretShell()` calls that shell
 * "mobile" first.
 */
export function windowPlatform(
  env: ChromeEnvironment = currentEnvironment(),
): WindowPlatform | null {
  if (env.shell !== "desktop") return null;
  if (/^Mac/.test(env.platform) || /Macintosh/.test(env.userAgent)) return "macos";
  if (/^Win/i.test(env.platform) || /Windows/i.test(env.userAgent)) return "windows";
  if (/Linux/i.test(env.platform) || /Linux|X11/.test(env.userAgent)) return "linux";
  return null;
}

/** Which title bar this page draws, or `null` outside the desktop shell. */
export function chromeKind(env: ChromeEnvironment = currentEnvironment()): ChromeKind | null {
  const platform = windowPlatform(env);
  if (!platform) return null;
  return platform === "macos" ? "inset" : "controls";
}

/** The main window, as the controls and drag regions need it. */
export type WindowBridge = {
  minimize(): Promise<void>;
  toggleMaximize(): Promise<void>;
  /** Asks the window to close: the shell hides or minimizes it, never quits. */
  close(): Promise<void>;
  isMaximized(): Promise<boolean>;
  isFullscreen(): Promise<boolean>;
  /** Linux: the window plugin's drag, from the press being handled. */
  startDragging(): Promise<void>;
  /** macOS: the shell drags from its press number `press`, if it is still the one held. */
  startDrag(press: number): Promise<void>;
  /** Windows: opens the snap-layout menu (the shell sends Win+Z). */
  snapLayouts(): Promise<void>;
  /** macOS: zoom, minimize or nothing, as System Settings say a title double-click does. */
  titleDoubleClick(): Promise<void>;
  /** Calls `listener` whenever the window's size changes; resolves to an unsubscribe. */
  onResize(listener: () => void): Promise<() => void>;
};

/**
 * The window plugin's commands, or `null` outside the desktop shell. With no
 * `label` each command acts on the window that sent it.
 */
export function windowBridge(): WindowBridge | null {
  if (secretShell() !== "desktop") return null;
  const shell = tauriInternals();
  if (!shell) return null;
  const run = async (command: string) => {
    await shell.invoke(`plugin:window|${command}`);
  };
  return {
    minimize: () => run("minimize"),
    toggleMaximize: () => run("toggle_maximize"),
    close: () => run("close"),
    isMaximized: () => shell.invoke<boolean>("plugin:window|is_maximized"),
    isFullscreen: () => shell.invoke<boolean>("plugin:window|is_fullscreen"),
    startDragging: () => run("start_dragging"),
    startDrag: async (press) => {
      await shell.invoke("window_start_drag", { press });
    },
    snapLayouts: async () => {
      await shell.invoke("window_snap_layouts");
    },
    titleDoubleClick: async () => {
      await shell.invoke("window_title_double_click");
    },
    // Tauri emits it on every size change: maximize, restore and fullscreen too.
    onResize: (listener) => listenOnShell("tauri://resize", () => listener()),
  };
}

/**
 * Where a press moves the window: the sidebar's top block, the collapsed
 * rail, and the header at the top of every pane (thread, new-thread draft,
 * loading and failed threads, the IDE, pages, the right panel, the full
 * preview, and the phone-style top bar some pages keep on desktop), plus the
 * empty strips the Windows and Linux frame adds: above the right panel when
 * it is open beside a thread, and above a pane with no header (Settings,
 * Welcome, the start screen). A banner across the top of the main column
 * (a new-device notice, the demo or connection banner) pushes those headers
 * down, so its empty parts drag too; its buttons and the connection
 * details it can open keep their presses. The one list of drag regions: components carry
 * no attribute for it, Tauri's `data-tauri-drag-region` is never used, and
 * quiet.css marks the same selectors `app-region: drag` for Windows (a test
 * holds the two lists equal).
 */
export const DRAG_REGION_LIST = [
  ".q-side-hd",
  ".q-side-rail",
  ".q-th-head",
  ".q-page-head",
  ".q-rp-head",
  ".q-rp-strip",
  ".q-pane-strip",
  ".q-pv-full-bar",
  ".q-ph-nav",
  ".q-device-notice-row",
  // Kept at one class's specificity, so these rules never outrank the
  // no-drag ones in quiet.css.
  ".q-banner:where([data-slot='resizable-panel'] > *)",
] as const;

export const DRAG_REGIONS = DRAG_REGION_LIST.join(",");

/**
 * What a press inside a drag region still reaches instead of moving the
 * window; quiet.css marks the same selectors `app-region: no-drag`.
 */
export const NO_DRAG_LIST = [
  "a",
  "button",
  "input",
  "textarea",
  "select",
  "label",
  "summary",
  "iframe",
  "[contenteditable]:not([contenteditable='false'])",
  "[tabindex]:not([tabindex='-1'])",
  "[draggable='true']",
  "[role=button]",
  "[role=link]",
  "[role=tab]",
  "[role=menuitem]",
  "[role=option]",
  "[role=switch]",
  "[role=checkbox]",
  "[role=radio]",
  "[role=separator]",
  "[role=slider]",
  "[data-no-drag]",
] as const;

const INTERACTIVE = NO_DRAG_LIST.join(",");

/** Whether something between `target` and its region (both included) takes the press. */
function interactiveWithin(target: Element, region: Element): boolean {
  for (let node: Element | null = target; node; node = node.parentElement) {
    if (node.matches(INTERACTIVE)) return true;
    if (node === region) return false;
  }
  return false;
}

/** Whether a press on `target` lands on an empty part of a drag region. */
export function inDragRegion(target: EventTarget | null): boolean {
  if (!(target instanceof Element)) return false;
  const region = target.closest(DRAG_REGIONS);
  return region !== null && !interactiveWithin(target, region);
}

/**
 * How a double-click on a drag region is answered: Linux toggles maximize on
 * the second press; macOS asks the shell on the second release, and only if
 * the pointer has not moved, as Tauri's own drag script does there.
 */
export type DoubleClickStyle = "maximize" | "macos";

/**
 * Moves the window from its drag regions where the webview cannot do it
 * natively (Linux and macOS): a primary press drags it, a double-click does
 * what the platform's title bar does. Windows uses `app-region` instead and
 * never installs this. Returns the uninstaller.
 *
 * On macOS the page never asks to drag from its own mousedown: the shell
 * asks it about each press as the press goes down (`answerProbe`), with an
 * id only that press carries, so a late answer can never move the window
 * from a newer press, however close, and the answer is the layout under the
 * press when it went down, never a later one. A moving native drag takes the
 * pointer from the page, so a `mousemove` with the primary button still down
 * means the drag did not take; the shell is asked once more then, for the
 * same press id.
 */
export function installWindowDrag(
  bridge: WindowBridge,
  doubleClick: DoubleClickStyle,
  doc: Document = document,
): () => void {
  const macos = doubleClick === "macos";
  const view = doc.defaultView;
  let secondPress: { x: number; y: number } | null = null;
  let retry: number | null = null;
  const drag = (press: number) => {
    void bridge.startDrag(press).catch(() => undefined);
  };
  const onMouseDown = (event: MouseEvent) => {
    if (event.button !== 0 || event.defaultPrevented) return;
    if (event.detail > 2) return;
    if (!inDragRegion(event.target)) return;
    // No text selection or focus change from a press that moves the window.
    event.preventDefault();
    if (event.detail === 2) {
      if (macos) {
        secondPress = { x: event.clientX, y: event.clientY };
        return;
      }
      void bridge.toggleMaximize().catch(() => undefined);
      return;
    }
    // macOS: the shell already asked about this press (`answerProbe`).
    if (!macos) void bridge.startDragging().catch(() => undefined);
  };
  const onMouseMove = (event: MouseEvent) => {
    const press = retry;
    if (press === null) return;
    retry = null;
    if ((event.buttons & 1) === 0) return;
    drag(press);
  };
  const onMouseUp = (event: MouseEvent) => {
    retry = null;
    const press = secondPress;
    secondPress = null;
    if (!press || event.button !== 0 || event.detail !== 2) return;
    if (event.clientX !== press.x || event.clientY !== press.y) return;
    if (!inDragRegion(event.target)) return;
    void bridge.titleDoubleClick().catch(() => undefined);
  };
  /*
   * macOS: the shell's question at a single left press on the view, in an
   * active or inactive window (whose first press never reaches the page:
   * WKWebView declines the first mouse). `id` is the shell's number for that
   * press, and `x`, `y` where it went down, in points of a view `width` by
   * `height` points (scaled to CSS px whatever the page's zoom). The answer
   * is decided now, from the layout under the press: an empty part of a drag
   * region drags (in one press, even in an inactive window); a control, or
   * a spot that becomes a control while the button is held, never does.
   */
  const answerProbe = (id: number, x: number, y: number, width: number, height: number) => {
    retry = null;
    if (!view || !Number.isSafeInteger(id) || !(width > 0) || !(height > 0)) return;
    const at = doc.elementFromPoint((x * view.innerWidth) / width, (y * view.innerHeight) / height);
    if (!inDragRegion(at)) return;
    drag(id);
    retry = id;
  };
  doc.addEventListener("mousedown", onMouseDown);
  if (macos) {
    doc.addEventListener("mousemove", onMouseMove);
    doc.addEventListener("mouseup", onMouseUp);
    if (view) view.__reinWindowDragProbe = answerProbe;
  }
  return () => {
    doc.removeEventListener("mousedown", onMouseDown);
    doc.removeEventListener("mousemove", onMouseMove);
    doc.removeEventListener("mouseup", onMouseUp);
    if (view && view.__reinWindowDragProbe === answerProbe) delete view.__reinWindowDragProbe;
  };
}

declare global {
  interface Window {
    /** The macOS shell's question about a press as it goes down (`installWindowDrag`). */
    __reinWindowDragProbe?: (
      id: number,
      x: number,
      y: number,
      width: number,
      height: number,
    ) => void;
  }
}

/** How long the pointer rests on maximize before the snap-layout menu opens. */
export const SNAP_HOVER_MS = 500;

/**
 * The Windows maximize button's hover: after the pointer rests on it for
 * `delay` with no mouse button down and the window focused, `open` runs,
 * once per hover. A press, leaving the button or the window losing focus
 * cancels it.
 */
export function createSnapHover(
  open: () => void,
  focused: () => boolean = () => document.hasFocus(),
  delay: number = SNAP_HOVER_MS,
) {
  let timer: ReturnType<typeof setTimeout> | null = null;
  let fired = false;
  const cancel = () => {
    if (timer !== null) clearTimeout(timer);
    timer = null;
  };
  return {
    /** The pointer entered (or moved on) the button; `buttons` is the event's. */
    enter(buttons: number) {
      if (fired || timer !== null || buttons !== 0 || !focused()) return;
      timer = setTimeout(() => {
        timer = null;
        fired = true;
        open();
      }, delay);
    },
    leave() {
      cancel();
      fired = false;
    },
    press: cancel,
    blur: cancel,
  };
}

/**
 * Keeps `<html data-fullscreen>` in step with the window, so the macOS
 * traffic lights' room goes while fullscreen hides them. Returns the
 * unsubscribe.
 */
export function trackFullscreen(
  bridge: WindowBridge,
  root: HTMLElement = document.documentElement,
): () => void {
  let live = true;
  const sync = () => {
    bridge
      .isFullscreen()
      .then((fullscreen) => {
        if (!live) return;
        if (fullscreen) root.dataset.fullscreen = "";
        else delete root.dataset.fullscreen;
      })
      .catch(() => undefined);
  };
  sync();
  const stop = bridge.onResize(sync);
  return () => {
    live = false;
    void stop.then((unlisten) => unlisten());
  };
}

/**
 * Runs once before the first render: marks the title bar on `<html>`, so the
 * top rows keep the window buttons' room from the first paint, and starts
 * the drag regions where they need script (and, on macOS, the fullscreen
 * tracking).
 */
export function bootWindowChrome(): void {
  if (typeof document === "undefined") return;
  const platform = windowPlatform();
  const kind = chromeKind();
  if (!platform || !kind) return;
  const root = document.documentElement;
  root.dataset.chrome = kind;
  // Windows: WebView2 honours `app-region`, so the OS owns dragging.
  if (platform === "windows") {
    root.dataset.drag = "native";
    return;
  }
  const bridge = windowBridge();
  if (!bridge) return;
  installWindowDrag(bridge, platform === "macos" ? "macos" : "maximize");
  if (platform === "macos") trackFullscreen(bridge);
}
