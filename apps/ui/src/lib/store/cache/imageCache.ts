/**
 * Chat images kept on this device (ADR-297), beside the saved threads they
 * belong to: a picture in a saved thread draws after a restart, offline too.
 *
 * Ids are content addresses, so bytes are always right for their id and are
 * never rewritten. Each belongs to a saved host (the same key the threads are
 * saved under, `hostKeyFor`), and goes whenever that host's threads go. The
 * total is bounded: full images go before thumbnails, the least recently
 * used first.
 *
 * Every tab shares it, so nothing about it is remembered between calls but its
 * generation: signing out empties the whole store and starts a new one in the
 * same transaction, and a tab that still has the old one can write nothing more.
 *
 * It has a database of its own. An older build opening a thread database it
 * does not know the version of could neither show nor delete saved threads.
 */

import type { CacheBackend, GenerationRow, StoredRow } from "./backend";

export type ImageCacheLimits = {
  /** Bytes kept in all. */
  totalBytes: number;
  /** A larger image is never kept: it would push out many others. */
  imageBytes: number;
  /** An image unused this long is dropped, as a saved thread is. */
  maxAgeMs: number;
};

const MIB = 1024 * 1024;
const DAY_MS = 24 * 60 * 60 * 1000;

export const PHONE_IMAGE_LIMITS: ImageCacheLimits = {
  totalBytes: 64 * MIB,
  imageBytes: 8 * MIB,
  maxAgeMs: 30 * DAY_MS,
};
export const DESKTOP_IMAGE_LIMITS: ImageCacheLimits = {
  ...PHONE_IMAGE_LIMITS,
  totalBytes: 128 * MIB,
};

/** How old a use may be before reading an image records a newer one. */
const USE_AGAIN_MS = 60 * 60 * 1000;

/** What an image is: whose, which, and whether it is the thumbnail. */
export type ImageKey = { hostKey: string; id: string; thumbnail: boolean };
export type SavedImage = { bytes: Uint8Array; mime: string };

type IndexRow = {
  key: string;
  hostKey: string;
  thumbnail: boolean;
  bytes: number;
  usedAt: number;
};
type ImageRow = { key: string; mime: string; bytes: Uint8Array };

/** The index row that names the store's generation; an image's key always has line breaks. */
const GENERATION = "generation";

function newGeneration(): string {
  return typeof crypto !== "undefined" && typeof crypto.randomUUID === "function"
    ? crypto.randomUUID()
    : `${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}`;
}

function rowKey({ hostKey, id, thumbnail }: ImageKey): string {
  return `${hostKey}\n${id}\n${thumbnail ? "t" : "f"}`;
}

export class ImageCache {
  /** One at a time, so a forget never races the write before it. */
  private queue: Promise<unknown> = Promise.resolve();
  /** The generation this tab writes to, once read; null before the first sign-out. */
  private generation: string | null | undefined;

  constructor(
    private readonly backend: CacheBackend,
    private readonly limits: ImageCacheLimits,
    private readonly now: () => number = Date.now,
  ) {}

  private serial<T>(work: () => Promise<T>): Promise<T> {
    const run = async () => {
      if (this.generation === undefined) {
        const row = await this.backend.get<GenerationRow>("imageIndex", GENERATION);
        this.generation = row?.id ?? null;
      }
      return work();
    };
    const next = this.queue.then(run, run);
    this.queue = next.catch(() => undefined);
    return next;
  }

  private async entries(): Promise<IndexRow[]> {
    const rows = await this.backend.getAll<IndexRow>("imageIndex");
    return rows.filter((row) => row.key !== GENERATION);
  }

  /** Writes to this tab's generation; false when another tab emptied the store since. */
  private write(rows: readonly StoredRow[]): Promise<boolean> {
    return this.backend.putWhile(
      { store: "imageIndex", key: GENERATION, id: this.generation ?? null },
      rows,
    );
  }

  /** The kept image, or null. Reading it counts as a use. */
  load(image: ImageKey): Promise<SavedImage | null> {
    return this.serial(async () => {
      const key = rowKey(image);
      const entry = await this.backend.get<IndexRow>("imageIndex", key);
      if (!entry) return null;
      const now = this.now();
      const row = await this.backend.get<ImageRow>("images", key);
      if (!row || now - entry.usedAt > this.limits.maxAgeMs) {
        await this.drop([entry]);
        return null;
      }
      if (now - entry.usedAt > USE_AGAIN_MS) {
        await this.write([{ store: "imageIndex", row: { ...entry, usedAt: now } as IndexRow }]);
      }
      return { bytes: row.bytes, mime: row.mime };
    });
  }

  /**
   * Keeps an image. `stillWanted` is asked when the write runs, and after it:
   * a sign-out in between leaves nothing behind.
   */
  save(image: ImageKey, saved: SavedImage, stillWanted: () => boolean): Promise<void> {
    if (saved.bytes.byteLength > this.limits.imageBytes) return Promise.resolve();
    return this.serial(async () => {
      const key = rowKey(image);
      if (!stillWanted() || (await this.backend.get("imageIndex", key))) return;
      const entry: IndexRow = {
        key,
        hostKey: image.hostKey,
        thumbnail: image.thumbnail,
        bytes: saved.bytes.byteLength,
        usedAt: this.now(),
      };
      await this.makeRoom(entry.bytes);
      // A copy of its own: storing a view would store the whole buffer under it.
      const row: ImageRow = { key, mime: saved.mime, bytes: saved.bytes.slice() };
      const wrote = await this.write([
        { store: "imageIndex", row: entry },
        { store: "images", row },
      ]);
      if (wrote && !stillWanted()) await this.drop([entry]);
    });
  }

  /** Forgets every image of one saved host. */
  clearHost(hostKey: string): Promise<void> {
    return this.serial(async () =>
      this.drop((await this.entries()).filter((entry) => entry.hostKey === hostKey)),
    );
  }

  /** Forgets the images of every host not named. */
  keepHosts(hostKeys: ReadonlySet<string>): Promise<void> {
    return this.serial(async () =>
      this.drop((await this.entries()).filter((entry) => !hostKeys.has(entry.hostKey))),
    );
  }

  /** Forgets everything, whichever tab saved it, and refuses what other tabs still write. */
  clearAll(): Promise<void> {
    return this.serial(async () => {
      const id = newGeneration();
      await this.backend.reset("imageIndex", { key: GENERATION, id });
      this.generation = id;
    });
  }

  private async drop(entries: readonly IndexRow[]): Promise<void> {
    for (const { key } of entries) {
      await this.backend.delete("images", key);
      await this.backend.delete("imageIndex", key);
    }
  }

  private async makeRoom(bytes: number): Promise<void> {
    const oldest = this.now() - this.limits.maxAgeMs;
    const all = await this.entries();
    await this.drop(all.filter((entry) => entry.usedAt < oldest));
    const kept = all.filter((entry) => entry.usedAt >= oldest);
    let total = kept.reduce((sum, entry) => sum + entry.bytes, bytes);
    if (total <= this.limits.totalBytes) return;
    const going: IndexRow[] = [];
    const byWorth = kept.sort(
      (left, right) =>
        Number(left.thumbnail) - Number(right.thumbnail) || left.usedAt - right.usedAt,
    );
    for (const entry of byWorth) {
      if (total <= this.limits.totalBytes) break;
      going.push(entry);
      total -= entry.bytes;
    }
    await this.drop(going);
  }
}
