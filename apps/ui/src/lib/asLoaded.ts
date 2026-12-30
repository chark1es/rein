/**
 * What storage had for a key when this tab last loaded or wrote it, so that a
 * change by another tab is seen without taking it over (ADR-270).
 */
export function createAsLoaded(readKey: (key: string) => string | null | undefined) {
  const seen = new Map<string, string | null>();
  const read = (key: string) => {
    try {
      return readKey(key) ?? null;
    } catch {
      return null;
    }
  };
  return {
    /** This tab loads or wrote the key now. */
    note: (key: string) => void seen.set(key, read(key)),
    forget: (key: string) => void seen.delete(key),
    /** What was loaded or written as `from` is at `to` now; what was read of `to` is old. */
    follow: (from: string, to: string) => {
      if (seen.delete(from)) seen.set(to, read(to));
      else seen.delete(to);
    },
    last: (key: string) => seen.get(key) ?? "",
    isSame: (key: string) => !seen.has(key) || seen.get(key) === read(key),
  };
}
