import { useEffect } from "react";

/** How many mounted components hold each flag. */
const holders = new Map<string, number>();

/**
 * Marks `<html>` with `data-<name>` while `active` and mounted (several
 * holders share one mark). For a style elsewhere in the app that depends on
 * a part being open: an attribute costs nothing while a reply streams, where
 * a `:has()` on an ancestor of the stream is re-checked on every insertion
 * (hasScope.test.ts, streamRestyle.sweep.test.ts).
 */
export function useRootFlag(name: string, active = true): void {
  useEffect(() => {
    if (!active) return;
    const root = document.documentElement;
    holders.set(name, (holders.get(name) ?? 0) + 1);
    root.setAttribute(`data-${name}`, "");
    return () => {
      const left = (holders.get(name) ?? 1) - 1;
      if (left > 0) {
        holders.set(name, left);
        return;
      }
      holders.delete(name);
      root.removeAttribute(`data-${name}`);
    };
  }, [name, active]);
}
