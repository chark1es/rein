/**
 * Priority-ordered router for Tauri native OS drag-and-drop events
 * (`rein://native-drop`, ADR-179).
 *
 * On Windows/WebView2, dragging a folder from Explorer onto the webview often
 * delivers a `Files`-only HTML5 `drop` with a 0-byte typeless `File` placeholder
 * (or no DOM drop at all) and no path string. The desktop shell emits
 * `rein://native-drop` with `{ path, isDir }` metadata from the OS drop target.
 *
 * Routing rules:
 * - An open `"dialog"` target (e.g. Add Project's folder browser) takes
 *   precedence over an underlying `"composer"` target.
 * - Among targets of the same priority, the most recently mounted active target
 *   wins; if it returns `false` (for example, a composer ignores `isDir: false`
 *   file drops so HTML5 `addFiles` attaches genuine files, including 0-byte
 *   files like `.gitkeep`), the drop is NOT swallowed.
 * - Short-window deduplication (`DEDUPE_WINDOW_MS`) prevents double handling
 *   when both Tauri `rein://native-drop` and HTML5 `drop` fire for the same
 *   gesture in either order.
 */

import { type NativeDropEntry, wslShell } from "@/lib/platform/wslShell";

export type NativeDropPriority = "composer" | "dialog";

type NativeDropTarget = {
  id: number;
  priority: NativeDropPriority;
  onDrop: (entries: NativeDropEntry[]) => boolean;
};

const PRIORITY_WEIGHT: Record<NativeDropPriority, number> = {
  composer: 1,
  dialog: 2,
};

const DEDUPE_WINDOW_MS = 250;

let nextTargetId = 1;
const targets: NativeDropTarget[] = [];
let unsubscribeShell: (() => void) | null = null;
let lastDomDropAt = 0;
let lastNativeHandledAt = 0;

function dispatchNativeDrop(entries: NativeDropEntry[]): void {
  if (entries.length === 0) return;
  const now = Date.now();
  // If an HTML5 DOM drop already parsed and handled paths for this gesture,
  // avoid firing a duplicate path insert or folder navigation.
  if (now - lastDomDropAt < DEDUPE_WINDOW_MS) return;

  const ordered = [...targets].sort((a, b) => {
    const byPriority = PRIORITY_WEIGHT[b.priority] - PRIORITY_WEIGHT[a.priority];
    return byPriority !== 0 ? byPriority : b.id - a.id;
  });

  for (const target of ordered) {
    if (target.onDrop(entries)) {
      lastNativeHandledAt = Date.now();
      return;
    }
  }
}

function ensureSubscribed(): void {
  if (unsubscribeShell || targets.length === 0) return;
  const shell = wslShell();
  if (!shell?.onNativeDrop) return;
  unsubscribeShell = shell.onNativeDrop(dispatchNativeDrop);
}

function maybeUnsubscribe(): void {
  if (targets.length > 0 || !unsubscribeShell) return;
  unsubscribeShell();
  unsubscribeShell = null;
}

/**
 * Registers a native OS drop target. Returns an unregister callback.
 * Re-checks `wslShell()` whenever the first target attaches so tests can swap
 * the mock shell cleanly between runs.
 */
export function registerNativeDropTarget(options: {
  priority: NativeDropPriority;
  onDrop: (entries: NativeDropEntry[]) => boolean;
}): () => void {
  const target: NativeDropTarget = {
    id: nextTargetId++,
    priority: options.priority,
    onDrop: options.onDrop,
  };
  targets.push(target);
  ensureSubscribed();
  return () => {
    const index = targets.indexOf(target);
    if (index !== -1) targets.splice(index, 1);
    maybeUnsubscribe();
  };
}

/** Records that an HTML5 DOM drop just handled dropped paths for this gesture. */
export function noteDomPathDropHandled(): void {
  lastDomDropAt = Date.now();
}

/** Whether a native OS drop already claimed a path/folder within the dedupe window. */
export function wasNativeDropHandledRecently(): boolean {
  return Date.now() - lastNativeHandledAt < DEDUPE_WINDOW_MS;
}

/** Test hook to clear registered targets and deduplication timestamps. */
export function resetNativeDropForTests(): void {
  targets.length = 0;
  unsubscribeShell?.();
  unsubscribeShell = null;
  lastDomDropAt = 0;
  lastNativeHandledAt = 0;
}
