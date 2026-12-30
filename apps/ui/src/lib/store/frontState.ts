/**
 * State of the computer in front, for a setting or a dialog that is only shown for
 * that one: each computer has its own, so another one coming to the front never shows
 * what the last one said, and its late answer lands with it (ADR-321).
 *
 * A page that reads it when it mounts reads again for another {@link frontOwner}.
 */
import { dropWithOwner, frontOwner, isRetired } from "./pageOwner";

export function createFrontState<T extends object>(initial: T) {
  const states = new Map<string, T>();
  dropWithOwner(states);
  const listeners = new Set<() => void>();
  /** The state of the computer in front now, whichever is there later: for what waits. */
  const here = () => {
    const owner = frontOwner();
    const read = (): T => states.get(owner) ?? initial;
    return {
      read,
      update(patch: Partial<T>): void {
        if (isRetired(owner)) return;
        states.set(owner, { ...read(), ...patch });
        for (const listener of [...listeners]) listener();
      },
    };
  };
  return {
    here,
    read: (): T => here().read(),
    subscribe(listener: () => void): () => void {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    /** Back to the start; for tests. */
    reset(patch: Partial<T> = {}): void {
      states.clear();
      here().update(patch);
    },
  };
}
