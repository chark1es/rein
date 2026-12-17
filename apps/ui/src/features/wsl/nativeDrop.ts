import { type NativeDropEntry, wslShell } from "@/lib/platform/wslShell";

// Tauri and WebView2 can report the same gesture in either order. Match the
// target and file name so a quick second drop in another composer still works.
const targets = new Map<string, (entries: NativeDropEntry[]) => void>();
let unsubscribe: (() => void) | undefined;
let last: { id: string; names: string[]; native: boolean; at: number } | undefined;
export const DROP_WINDOW_MS = 250;

export function duplicateDrop(id: string, paths: string[], native = false): boolean {
  const names = paths.map((path) => path.split(/[\\/]/).pop() ?? "");
  const at = Date.now();
  if (
    last &&
    last.id === id &&
    last.native !== native &&
    at - last.at < DROP_WINDOW_MS &&
    last.names.some((name) => names.includes(name))
  ) {
    last = undefined;
    return true;
  }
  last = { id, names, native, at };
  return false;
}

// Wry can replace WebView2's drop target entirely. Pair the two reports
// within one composer, then use File objects when present and paths for the
// remaining entries. A lone report is complete after the pairing window.
export function composerDrops(insert: (paths: string[]) => void, attach: (files: File[]) => void) {
  type Report = { native: NativeDropEntry[]; files: File[]; timer?: ReturnType<typeof setTimeout> };
  const pending = new Set<Report>();
  function finish(report: Report) {
    pending.delete(report);
    clearTimeout(report.timer);
    const files = [...report.files];
    const paths = [];
    for (const entry of report.native) {
      const index = files.findIndex((file) => file.name === entry.path.split(/[\\/]/).pop());
      if (entry.isDir || index < 0) paths.push(entry.path);
      if (entry.isDir && index >= 0) files.splice(index, 1);
    }
    if (paths.length) insert(paths);
    if (files.length) attach(files);
  }
  function receive(native: NativeDropEntry[], files: File[]) {
    const match = [...pending].find((report) =>
      (native.length ? native : report.native).some((entry) =>
        (files.length ? files : report.files).some(
          (file) => file.name === entry.path.split(/[\\/]/).pop(),
        ),
      ),
    );
    if (match) {
      if (native.length) match.native = native;
      else match.files = files;
      finish(match);
    } else {
      const report: Report = { native, files };
      pending.add(report);
      report.timer = setTimeout(() => finish(report), DROP_WINDOW_MS);
    }
  }
  return {
    native: (entries: NativeDropEntry[]) => receive(entries, []),
    files: (files: File[]) => receive([], files),
    dispose() {
      for (const report of pending) clearTimeout(report.timer);
      pending.clear();
    },
  };
}

export function registerNativeDropTarget(id: string, onDrop: (entries: NativeDropEntry[]) => void) {
  targets.set(id, onDrop);
  unsubscribe ??= wslShell()?.onNativeDrop?.((paths, entries) => {
    const first = entries?.[0];
    const id =
      first?.x !== undefined && first?.y !== undefined
        ? document
            .elementFromPoint(first.x / window.devicePixelRatio, first.y / window.devicePixelRatio)
            ?.closest<HTMLElement>("[data-wsl-drop]")?.dataset.wslDrop
        : [...targets.keys()].at(-1);
    if (id) targets.get(id)?.(entries ?? paths.map((path) => ({ path, isDir: true })));
  });
  return () => {
    targets.delete(id);
    if (last?.id === id) last = undefined;
    if (!targets.size) {
      unsubscribe?.();
      unsubscribe = undefined;
    }
  };
}
