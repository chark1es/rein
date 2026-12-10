/**
 * The desktop window's own title bar (ADR-131).
 *
 * On Windows the shell's main window has no native frame: the app's top rows
 * reach the window's edge, its headers move the window, and `WindowControls`
 * draws minimize, maximize and close. macOS and Linux keep their native
 * frames, and the phone, web and browser builds have no window to manage.
 * `<html data-chrome="custom">` marks the custom frame for CSS; another
 * platform joins by returning true from `customChrome` (and the shell taking
 * its frame off in `apps/desktop/src-tauri/src/window_chrome.rs`).
 *
 * The view never imports `@tauri-apps/api`: the window plugin's commands go
 * through `tauriInternals()` like every other shell call.
 */

import { secretShell } from "@/lib/platform/secrets";
import { listenOnShell, tauriInternals } from "@/lib/platform/tauri";

/** What `customChrome` reads, passed in by tests. */
export type ChromeEnvironment = {
  shell: "desktop" | "mobile" | "web";
  platform: string;
  userAgent: string;
};

function currentEnvironment(): ChromeEnvironment {
  const nav = typeof navigator === "undefined" ? null : navigator;
  return {
    shell: secretShell(),
    platform: nav?.platform ?? "",
    userAgent: nav?.userAgent ?? "",
  };
}

/** Whether this page draws the window's title bar: the desktop shell on Windows. */
export function customChrome(env: ChromeEnvironment = currentEnvironment()): boolean {
  if (env.shell !== "desktop") return false;
  // Same test as `isApplePlatform`; Linux keeps its window manager's frame.
  if (/Mac|iPhone|iPad/.test(env.platform) || /Linux/i.test(env.platform)) return false;
  return /^Win/i.test(env.platform) || /Windows/i.test(env.userAgent);
}

/** The main window, as the controls and drag regions need it. */
export type WindowBridge = {
  minimize(): Promise<void>;
  toggleMaximize(): Promise<void>;
  /** Asks the window to close: the shell hides or minimizes it, never quits. */
  close(): Promise<void>;
  isMaximized(): Promise<boolean>;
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
    startDragging: () => run("start_dragging"),
    // Tauri emits it on every size change, maximize and restore included.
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
 * Runs once before the first render: marks the custom frame on `<html>`, so
 * headers reserve the controls' room from the first paint, and starts the
 * drag regions.
 */
export function bootWindowChrome(): void {
  if (typeof document === "undefined" || !customChrome()) return;
  document.documentElement.dataset.chrome = "custom";
  const bridge = windowBridge();
  if (bridge) installWindowDrag(bridge);
}
