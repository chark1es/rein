/**
 * The desktop window's own title bar (ADR-131), as in T3 Code.
 *
 * - **Windows and Linux** (`data-chrome="controls"`): the shell's main
 *   window has no native frame. The app's top rows reach the window's edge
 *   and `WindowControls` draws minimize, maximize and close at the top
 *   right. A press on a drag region asks the shell to move the window
 *   (`startDragging`) and a double-click toggles maximize (ADR-137). On
 *   Windows that drag is the system's own move from the caption (the shell's
 *   `window_start_drag`, while the press is still held, sends the window
 *   `WM_NCLBUTTONDOWN` on `HTCAPTION`), so Aero snap, shake and dragging out
 *   of maximize all work; a right-click there opens the window's system menu
 *   (`systemMenu`), and hovering maximize opens the snap-layout menu
 *   (`snapLayouts`). No CSS `app-region` is used anywhere: WebView2 reads it
 *   by its own rules (it inherits, and its initial value is `no-drag`),
 *   which differ by runtime version, and a press it takes as caption never
 *   reaches the page.
 * - **macOS** (`data-chrome="inset"`): the native traffic lights stay, inset
 *   over the header row at the top left, and the row there keeps room for
 *   them except in fullscreen (`data-fullscreen`). A press drags through the
 *   shell's own command (`startDrag`, ADR-133): the window plugin's
 *   `start_dragging` needs AppKit's current event to be the press, and by the
 *   time an IPC call arrives it no longer is. So the page decides each press
 *   from its own mousedown, as it is dispatched, and names the press by when
 *   it went down; the shell keeps the native press and drags it only if it is
 *   that one and still held. An inactive window's first press never reaches
 *   the page; the shell drags that one itself only in the lights' room
 *   (`.q-lights-room`, an empty drag region over it). A double-click does
 *   what the person's System Settings say (`titleDoubleClick`), on mouseup,
 *   as AppKit does.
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
  /**
   * Windows and Linux: drag from the press being handled. Windows: the
   * shell's `window_start_drag`, which hands a still-held press to the
   * system's caption move; Linux: the window plugin's `start_dragging`.
   */
  startDragging(): Promise<void>;
  /**
   * macOS: the shell drags from the press that went down at `pressedAt`
   * (`Date.now()`'s clock), if it is still the one held.
   */
  startDrag(pressedAt: number): Promise<void>;
  /** Windows: opens the snap-layout menu (the shell sends Win+Z). */
  snapLayouts(): Promise<void>;
  /**
   * Windows: opens the window's system menu (restore, move, size, ...) at
   * `x`, `y`: physical pixels from the view's top-left corner.
   */
  systemMenu(x: number, y: number): Promise<void>;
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
  const windows = windowPlatform() === "windows";
  return {
    minimize: () => run("minimize"),
    toggleMaximize: () => run("toggle_maximize"),
    close: () => run("close"),
    isMaximized: () => shell.invoke<boolean>("plugin:window|is_maximized"),
    isFullscreen: () => shell.invoke<boolean>("plugin:window|is_fullscreen"),
    // tao's Windows drag posts a bad pointer position and never checks the
    // button (ADR-137), so Windows drags through the shell's own command.
    startDragging: windows
      ? async () => {
          await shell.invoke("window_start_drag");
        }
      : () => run("start_dragging"),
    startDrag: async (pressedAt) => {
      await shell.invoke("window_start_drag", { pressedAt });
    },
    snapLayouts: async () => {
      await shell.invoke("window_snap_layouts");
    },
    systemMenu: async (x, y) => {
      await shell.invoke("window_system_menu", { x, y });
    },
    titleDoubleClick: async () => {
      await shell.invoke("window_title_double_click");
    },
    // Tauri emits it on every size change: maximize, restore and fullscreen too.
    onResize: (listener) => listenOnShell("tauri://resize", () => listener()),
  };
}

/**
 * Where a press moves the window: the room kept for the macOS traffic
 * lights (`.q-lights-room`, `addLightsRoom`), the sidebar's top block, the
 * collapsed rail, and the header at the top of every pane (thread, new-thread draft,
 * loading and failed threads, the IDE, pages, the right panel, the full
 * preview, and the phone-style top bar some pages keep on desktop), plus the
 * empty strips the Windows and Linux frame adds: above the right panel when
 * it is open beside a thread, and above a pane with no header (Settings,
 * Welcome, the start screen). A banner across the top of the main column
 * (a new-device notice, the demo or connection banner) pushes those headers
 * down, so its empty parts drag too; its buttons and the connection
 * details it can open keep their presses. The one list of drag regions: components carry
 * no attribute for it, and neither Tauri's `data-tauri-drag-region` nor CSS
 * `app-region` is used (a test keeps `app-region` out of the stylesheets).
 */
export const DRAG_REGION_LIST = [
  ".q-lights-room",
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

/** What a press inside a drag region still reaches instead of moving the window. */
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

/**
 * What can open over a header and takes its own presses, even its empty
 * parts: every UI SDK popup (dialogs and their backdrops, menus, popovers,
 * selects, comboboxes, sheets, the command palette, tooltips, the toast
 * region) is a top-layer `[popover]`, plus rein's own scrims and floating
 * panels, and the window's buttons.
 */
export const OVERLAY_LIST = [
  "[popover]",
  "[role=dialog]",
  "[role=alertdialog]",
  "[role=menu]",
  "[role=listbox]",
  "[role=tooltip]",
  "[data-slot$='-backdrop']",
  "[data-slot$='-content']",
  ".q-scrim",
  ".q-ph-scrim",
  ".q-ph-sheet",
  ".q-switch-scrim",
  ".q-switch-dialog",
  ".q-comp-menu",
  ".q-find",
  ".q-cite",
  ".q-winctl",
] as const;

const TAKES_PRESS = [...NO_DRAG_LIST, ...OVERLAY_LIST].join(",");

/** Whether something between `target` and its region (both included) takes the press. */
function interactiveWithin(target: Element, region: Element): boolean {
  for (let node: Element | null = target; node; node = node.parentElement) {
    if (node.matches(TAKES_PRESS)) return true;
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
 * How a double-click on a drag region is answered: Windows and Linux toggle
 * maximize on the second press; macOS asks the shell on the second release, and only if
 * the pointer has not moved, as Tauri's own drag script does there.
 */
export type DoubleClickStyle = "maximize" | "macos";

/** The oldest a press may be, in ms, when the page asks the shell to drag from it. */
const PRESS_AGE_LIMIT_MS = 1000;

/**
 * When `event` went down, on `Date.now()`'s clock: now less its age on the
 * page's own monotonic clock. WebKit stamps a mouse event with the native
 * press's time (`NSEvent.timestamp`), so this is the time the shell reads
 * for the same press. `null` if the stamp makes no sense.
 */
function pressedAt(event: Event, view: Window | null): number | null {
  if (!view) return null;
  const age = view.performance.now() - event.timeStamp;
  return Number.isFinite(age) && age >= 0 && age <= PRESS_AGE_LIMIT_MS ? Date.now() - age : null;
}

/**
 * Moves the window from its drag regions: a primary press drags it, a
 * double-click does what the platform's title bar does. Returns the
 * uninstaller.
 *
 * On Windows and Linux the press asks the shell to drag (`startDragging`)
 * once, as it bubbles (Windows: the system's caption move, only while the
 * press is still held, so a quick click released before the request
 * arrives moves nothing; Linux: GTK's move drag from the pointer).
 *
 * On macOS the press is decided in the capture phase, as it is dispatched,
 * from the layout it landed on, and the page asks once, naming the press by
 * when it went down (`pressedAt`). The shell matches that to its own copy of
 * the press and drags only that press, while it is still held; a late
 * request never moves the window from a newer press. If the drag does not
 * take, the shell itself tries once more on its first drag event, so the
 * page never asks again.
 */
export function installWindowDrag(
  bridge: WindowBridge,
  doubleClick: DoubleClickStyle,
  doc: Document = document,
): () => void {
  const macos = doubleClick === "macos";
  const view = doc.defaultView;
  let secondPress: { x: number; y: number } | null = null;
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
    if (!macos) {
      void bridge.startDragging().catch(() => undefined);
      return;
    }
    const at = pressedAt(event, view);
    if (at !== null) void bridge.startDrag(at).catch(() => undefined);
  };
  const onMouseUp = (event: MouseEvent) => {
    const press = secondPress;
    secondPress = null;
    if (!press || event.button !== 0 || event.detail !== 2) return;
    if (event.clientX !== press.x || event.clientY !== press.y) return;
    if (!inDragRegion(event.target)) return;
    void bridge.titleDoubleClick().catch(() => undefined);
  };
  if (macos) {
    doc.addEventListener("mousedown", onMouseDown, true);
    doc.addEventListener("mouseup", onMouseUp);
  } else {
    doc.addEventListener("mousedown", onMouseDown);
  }
  return () => {
    doc.removeEventListener("mousedown", onMouseDown, macos);
    doc.removeEventListener("mouseup", onMouseUp);
  };
}

/**
 * Windows: a right-click on an empty part of a drag region opens the
 * window's system menu where it landed, as a right-click on a native title
 * bar does, instead of the webview's own context menu. The spot goes to the
 * shell in physical pixels (CSS pixels times `devicePixelRatio`, which
 * counts the zoom too). Returns the uninstaller.
 */
export function installSystemMenu(bridge: WindowBridge, doc: Document = document): () => void {
  const onContextMenu = (event: MouseEvent) => {
    if (event.defaultPrevented || !inDragRegion(event.target)) return;
    event.preventDefault();
    const scale = doc.defaultView?.devicePixelRatio || 1;
    void bridge.systemMenu(event.clientX * scale, event.clientY * scale).catch(() => undefined);
  };
  doc.addEventListener("contextmenu", onContextMenu);
  return () => doc.removeEventListener("contextmenu", onContextMenu);
}

/**
 * macOS: an empty drag region over the room the header row keeps for the
 * traffic lights (`--chrome-inset-w` by the header's height), above the
 * app's own rows, so no control can ever sit there. The shell drags an
 * inactive window's first press there without asking the page (the page
 * never sees that press), in one go. Top-layer popups (dialogs, menus) still
 * draw over it and keep their presses. Returns the remover.
 */
export function addLightsRoom(doc: Document = document): () => void {
  const room = doc.createElement("div");
  room.className = "q-lights-room";
  room.setAttribute("aria-hidden", "true");
  doc.body.append(room);
  return () => room.remove();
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
 * the drag regions (plus, on Windows, the system menu; on macOS, the
 * lights' room and the fullscreen tracking).
 */
export function bootWindowChrome(): void {
  if (typeof document === "undefined") return;
  const platform = windowPlatform();
  const kind = chromeKind();
  if (!platform || !kind) return;
  document.documentElement.dataset.chrome = kind;
  const bridge = windowBridge();
  if (!bridge) return;
  installWindowDrag(bridge, platform === "macos" ? "macos" : "maximize");
  if (platform === "windows") installSystemMenu(bridge);
  if (platform === "macos") {
    addLightsRoom();
    trackFullscreen(bridge);
  }
}
