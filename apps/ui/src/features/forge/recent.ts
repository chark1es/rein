/** A map that keeps the `max` entries used last, so what a page remembers stays bounded. */
export class Recent<V> {
  private readonly entries = new Map<string, V>();

  constructor(private readonly max: number) {}

  get(key: string): V | undefined {
    const value = this.entries.get(key);
    if (value !== undefined) this.set(key, value);
    return value;
  }

  set(key: string, value: V): void {
    this.entries.delete(key);
    this.entries.set(key, value);
    for (const oldest of this.entries.keys()) {
      if (this.entries.size <= this.max) break;
      this.entries.delete(oldest);
    }
  }

  delete(key: string): void {
    this.entries.delete(key);
  }

  /** Drops every entry whose key `gone` names. */
  drop(gone: (key: string) => boolean): void {
    for (const key of [...this.entries.keys()]) if (gone(key)) this.entries.delete(key);
  }

  clear(): void {
    this.entries.clear();
  }

  /** Every entry, the one used last first. */
  newest(): [string, V][] {
    return [...this.entries].reverse();
  }
}
