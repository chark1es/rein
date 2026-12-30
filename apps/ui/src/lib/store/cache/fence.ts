import type {
  CacheBackend,
  CacheChange,
  CacheRow,
  CacheStoreName,
  GenerationRow,
  ReadRows,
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

function rowIn(rows: readonly CacheRow[], key: string): GenerationRow | undefined {
  return rows.find((row) => row.key === key) as GenerationRow | undefined;
}
const generationIn = (rows: readonly CacheRow[], key: string) => rowIn(rows, key)?.id ?? null;
/** What no row ever has: a write that brings it never lands. */
const ENDED = "";

export function isGeneration(row: { key: string }): boolean {
  return row.key === GENERATION || row.key.startsWith(scopeKey(""));
}

/** The generations of a database and of one computer in it, by the rows that keep them. */
export type Generations = ReadonlyMap<string, string | null>;

/**
 * Leave to write for one computer: the generations as they were when this tab
 * reached it. A write that brings it lands only while they are the same, so
 * whatever was forgotten since stays forgotten, in this tab or another.
 */
export type Pass = () => Promise<Generations>;

/** When a pass was asked for, and whether this is not the first try to take it. */
export type Began = { at: number; isRepeat: boolean };

/**
 * Whether something asked for `at` that time came after what `began` did. A first
 * try comes right after its hello. One made again can come much later, with a
 * removal in between, so there the same millisecond counts as after.
 */
export function isSince(began: Began, at: number | undefined): boolean {
  return at !== undefined && (began.isRepeat ? at >= began.at : at > began.at);
}

/**
 * A pass taken now. Only a read that fails is made again, when the pass is used;
 * it still is the pass of its own moment, and `take` is told which that was.
 */
export function passOf(take: (began: Began) => Promise<Generations>): Pass {
  const at = Date.now();
  let isRepeat = false;
  let taken: Promise<Generations> | null = null;
  const pass: Pass = () => {
    taken ??= take({ at, isRepeat }).catch((error: unknown) => {
      taken = null;
      isRepeat = true;
      throw error;
    });
    return taken;
  };
  void pass().catch(() => undefined);
  return pass;
}

/** Whether a write may land, by the rows read in its own transaction. */
export function allows(rows: readonly CacheRow[], generations: Generations): boolean {
  return [...generations].every(([key, id]) => generationIn(rows, key) === id);
}

/**
 * Lets a sign-out, and a computer removed here, win over every write to one
 * database, whichever tab makes it and whenever it lands (ADR-297, ADR-309).
 * Forgetting deletes and names a new generation in one transaction: one for the
 * whole database, and one for each target and saved host. Every write checks
 * the generations of its {@link Pass} inside its own transaction.
 *
 * A computer that only refuses this device, or whose data is too old, gets no
 * new generation: nothing of it was forgotten.
 */
export class Fence {
  /** The database's generation, once read; null before the first sign-out. */
  private id: string | null | undefined;
  /** When that one was asked for, where it says. */
  private at: number | undefined;
  /** The same for each computer this tab reached, by target and by saved host. */
  private readonly scopes = new Map<string, string | null>();
  /** The names each computer was reached by, together. */
  private readonly together = new Map<string, ReadonlySet<string>>();

  constructor(
    private readonly backend: CacheBackend,
    /** The store that keeps the generations, beside its own rows. */
    private readonly store: CacheStoreName,
  ) {}

  /**
   * Reads the database's generation, once: before anything a later write is made
   * from. Returns the one that was there when it was asked: a sign-out here that
   * comes meanwhile names a new one, which this neither returns nor undoes.
   */
  async open(): Promise<string | null> {
    if (this.id !== undefined) return this.id;
    const row = await this.backend.get<GenerationRow>(this.store, GENERATION);
    const found = row?.id ?? null;
    if (this.id === undefined) {
      this.id = found;
      this.at = row?.at;
    }
    return found;
  }

  /**
   * The generations of the computer `names` name. Each is read once, when this
   * tab first reached it: one forgotten in another tab since stays forgotten
   * here, until this tab is loaded again or forgets that computer itself. What
   * was forgotten since the pass `began` stays so too: its generation is not that
   * pass's, however late it is read.
   */
  async take(names: readonly string[], began?: Began): Promise<Generations> {
    const opened = await this.open();
    const id = began && isSince(began, this.at) ? ENDED : opened;
    const ended = new Set<string>();
    if (!names.every((name) => this.scopes.has(name))) {
      const rows = await this.backend.getAll<GenerationRow>(this.store);
      for (const name of names) {
        if (this.scopes.has(name)) continue;
        const row = rowIn(rows, scopeKey(name));
        if (began && isSince(began, row?.at)) ended.add(name);
        else this.scopes.set(name, row?.id ?? null);
      }
    }
    for (const name of names) {
      this.together.set(name, new Set([...(this.together.get(name) ?? []), ...names]));
    }
    return new Map([
      [GENERATION, id],
      ...names.map(
        (name) =>
          [scopeKey(name), ended.has(name) ? ENDED : (this.scopes.get(name) ?? null)] as const,
      ),
    ]);
  }

  /** Every name of the computer `name` names, as this tab reached it. */
  namesWith(name: string): string[] {
    return [...new Set([name, ...(this.together.get(name) ?? [])])];
  }

  /** Writes all of `rows` or none; false when what they are for was forgotten since. */
  write(rows: readonly StoredRow[], generations: Generations): Promise<boolean> {
    return this.backend.change(this.store, (all) =>
      allows(all, generations) ? { put: rows } : null,
    );
  }

  /**
   * Forgets computers: deletes the rows `decide` names, and gives each name a
   * new generation in the same transaction. One that another tab gave it since
   * this one reached it does as well. The next pass reads it again.
   *
   * With `asked`, only while the account is the one it was asked under: the
   * generations a {@link take} gave then. `at` is when it was asked for, before it
   * waited for its turn. `also` names the other stores that `decide` reads.
   */
  async forget(
    decide: (
      rows: readonly CacheRow[],
      read: ReadRows,
    ) => Pick<CacheChange, "drop"> & { names: readonly string[] },
    { asked, at, also }: { asked?: Generations; at: number; also?: readonly CacheStoreName[] },
  ): Promise<void> {
    let forgotten: readonly string[] = [];
    await this.backend.change(
      this.store,
      (rows, read) => {
        if (asked && !allows(rows, asked)) return null;
        const { names, drop = [] } = decide(rows, read);
        forgotten = names;
        const put = [...new Set(names)].flatMap((name) => {
          const key = scopeKey(name);
          const known = this.scopes.get(name);
          if (known !== undefined && known !== generationIn(rows, key)) return [];
          const row: GenerationRow = { key, id: newGeneration(), at };
          return [{ store: this.store, row }];
        });
        return put.length === 0 && drop.length === 0 ? null : { put, drop };
      },
      also,
    );
    for (const name of forgotten) {
      this.scopes.delete(name);
      this.together.delete(name);
    }
  }

  /** Empties the database, but for what `stays`; this tab goes on with the new generation. */
  async reset(at: number, stays?: (row: CacheRow) => boolean): Promise<void> {
    const id = newGeneration();
    await this.backend.reset(this.store, { key: GENERATION, id, at }, stays);
    this.id = id;
    this.at = at;
    this.scopes.clear();
    this.together.clear();
  }
}
