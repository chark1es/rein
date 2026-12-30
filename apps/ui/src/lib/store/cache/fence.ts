import type { CacheBackend, CacheStoreName, GenerationRow, StoredRow } from "./backend";

/** Where a database keeps its generation; no other row of these stores has this key. */
const GENERATION = "generation";

function newGeneration(): string {
  return typeof crypto !== "undefined" && typeof crypto.randomUUID === "function"
    ? crypto.randomUUID()
    : `${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}`;
}

export function isGeneration(row: { key: string }): boolean {
  return row.key === GENERATION;
}

/**
 * Lets a sign-out win over every write to one database, whichever tab makes it
 * and whenever it lands (ADR-297). Signing out empties the database and names a
 * new generation in the same transaction, and every write checks, inside its
 * own transaction, that the generation is still the one this tab knew.
 */
export class Fence {
  /** The generation this tab writes to, once read; null before the first sign-out. */
  private id: string | null | undefined;

  constructor(
    private readonly backend: CacheBackend,
    /** The store that keeps the generation, beside its own rows. */
    private readonly store: CacheStoreName,
  ) {}

  /** Reads the generation, once: before anything a later write is made from. */
  async open(): Promise<void> {
    if (this.id !== undefined) return;
    const row = await this.backend.get<GenerationRow>(this.store, GENERATION);
    this.id = row?.id ?? null;
  }

  /** Writes all of `rows` or none; false when the database was emptied since. */
  async write(rows: readonly StoredRow[]): Promise<boolean> {
    if (this.id === undefined) return false;
    return this.backend.putWhile({ store: this.store, key: GENERATION, id: this.id }, rows);
  }

  /** Empties the database; this tab goes on with the new generation. */
  async reset(): Promise<void> {
    const id = newGeneration();
    await this.backend.reset(this.store, { key: GENERATION, id });
    this.id = id;
  }
}
