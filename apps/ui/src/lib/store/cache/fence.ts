import type {
  CacheBackend,
  CacheChange,
  CacheRow,
  CacheStoreName,
  GenerationRow,
  StoredRow,
} from "./backend";

/** Where a database keeps its generation; no other row of these stores has this key. */
const GENERATION = "generation";
/** Where it keeps one computer's, by what names it: a target or a host key. */
const scopeKey = (name: string): string => `${GENERATION}\n${name}`;

function newGeneration(): string {
  return typeof crypto !== "undefined" && typeof crypto.randomUUID === "function"
    ? crypto.randomUUID()
    : `${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}`;
}

function generationIn(rows: readonly CacheRow[], key: string): string | null {
  return (rows.find((row) => row.key === key) as GenerationRow | undefined)?.id ?? null;
}

export function isGeneration(row: { key: string }): boolean {
  return row.key === GENERATION || row.key.startsWith(scopeKey(""));
}

/**
 * Lets a sign-out win over every write to one database, whichever tab makes it
 * and whenever it lands (ADR-297). Signing out empties the database and names a
 * new generation in the same transaction, and every write checks, inside its
 * own transaction, that the generation is still the one this tab knew.
 *
 * One computer can have a generation of its own beside it: forgetting that
 * computer names a new one the same way, and stops only the writes for it.
 */
export class Fence {
  /** The generation this tab writes to, once read; null before the first sign-out. */
  private id: string | null | undefined;
  /** The same for each computer this tab reached. */
  private readonly scopes = new Map<string, string | null>();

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

  /** Reads the generations of a computer, once: when this tab reached it. */
  async openScopes(names: readonly string[]): Promise<void> {
    if (names.every((name) => this.scopes.has(name))) return;
    const rows = await this.backend.getAll<GenerationRow>(this.store);
    for (const name of names) {
      if (!this.scopes.has(name)) this.scopes.set(name, generationIn(rows, scopeKey(name)));
    }
  }

  /**
   * Whether a write for the computer `names` name may land, by the rows read in
   * its own transaction: nobody signed out or forgot it since.
   */
  allows(rows: readonly CacheRow[], names: readonly string[]): boolean {
    return (
      this.id !== undefined &&
      generationIn(rows, GENERATION) === this.id &&
      names.every(
        (name) =>
          this.scopes.has(name) && generationIn(rows, scopeKey(name)) === this.scopes.get(name),
      )
    );
  }

  /**
   * Forgets computers: deletes the rows `decide` names, and gives each computer
   * a new generation in the same transaction. This tab goes on with that one.
   */
  async forget(
    decide: (rows: readonly CacheRow[]) => Pick<CacheChange, "drop"> & { names: readonly string[] },
  ): Promise<void> {
    let renewed = new Map<string, string>();
    await this.backend.change(this.store, (rows) => {
      const { names, drop = [] } = decide(rows);
      renewed = new Map(names.map((name) => [name, newGeneration()]));
      if (renewed.size === 0 && drop.length === 0) return null;
      const put = [...renewed].map(([name, id]) => {
        const row: GenerationRow = { key: scopeKey(name), id };
        return { store: this.store, row };
      });
      return { put, drop };
    });
    for (const [name, id] of renewed) this.scopes.set(name, id);
  }

  /** Empties the database; this tab goes on with the new generation. */
  async reset(): Promise<void> {
    const id = newGeneration();
    await this.backend.reset(this.store, { key: GENERATION, id });
    this.id = id;
    for (const name of this.scopes.keys()) this.scopes.set(name, null);
  }
}
