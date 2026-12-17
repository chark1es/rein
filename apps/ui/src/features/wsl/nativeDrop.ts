import { type NativeDropEntry, wslShell } from "@/lib/platform/wslShell";

// Tauri and WebView2 can report the same gesture in either order. Match the
// target and file name so a quick second drop in another composer still works.
const targets = new Map<string, (entries: NativeDropEntry[]) => void>();
let unsubscribe: (() => void) | undefined;
let last: { id: string; names: string[]; native: boolean; at: number } | undefined;
export const DROP_WINDOW_MS = 250;

export function duplicateDrop(id: string, paths: string[], native = false, record = true): boolean {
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
  if (record) last = { id, names, native, at };
  return false;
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
