/**
 * The desktop window's own title bar (ADR-131), as in T3 Code.
 *
 * - **Windows and Linux** (`data-chrome="controls"`): the shell's main
 *   window has no native frame. The app's top rows reach the window's edge
 *   and `WindowControls` draws minimize, maximize and close at the top
 *   right. A press on a drag region asks the shell to move the window and a
 *   double-click toggles maximize (ADR-137). On Linux that is the window
 *   plugin's `start_dragging`. On Windows it is the system's own move from
 *   the caption (the shell's `window_start_drag` sends the window
 *   `WM_NCLBUTTONDOWN` on `HTCAPTION`), for the press the page numbered and
 *   only while that press is the newest and still held (`dragPress`), so
 *   Aero snap, shake and dragging out of maximize all work. That move
 *   follows the mouse and a pen, not a finger, so a finger drag is the
 *   page's: it sends the shell the finger's offset and the shell moves the
 *   window (`followTouch`). A right-click
 *   there opens the window's system menu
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

import { isConversationWindow } from "@/lib/platform/conversationWindow";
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
  // A window that shows one conversation keeps the system's title bar.
  if (!platform || isConversationWindow()) return null;
  return platform === "macos" ? "inset" : "controls";
}

/**
 * Windows: one primary press as the page numbers it: `page` is a random id
 * drawn when the page loads, `seq` counts its primary pointer-downs from 1.
 */
export type PressNumber = { page: number; seq: number };

/** A numbered press and when it went down, on `Date.now()`'s clock. */
export type NumberedPress = PressNumber & { pressedAt: number };

/** The main window, as the controls and drag regions need it. */
export type WindowBridge = {
  minimize(): Promise<void>;
  toggleMaximize(): Promise<void>;
  /** Asks the window to close: the shell hides or minimizes it, never quits. */
  close(): Promise<void>;
  isMaximized(): Promise<boolean>;
  isFullscreen(): Promise<boolean>;
  /** Linux: drag from the press being handled (the window plugin's `start_dragging`). */
  startDragging(): Promise<void>;
  /**
   * Windows: the shell hands the press the page numbered `press` to the
   * system's caption move, if it is still the newest press the page has told
   * of, not released and still held (ADR-137).
   */
  dragPress(press: NumberedPress): Promise<void>;
  /**
   * Windows, a finger: the shell moves the window with the touch the page
   * numbered `press` (the system's caption move follows no finger, ADR-137),
   * for as long as it is the newest press and not lifted.
   */
  touchDrag(press: NumberedPress): Promise<void>;
  /**
   * Windows, a finger: the touch `press` is now `x`, `y` physical pixels from
   * where it went down, so the shell puts the window that far from where it was.
   */
  touchMove(press: PressNumber, x: number, y: number): Promise<void>;
  /**
   * Windows, a finger: the touch `press` has ended, once. `last` is its
   * final offset, which moves the window as `touchMove` does; `null` moves
   * nothing (a cancel, or a tap that never left the slop). Either way the
   * shell stops following it.
   */
  touchEnd(press: PressNumber, last: { x: number; y: number } | null): Promise<void>;
  /** Windows: tells the shell the page's press `press` went down (`down`) or was released. */
  reportPress(press: PressNumber, down: boolean): Promise<void>;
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
  return {
    minimize: () => run("minimize"),
    toggleMaximize: () => run("toggle_maximize"),
    close: () => run("close"),
    isMaximized: () => shell.invoke<boolean>("plugin:window|is_maximized"),
    isFullscreen: () => shell.invoke<boolean>("plugin:window|is_fullscreen"),
    startDragging: () => run("start_dragging"),
    // tao's Windows drag posts a bad pointer position and never checks the
    // press (ADR-137), so Windows drags through the shell's own command.
    dragPress: async ({ page, seq, pressedAt }) => {
      await shell.invoke("window_start_drag", { pressedAt, page, seq });
    },
    touchDrag: async ({ page, seq, pressedAt }) => {
      await shell.invoke("window_start_drag", { pressedAt, page, seq, touch: true });
    },
    touchMove: async ({ page, seq }, x, y) => {
      await shell.invoke("window_touch_move", { page, seq, x, y });
    },
    touchEnd: async ({ page, seq }, last) => {
      const end = last ? "lift" : "cancel";
      await shell.invoke("window_touch_move", { page, seq, x: last?.x ?? 0, y: last?.y ?? 0, end });
    },
    reportPress: async ({ page, seq }, down) => {
      await shell.invoke("window_press", { page, seq, down });
    },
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
 * (the demo or connection banner) pushes those headers down, so its empty
 * parts drag too; its buttons and the connection details it can open keep
 * their presses. The new-device notice floats over the pane instead
 * (`.q-notice-float`) and is not a drag region. The one list of drag regions: components carry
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

/** The oldest a press may be, in ms, when the page asks the shell to drag from it. */
const PRESS_AGE_LIMIT_MS = 1000;

/**
 * When `event` went down, on `Date.now()`'s clock: now less its age on the
 * page's own monotonic clock. WebKit stamps a mouse event with the native
 * press's time (`NSEvent.timestamp`), so on macOS this is the time the shell
 * reads for the same press. `null` if the stamp makes no sense.
 */
function pressedAt(event: Event, view: Window | null): number | null {
  if (!view) return null;
  const age = view.performance.now() - event.timeStamp;
  return Number.isFinite(age) && age >= 0 && age <= PRESS_AGE_LIMIT_MS ? Date.now() - age : null;
}

/**
 * Windows: how long, in ms by the events' own time stamps, the page keeps
 * telling the shell of every primary press and release after a mouse or pen
 * press it asked to drag from (`requested`). The shell drags from no press
 * older than half this (`PAGE_PRESS_MAX_AGE_MS` in the shell's
 * `title_bar.rs`), so it hears of every press that comes after one it may
 * still drag. A finger's drag arms no window: instead the one primary press
 * after a finger always goes, whatever its age. Otherwise presses cost no
 * IPC.
 */
export const PRESS_REPORT_MS = 1000;

/** The page's presses, numbered (Windows, `numberPresses`). */
type PressLog = {
  /**
   * The number of the press whose mousedown `event` is, once; `null` for a
   * mousedown that is not the compatibility mousedown of the newest primary
   * pointer-down (a primary button pressed while another button is held,
   * whose pointer-down never fires).
   */
  claim(event: MouseEvent): PressNumber | null;
  /** The page asked to drag from the press of `event`: report for `PRESS_REPORT_MS` from it. */
  requested(event: Event): void;
  /**
   * The number of the touch whose pointer-down `event` is, while it is the
   * newest primary press and down (`null` otherwise), and from then on its
   * end goes to `onEnd`, once: its pointer-up (`lift`) or a cancel (`null`),
   * however long it is held; the page reports no release for it. The next
   * primary press goes to the shell whatever its age, which ends the
   * finger's drag there.
   */
  follow(event: PointerEvent, onEnd: (lift: PointerEvent | null) => void): PressNumber | null;
  /** Whether `press` is still the newest primary press. */
  current(press: PressNumber): boolean;
  stop(): void;
};

/** A random id for this page load, so a reloaded page's numbers never mix with the old one's. */
function pageId(view: Window | null): number {
  const values = new Uint32Array(1);
  (view?.crypto ?? globalThis.crypto).getRandomValues(values);
  return values[0] ?? 0;
}

/**
 * Windows: numbers the page's primary presses (ADR-137). Every primary
 * pointer-down counts, in the capture phase, before anything in the page
 * can stop it: only the primary pointer's (`isPrimary`, the first finger of
 * a touch), tracked by its `pointerId`, so a second finger never bumps the
 * count and its lift never reads as the first finger's release. After a
 * press the page asks to drag from, every primary press and release (or
 * cancel) within `PRESS_REPORT_MS` of it goes to the shell, by the events'
 * own time stamps, so one the page dispatches late still goes. The shell
 * drags only if the named press is still the newest it has heard of, not
 * released.
 */
function numberPresses(bridge: WindowBridge, doc: Document): PressLog {
  const page = pageId(doc.defaultView);
  let seq = 0;
  /** The pointer whose press `seq` is, and whether that press is still down. */
  let pointer: number | null = null;
  let held = false;
  /** The newest primary pointer-down. */
  let lastDown: PointerEvent | null = null;
  /** Who tells the shell of the held press's end instead (a finger moving the window). */
  let follower: ((lift: PointerEvent | null) => void) | null = null;
  /** The newest press is a finger the page followed: the next press always goes to the shell. */
  let followed = false;
  /**
   * The newest primary pointer-down, waiting for its compatibility
   * mousedown, which Chromium dispatches right after it from the same input
   * (same button, same spot). The next mousedown of any button uses it up,
   * and so does anything else the pointer does first, so a later mousedown
   * can never take an earlier press's number.
   */
  let pairing: { seq: number; x: number; y: number } | null = null;
  /** The last mousedown and the press it was paired with, for `claim`. */
  let paired: { event: MouseEvent; press: PressNumber | null } | null = null;
  let reportUntil = Number.NEGATIVE_INFINITY;
  const report = (event: Event, down: boolean, always = false) => {
    if (!always && event.timeStamp > reportUntil) return;
    void bridge.reportPress({ page, seq }, down).catch(() => undefined);
  };
  const release = (event: Event, lift: PointerEvent | null) => {
    pairing = null;
    if (!held) return;
    held = false;
    const onEnd = follower;
    follower = null;
    if (onEnd) onEnd(lift);
    else report(event, false);
  };
  /**
   * A newer primary press, a mouse's, a pen's or another touch's, ends a
   * finger's drag, lifted or not: the shell hears of this press however
   * late it comes, and from then on ignores everything of that finger's
   * (`current` turns false, so the page sends nothing more of it either).
   * `pairable` is false for a chorded press, whose mousedown has no
   * pointer-down of its own and so never asks to drag.
   */
  const press = (event: PointerEvent, pairable: boolean) => {
    const afterFinger = followed;
    followed = false;
    follower = null;
    seq += 1;
    pointer = event.pointerId;
    held = true;
    lastDown = event;
    if (pairable) pairing = { seq, x: event.clientX, y: event.clientY };
    report(event, true, afterFinger);
  };
  const onDown = (event: PointerEvent) => {
    if (!event.isPrimary) return;
    pairing = null;
    if (event.button !== 0) return;
    // A touch's mousedown, if any, comes only after it lifts.
    press(event, event.pointerType !== "touch");
  };
  const onUp = (event: PointerEvent) => {
    // Up or cancel ends the pointer's press whatever its button reads (a
    // mouse's pointerup comes with its last button).
    if (event.pointerId !== pointer) return;
    release(event, event.type === "pointerup" ? event : null);
  };
  const onMove = (event: PointerEvent) => {
    // A button pressed or let go while another stays down: a chorded
    // pointermove (Chromium sends no pointer-down or pointer-up for it).
    if (event.button < 0) return;
    if (event.button === 0 && event.buttons & 1) {
      // The primary button pressed while another is held: still a newer
      // primary press (it ends a finger's drag, as a pointer-down would),
      // unless it is the press already held.
      pairing = null;
      if (event.isPrimary && !(held && event.pointerId === pointer)) press(event, false);
      return;
    }
    if (event.pointerId !== pointer) return;
    pairing = null;
    // The primary one let go is the press's real release.
    if (event.button === 0) release(event, event);
  };
  /** Pairs every mousedown, in the capture phase, before the page can stop it. */
  const onMouseDown = (event: MouseEvent) => {
    const candidate = pairing;
    pairing = null;
    const matches =
      candidate !== null &&
      event.button === 0 &&
      held &&
      candidate.seq === seq &&
      Math.abs(event.clientX - candidate.x) <= 1 &&
      Math.abs(event.clientY - candidate.y) <= 1;
    paired = { event, press: matches ? { page, seq } : null };
  };
  doc.addEventListener("pointerdown", onDown, true);
  doc.addEventListener("pointerup", onUp, true);
  doc.addEventListener("pointercancel", onUp, true);
  doc.addEventListener("pointermove", onMove, true);
  doc.addEventListener("mousedown", onMouseDown, true);
  return {
    claim(event) {
      if (paired?.event !== event) return null;
      const { press } = paired;
      paired = null;
      return press;
    },
    requested(event) {
      reportUntil = Math.max(reportUntil, event.timeStamp + PRESS_REPORT_MS);
    },
    follow(event, onEnd) {
      if (event !== lastDown || !held || event.pointerType !== "touch") return null;
      follower = onEnd;
      followed = true;
      return { page, seq };
    },
    current(press) {
      return press.page === page && press.seq === seq;
    },
    stop() {
      doc.removeEventListener("pointerdown", onDown, true);
      doc.removeEventListener("pointerup", onUp, true);
      doc.removeEventListener("pointercancel", onUp, true);
      doc.removeEventListener("pointermove", onMove, true);
      doc.removeEventListener("mousedown", onMouseDown, true);
    },
  };
}

/** How far, in CSS pixels, a finger moves before the window follows it, so a tap never nudges it. */
export const TOUCH_SLOP_PX = 4;

/**
 * Windows: a finger on an empty part of a drag region moves the window
 * (ADR-137). Chromium sends no mousedown while a finger drags (a tap's comes
 * only after it lifts), and the system's caption move follows the mouse, not
 * a finger, so the page drives this one. The primary touch's pointer-down
 * (numbered by `presses`) asks once (`touchDrag`); each move past
 * `TOUCH_SLOP_PX` then sends how far the finger is from where it went down,
 * in physical pixels, one call at a time with only the newest offset
 * waiting, the first after the request has resolved. The offset adds up
 * each move's own distance (`screenX`/`screenY`) times the
 * `devicePixelRatio` at that move, so it stays right when the window
 * crosses onto a monitor with another scale. The shell moves the window by
 * it, inside that call, from where it was when the finger went down.
 *
 * Each finger is one gesture, and the shell hears it end exactly once: a
 * lift sends its last offset with the end (`touchEnd`), as soon as the
 * request has resolved, without waiting for a move still on its way; a
 * cancel ends it at once and moves nothing; a newer primary press ends it
 * first, lifted or not, because the page reports that press whatever its
 * age (`PressLog.follow`) and then sends nothing more of the finger. The
 * shell ignores anything of a finger after its end.
 * Drag regions take no browser panning (`touch-action: none`,
 * `addTouchDragStyle`), or the browser would cancel the touch to scroll.
 * Returns the uninstaller.
 */
function followTouch(bridge: WindowBridge, doc: Document, presses: PressLog): () => void {
  const view = doc.defaultView;
  type Gesture = {
    press: PressNumber;
    pointerId: number;
    /** Where the finger went down and where it last was, in CSS pixels on the screen. */
    downX: number;
    downY: number;
    lastX: number;
    lastY: number;
    /** How far the finger is from where it went down, in physical pixels. */
    x: number;
    y: number;
    /** Past the slop: the window follows from here on. */
    moving: boolean;
    /** The request has resolved: the shell follows this finger, if it took it. */
    ready: boolean;
    /** A move is on its way to the shell. */
    busy: boolean;
    /** An offset the shell has not been sent yet. */
    waiting: boolean;
    /** How the finger ended, once it has. */
    end: "lift" | "cancel" | null;
    /** Its end has gone to the shell: nothing more of it goes. */
    closed: boolean;
  };
  let active: Gesture | null = null;
  /** Sends the gesture's next call, if it may go now. */
  const pump = (gesture: Gesture) => {
    if (gesture.closed) return;
    // A newer press has ended it, in the shell too.
    if (!presses.current(gesture.press)) {
      gesture.closed = true;
      return;
    }
    if (gesture.end === "cancel" || (gesture.end === "lift" && gesture.ready)) {
      gesture.closed = true;
      const last = gesture.end === "lift" && gesture.moving ? { x: gesture.x, y: gesture.y } : null;
      void bridge.touchEnd(gesture.press, last).catch(() => undefined);
      return;
    }
    if (!gesture.ready || gesture.busy || !gesture.waiting) return;
    gesture.waiting = false;
    gesture.busy = true;
    void bridge
      .touchMove(gesture.press, gesture.x, gesture.y)
      .catch(() => undefined)
      .finally(() => {
        gesture.busy = false;
        pump(gesture);
      });
  };
  /** Adds the finger's move to its offset. */
  const track = (gesture: Gesture, event: PointerEvent) => {
    if (event.screenX === gesture.lastX && event.screenY === gesture.lastY) return;
    const scale = view?.devicePixelRatio || 1;
    gesture.x += (event.screenX - gesture.lastX) * scale;
    gesture.y += (event.screenY - gesture.lastY) * scale;
    gesture.lastX = event.screenX;
    gesture.lastY = event.screenY;
    if (
      !gesture.moving &&
      Math.hypot(event.screenX - gesture.downX, event.screenY - gesture.downY) < TOUCH_SLOP_PX
    ) {
      return;
    }
    gesture.moving = true;
    gesture.waiting = true;
  };
  const end = (gesture: Gesture, lift: PointerEvent | null) => {
    if (active === gesture) active = null;
    if (lift?.pointerId === gesture.pointerId) track(gesture, lift);
    gesture.end = lift ? "lift" : "cancel";
    gesture.waiting = false;
    pump(gesture);
  };
  const onDown = (event: PointerEvent) => {
    if (event.pointerType !== "touch" || event.button !== 0 || event.defaultPrevented) return;
    if (!inDragRegion(event.target)) return;
    const at = pressedAt(event, view);
    if (at === null) return;
    const press = presses.follow(event, (lift) => end(gesture, lift));
    if (!press) return;
    const gesture: Gesture = {
      press,
      pointerId: event.pointerId,
      downX: event.screenX,
      downY: event.screenY,
      lastX: event.screenX,
      lastY: event.screenY,
      x: 0,
      y: 0,
      moving: false,
      ready: false,
      busy: false,
      waiting: false,
      end: null,
      closed: false,
    };
    active = gesture;
    void bridge
      .touchDrag({ ...press, pressedAt: at })
      .catch(() => undefined)
      .finally(() => {
        gesture.ready = true;
        pump(gesture);
      });
  };
  const onMove = (event: PointerEvent) => {
    const gesture = active;
    if (!gesture || event.pointerId !== gesture.pointerId) return;
    track(gesture, event);
    pump(gesture);
  };
  // Bubbling, so a control that cancels its own pointer-down keeps it.
  doc.addEventListener("pointerdown", onDown);
  doc.addEventListener("pointermove", onMove, true);
  return () => {
    doc.removeEventListener("pointerdown", onDown);
    doc.removeEventListener("pointermove", onMove, true);
  };
}

/**
 * Windows: drag regions take no browser panning or zooming from a finger
 * (`touch-action: none`), so a finger drag on one stays the page's to
 * follow (`followTouch`) instead of being cancelled for a scroll. Built from
 * `DRAG_REGIONS`, the one list. Returns the remover.
 */
export function addTouchDragStyle(doc: Document = document): () => void {
  const style = doc.createElement("style");
  style.dataset.touchDrag = "";
  // i18n-ignore-next-line: a stylesheet rule, never text a person reads
  style.textContent = `:is(${DRAG_REGIONS}) { touch-action: none; }`;
  doc.head.append(style);
  return () => style.remove();
}

/**
 * Moves the window from its drag regions: a primary press drags it, a
 * double-click does what the platform's title bar does (Windows and Linux
 * toggle maximize on the second press; macOS asks the shell on the second
 * release, and only if the pointer has not moved, as Tauri's own drag
 * script does there). Returns the uninstaller.
 *
 * On Windows and Linux the press asks the shell to drag once, as it
 * bubbles. Linux: GTK's move drag from the pointer (`startDragging`).
 * Windows: the system's caption move from the press the page names by its
 * number (`dragPress`, `numberPresses`), only if it is still the newest
 * press and still held when the window gets to it, so a quick click
 * released before then moves nothing, even while a newer press is held. A
 * finger asks from its pointer-down instead, and the page moves the window
 * with it (`followTouch`).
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
  platform: WindowPlatform,
  doc: Document = document,
): () => void {
  const macos = platform === "macos";
  const view = doc.defaultView;
  const presses = platform === "windows" ? numberPresses(bridge, doc) : null;
  const stopTouch = presses ? followTouch(bridge, doc, presses) : null;
  let secondPress: { x: number; y: number } | null = null;
  const onMouseDown = (event: MouseEvent) => {
    if (event.button !== 0 || event.defaultPrevented) return;
    if (!inDragRegion(event.target)) return;
    // No text selection or focus change from a press that moves the window.
    event.preventDefault();
    // Only a double-click's second press is the title bar's double-click;
    // any other press drags, a triple-click's third one included, as on a
    // native title bar.
    if (event.detail === 2) {
      if (macos) {
        secondPress = { x: event.clientX, y: event.clientY };
        return;
      }
      void bridge.toggleMaximize().catch(() => undefined);
      return;
    }
    if (presses) {
      const press = presses.claim(event);
      const at = pressedAt(event, view);
      if (press && at !== null) {
        presses.requested(event);
        void bridge.dragPress({ ...press, pressedAt: at }).catch(() => undefined);
      }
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
    stopTouch?.();
    presses?.stop();
  };
}

/**
 * Windows: a right-click on an empty part of a drag region opens the
 * window's system menu where it landed, as a right-click on a native title
 * bar does, instead of the webview's own context menu. The spot goes to the
 * shell in physical pixels (CSS pixels times `devicePixelRatio`, which
 * counts the zoom too). Only a right-click: a context menu asked for from
 * the keyboard (Shift+F10, the menu key) has no spot on the title bar and
 * reads 0, 0, so it stays the page's. Returns the uninstaller.
 */
export function installSystemMenu(bridge: WindowBridge, doc: Document = document): () => void {
  const onContextMenu = (event: MouseEvent) => {
    if (event.button !== 2 || event.defaultPrevented || !inDragRegion(event.target)) return;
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
  installWindowDrag(bridge, platform);
  if (platform === "windows") {
    installSystemMenu(bridge);
    addTouchDragStyle();
  }
  if (platform === "macos") {
    addLightsRoom();
    trackFullscreen(bridge);
  }
}
