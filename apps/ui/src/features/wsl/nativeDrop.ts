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

// When native arrives first, only discard directory placeholders. The same
// gesture can also contain genuine empty files that still need attaching.
export function withoutNativeFolders(id: string, files: File[]) {
  if (!last?.native || last.id !== id || Date.now() - last.at >= DROP_WINDOW_MS) return files;
  const names = [...last.names];
  const remaining = files.filter((file) => {
    const index = names.indexOf(file.name);
    if (index === -1) return true;
    names.splice(index, 1);
    return false;
  });
  if (remaining.length !== files.length) last = undefined;
  return remaining;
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
