/**
 * How long a read started ahead still counts as the page's own first read: a
 * press that ends beside its row opens nothing, and another one may come later.
 */
export const AHEAD_MS = 10_000;
/** Reads kept for a press that may still come. */
const AHEAD_MAX = 5;

/**
 * Reads what somebody is about to open, one at a time, so presses that open
 * nothing do not spend a forge's request limit. While one is on its way only
 * the last one asked for waits.
 */
export class ReadAhead<T> {
  private readonly kept = new Map<string, { at: number; read: Promise<T>; isTaken: boolean }>();
  private running = false;
  private next: Parameters<ReadAhead<T>["start"]> | null = null;

  /** `failed` is told why a read ended that no page took over; the page that did hears it itself. */
  start(key: string, start: () => Promise<T>, failed?: (cause: unknown) => void): void {
    if (this.fresh(key)) return;
    if (this.running) {
      this.next = [key, start, failed];
      return;
    }
    this.running = true;
    const read = start();
    this.kept.delete(key);
    const entry = { at: Date.now(), read, isTaken: false };
    this.kept.set(key, entry);
    for (const oldest of this.kept.keys()) {
      if (this.kept.size <= AHEAD_MAX) break;
      this.kept.delete(oldest);
    }
    const done = () => {
      this.running = false;
      const waiting = this.next;
      this.next = null;
      if (waiting) this.start(...waiting);
    };
    read.then(done, (cause: unknown) => {
      // Nobody asked for it yet: the page reads for itself and words its own error.
      if (this.kept.get(key) === entry) this.kept.delete(key);
      // Also of one that was dropped meanwhile, as when another repository was refused.
      if (!entry.isTaken) failed?.(cause);
      done();
    });
  }

  /** The pointer went away: what waits is not wanted any more. */
  leave(): void {
    this.next = null;
  }

  /** The read for `key`, once, while it is recent enough to stand for a new one. */
  take(key: string): Promise<T> | null {
    if (this.next?.[0] === key) this.next = null;
    const entry = this.fresh(key);
    this.kept.delete(key);
    if (!entry) return null;
    entry.isTaken = true;
    return entry.read;
  }

  /** Something changed: a read from before says nothing about it now. */
  forget(key: string): void {
    this.kept.delete(key);
    if (this.next?.[0] === key) this.next = null;
  }

  clear(): void {
    this.kept.clear();
    this.next = null;
  }

  private fresh(key: string) {
    const entry = this.kept.get(key);
    return entry && Date.now() - entry.at < AHEAD_MS ? entry : null;
  }
}
