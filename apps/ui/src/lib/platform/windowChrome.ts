/**
 * The desktop window's own title bar (ADR-131), as in T3 Code.
 *
 * - **Windows and Linux** (`data-chrome="controls"`): the shell's main window
 *   has no native frame. The app's top rows reach the window's edge, its
 *   headers move the window, and `WindowControls` draws minimize, maximize
 *   and close at the top right.
 * - **macOS** (`data-chrome="inset"`): the native traffic lights stay, inset
 *   over the header row at the top left (the shell's overlay title bar), and
 *   the top-left row keeps room for them except in fullscreen
 *   (`data-fullscreen`), where macOS hides them.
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

function currentEnvironment(): ChromeEnvironment {
  const nav = typeof navigator === "undefined" ? null : navigator;
  return {
    shell: secretShell(),
    platform: nav?.platform ?? "",
    userAgent: nav?.userAgent ?? "",
  };
}

/**
 * Which title bar this page draws, or `null` outside the desktop shell. The
 * phone app's user agent names Linux (Android) too, but `secretShell()` calls
 * that shell "mobile" first.
 */
export function chromeKind(env: ChromeEnvironment = currentEnvironment()): ChromeKind | null {
  if (env.shell !== "desktop") return null;
  if (/^Mac/.test(env.platform) || /Macintosh/.test(env.userAgent)) return "inset";
  if (/^Win/i.test(env.platform) || /Windows/i.test(env.userAgent)) return "controls";
  if (/Linux/i.test(env.platform) || /Linux|X11/.test(env.userAgent)) return "controls";
  return null;
}

/** The main window, as the controls and drag regions need it. */
export type WindowBridge = {
  minimize(): Promise<void>;
  toggleMaximize(): Promise<void>;
  /** Asks the window to close: the shell hides or minimizes it, never quits. */
  close(): Promise<void>;
  isMaximized(): Promise<boolean>;
  isFullscreen(): Promise<boolean>;
  startDragging(): Promise<void>;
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
    // Tauri emits it on every size change: maximize, restore and fullscreen too.
    onResize: (listener) => listenOnShell("tauri://resize", () => listener()),
  };
}

/**
 * Where a press moves the window: the sidebar's top block, the collapsed
 * rail, and the header at the top of every pane (thread, new-thread draft,
 * loading and failed threads, the IDE, pages, the right panel, the full
 * preview, and the phone-style top bar some pages keep on desktop), plus the
 * empty strip above the right panel when it is open beside a thread. The one
 * list of drag regions: components carry no attribute for it, and Tauri's
 * own `data-tauri-drag-region` is never used, so the two never both fire.
 */
export const DRAG_REGIONS = [
  ".q-side-hd",
  ".q-side-rail",
  ".q-th-head",
  ".q-page-head",
  ".q-rp-head",
  ".q-rp-strip",
  ".q-pv-full-bar",
  ".q-ph-nav",
].join(",");

/**
 * Panes with no header of their own (Settings, Welcome, the inbox's start
 * screen, waiting for approval). Under the custom frame quiet.css gives them
 * an empty strip at the top (`--chrome-strip-h`), drawn by the pane element
 * itself: a press on the pane within that strip moves the window. Lower
 * down, the pane's blank space keeps its ordinary press.
 */
export const DRAG_SURFACES = ".q-main";

/** The height of a headerless pane's top strip, as quiet.css sets it. */
function stripHeight(doc: Document): number {
  const view = doc.defaultView;
  if (!view) return 0;
  const value = Number.parseFloat(
    view.getComputedStyle(doc.documentElement).getPropertyValue("--chrome-strip-h"),
  );
  return Number.isFinite(value) && value > 0 ? value : 0;
}

/** What a press inside a drag region still reaches instead of moving the window. */
const INTERACTIVE = [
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
].join(",");

/** Whether something between `target` and its region (both included) takes the press. */
function interactiveWithin(target: Element, region: Element): boolean {
  for (let node: Element | null = target; node; node = node.parentElement) {
    if (node.matches(INTERACTIVE)) return true;
    if (node === region) return false;
  }
  return false;
}

/**
 * Whether a press on `target` at `clientY` lands on an empty part of a drag
 * region, or on a headerless pane's top strip.
 */
export function inDragRegion(target: EventTarget | null, clientY: number): boolean {
  if (!(target instanceof Element)) return false;
  if (target.matches(DRAG_SURFACES)) {
    return clientY - target.getBoundingClientRect().top < stripHeight(target.ownerDocument);
  }
  const region = target.closest(DRAG_REGIONS);
  return region !== null && !interactiveWithin(target, region);
}

/**
 * Moves the window from its drag regions: a primary press drags it, a
 * double-click toggles maximize, as a native title bar does. Returns the
 * uninstaller.
 */
export function installWindowDrag(bridge: WindowBridge, doc: Document = document): () => void {
  const onMouseDown = (event: MouseEvent) => {
    if (event.button !== 0 || event.defaultPrevented) return;
    if (event.detail > 2) return;
    if (!inDragRegion(event.target, event.clientY)) return;
    // No text selection or focus change from a press that moves the window.
    event.preventDefault();
    const step = event.detail === 2 ? bridge.toggleMaximize() : bridge.startDragging();
    void step.catch(() => undefined);
  };
  doc.addEventListener("mousedown", onMouseDown);
  return () => doc.removeEventListener("mousedown", onMouseDown);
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
 * top rows keep the window buttons' room from the first paint, and starts the
 * drag regions (and, on macOS, the fullscreen tracking).
 */
export function bootWindowChrome(): void {
  if (typeof document === "undefined") return;
  const kind = chromeKind();
  if (!kind) return;
  document.documentElement.dataset.chrome = kind;
  const bridge = windowBridge();
  if (!bridge) return;
  installWindowDrag(bridge);
  if (kind === "inset") trackFullscreen(bridge);
}
