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
 *   mouse-down and asks the page about it (`__reinWindowDragProbe`). The
 *   page answers from its own mousedown for that press, which saw the layout
 *   the press landed on; its yes names the press by its id, and the shell
 *   drags only that press, if still held. An inactive window's first press
 *   never reaches the page, so the page answers that one from its layout
 *   only if nothing in it changed since the press. A double-click does what
 *   the person's System Settings say (`titleDoubleClick`), on mouseup, as
 *   AppKit does.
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
 * The macOS shell's question about one left mouse-down on the view
 * (`drag_probe_script` in the shell's `window_chrome.rs`).
 */
export type DragProbe = {
  /** The shell's number for the press; only ever grows. */
  id: number;
  /** Where it went down, in points of a view `width` by `height` points. */
  x: number;
  y: number;
  width: number;
  height: number;
  /** AppKit's click count for it: the page's `detail`. */
  clicks: number;
  /** Whether it may move the window at all (a single click, not fullscreen). */
  drag: boolean;
  /** Whether the page sees it as its own mousedown (the window was key). */
  page: boolean;
  /** When it went down, on `Date.now()`'s clock, or `null` if unknown. */
  at: number | null;
};

/** How long the page waits for its own mousedown after the shell's question about it. */
export const PRESS_WAIT_MS = 300;
/** The oldest a mousedown may be for a question to be paired with it. */
const PRESS_KEEP_MS = 1000;
/** How far apart, in CSS px, the page's and the shell's view of one press may be. */
const SAME_SPOT_PX = 2;
/** Clock rounding between the shell's press time and the page's `Date.now()`. */
const CLOCK_SLOP_MS = 5;

/**
 * A primary mousedown the page saw, and what it decided right then. `at` is
 * when the press went down on `Date.now()`'s clock (WebKit stamps the event
 * with the native press's time; read as the dispatch time if the stamp makes
 * no sense), `time` when the page saw it.
 */
type SeenPress = {
  x: number;
  y: number;
  clicks: number;
  drag: boolean;
  at: number;
  time: number;
};

/** When `event` went down, on `Date.now()`'s clock: `now` less its age on the page's own monotonic clock. */
function pressedAt(event: Event, now: number, view: Window | null): number {
  const age = view ? view.performance.now() - event.timeStamp : 0;
  return age >= 0 && age <= PRESS_KEEP_MS ? now - age : now;
}

/**
 * Whether a change may move what is under a press: an element entering or
 * leaving the page, or one shown or hidden. Text changing inside an element
 * (a streaming reply's words) is not watched at all.
 */
function movesLayout(record: MutationRecord): boolean {
  if (record.type === "attributes") return true;
  for (const node of record.addedNodes) if (node.nodeType === Node.ELEMENT_NODE) return true;
  for (const node of record.removedNodes) if (node.nodeType === Node.ELEMENT_NODE) return true;
  return false;
}

function isProbe(value: unknown): value is DragProbe {
  if (typeof value !== "object" || value === null) return false;
  const probe = value as Record<string, unknown>;
  const finite = (key: string) => typeof probe[key] === "number" && Number.isFinite(probe[key]);
  return (
    Number.isSafeInteger(probe.id) &&
    finite("x") &&
    finite("y") &&
    finite("width") &&
    finite("height") &&
    (probe.width as number) > 0 &&
    (probe.height as number) > 0 &&
    Number.isSafeInteger(probe.clicks) &&
    typeof probe.drag === "boolean" &&
    typeof probe.page === "boolean" &&
    (probe.at === null || finite("at"))
  );
}

/**
 * Moves the window from its drag regions where the webview cannot do it
 * natively (Linux and macOS): a primary press drags it, a double-click does
 * what the platform's title bar does. Windows uses `app-region` instead and
 * never installs this. Returns the uninstaller.
 *
 * On macOS the page never asks to drag on its own: the shell asks it about
 * each press (`answerProbe`), with an id only that press carries, so a late
 * answer can never move the window from a newer press, however close. The
 * answer is never read from the layout when the question arrives, which may
 * be after the page has changed under the press (a banner going away):
 *
 * - The page's own mousedown for the press is the answer. A capture
 *   listener decides, as the press is dispatched, whether it landed on an
 *   empty part of a drag region, and keeps that. The shell's question,
 *   queued at the same moment, may run before or after it; it takes the
 *   kept decision for the same spot and click count that went down no
 *   earlier than the press, or waits up to `PRESS_WAIT_MS` for it. A press
 *   the page never sees (on an iframe, say), or one the shell could not
 *   date, never drags.
 * - An inactive window's first press never reaches the page (WKWebView
 *   declines the first mouse), so there is no mousedown to wait for. The
 *   page reads its layout under the press when the question arrives, and
 *   only if no element entered or left the page since the press went down
 *   (dated on the same wall clock), so the layout is still the one pressed.
 *
 * A moving native drag takes the pointer from the page, so a `mousemove`
 * with the primary button still down means the drag did not take; the shell
 * is asked once more then, for the same press id. (The shell also tries once
 * more on its own first drag event, which covers the inactive window.)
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
  /** Mousedowns no question has claimed yet, oldest first. */
  let seen: SeenPress[] = [];
  /** A question whose press the page has not seen yet. */
  let waiting: {
    probe: DragProbe;
    x: number;
    y: number;
    timer: ReturnType<typeof setTimeout>;
  } | null = null;
  /** An inactive window's press, in case WebKit hands it to the page after all. */
  let skip: { x: number; y: number; until: number } | null = null;
  /** When an element last entered or left the page, on `Date.now()`'s clock. */
  let changedAt = Number.NEGATIVE_INFINITY;
  const drag = (press: number) => {
    void bridge.startDrag(press).catch(() => undefined);
  };
  const approve = (press: number) => {
    drag(press);
    retry = press;
  };
  const near = (a: { x: number; y: number }, b: { x: number; y: number }) =>
    Math.abs(a.x - b.x) <= SAME_SPOT_PX && Math.abs(a.y - b.y) <= SAME_SPOT_PX;
  /*
   * Whether a mousedown is the page's own for the shell's press: the same
   * spot and click count, and it went down no earlier than that press (so it
   * is never an older press's, kept because its question gave up waiting).
   */
  const belongs = (press: SeenPress, probe: DragProbe, spot: { x: number; y: number }) =>
    probe.at !== null &&
    press.at >= probe.at - CLOCK_SLOP_MS &&
    press.clicks === probe.clicks &&
    near(press, spot);
  const stopWaiting = () => {
    if (waiting) clearTimeout(waiting.timer);
    waiting = null;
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
    // macOS: the press is the shell's to drag, once paired (`onPress`).
    if (!macos) void bridge.startDragging().catch(() => undefined);
  };
  /*
   * macOS, capture phase: every primary mousedown, decided as it is
   * dispatched, from the layout it landed on. It answers the question
   * waiting for it, or is kept for the question still on its way.
   */
  const onPress = (event: MouseEvent) => {
    if (event.button !== 0) return;
    const time = Date.now();
    const press: SeenPress = {
      x: event.clientX,
      y: event.clientY,
      clicks: event.detail,
      drag: event.detail === 1 && inDragRegion(event.target),
      at: pressedAt(event, time, view),
      time,
    };
    const skipped = skip;
    skip = null;
    if (skipped && time <= skipped.until && near(press, skipped)) return;
    const asked = waiting;
    stopWaiting();
    if (asked && belongs(press, asked.probe, asked)) {
      if (press.drag && asked.probe.drag) approve(asked.probe.id);
      return;
    }
    // Not the waiting question's press (that one never reached the page,
    // and stays undragged): keep it for its own question.
    seen.push(press);
    if (seen.length > 4) seen.shift();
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
   * macOS: the shell's question about one left mouse-down on the view, in an
   * active or inactive window. An empty part of a drag region drags (in one
   * press, even in an inactive window); a control, or a spot the page
   * changed under before the press could be read, never does.
   */
  const answerProbe = (probe: unknown) => {
    retry = null;
    stopWaiting();
    if (!view || !isProbe(probe)) return;
    const spot = {
      x: (probe.x * view.innerWidth) / probe.width,
      y: (probe.y * view.innerHeight) / probe.height,
    };
    const now = Date.now();
    if (!probe.page) {
      seen = [];
      skip = { ...spot, until: now + PRESS_WAIT_MS };
      if (!probe.drag || probe.at === null) return;
      if (changedAt >= probe.at - CLOCK_SLOP_MS) return;
      if (inDragRegion(doc.elementFromPoint(spot.x, spot.y))) approve(probe.id);
      return;
    }
    seen = seen.filter((press) => now - press.time <= PRESS_KEEP_MS);
    const index = seen.findIndex((press) => belongs(press, probe, spot));
    const press = seen[index];
    if (press) {
      // Anything older is a press no question will claim.
      seen = seen.slice(index + 1);
      if (press.drag && probe.drag) approve(probe.id);
      return;
    }
    waiting = { probe, ...spot, timer: setTimeout(stopWaiting, PRESS_WAIT_MS) };
  };
  const changes =
    macos && typeof MutationObserver !== "undefined"
      ? new MutationObserver((records) => {
          if (records.some(movesLayout)) changedAt = Date.now();
        })
      : null;
  doc.addEventListener("mousedown", onMouseDown);
  if (macos) {
    doc.addEventListener("mousedown", onPress, true);
    doc.addEventListener("mousemove", onMouseMove);
    doc.addEventListener("mouseup", onMouseUp);
    changes?.observe(doc, {
      subtree: true,
      childList: true,
      attributes: true,
      attributeFilter: ["hidden"],
    });
    if (view) view.__reinWindowDragProbe = answerProbe;
  }
  return () => {
    doc.removeEventListener("mousedown", onMouseDown);
    doc.removeEventListener("mousedown", onPress, true);
    doc.removeEventListener("mousemove", onMouseMove);
    doc.removeEventListener("mouseup", onMouseUp);
    changes?.disconnect();
    stopWaiting();
    if (view && view.__reinWindowDragProbe === answerProbe) delete view.__reinWindowDragProbe;
  };
}

declare global {
  interface Window {
    /** The macOS shell's question about a press (`installWindowDrag`, `DragProbe`). */
    __reinWindowDragProbe?: (probe: unknown) => void;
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
