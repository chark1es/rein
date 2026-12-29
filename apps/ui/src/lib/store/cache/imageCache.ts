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
 * It has a database of its own. An older build opening a thread database it
 * does not know the version of could neither show nor delete saved threads.
 */

import type { CacheBackend } from "./backend";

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

function rowKey({ hostKey, id, thumbnail }: ImageKey): string {
  return `${hostKey}\n${id}\n${thumbnail ? "t" : "f"}`;
}

export class ImageCache {
  /** One at a time, so a forget never races the write before it. */
  private queue: Promise<unknown> = Promise.resolve();
  /** The index in memory once read: a write works out the total from it. */
  private index: Map<string, IndexRow> | null = null;

  constructor(
    private readonly backend: CacheBackend,
    private readonly limits: ImageCacheLimits,
    private readonly now: () => number = Date.now,
  ) {}

  private serial<T>(work: (index: Map<string, IndexRow>) => Promise<T>): Promise<T> {
    const run = async () => {
      if (this.index === null) {
        const rows = await this.backend.getAll<IndexRow>("imageIndex");
        this.index = new Map(rows.map((row) => [row.key, row]));
      }
      return work(this.index);
    };
    const next = this.queue.then(run, run);
    this.queue = next.catch(() => undefined);
    return next;
  }

  /** The kept image, or null. Reading it counts as a use. */
  load(image: ImageKey): Promise<SavedImage | null> {
    return this.serial(async (index) => {
      const key = rowKey(image);
      const entry = index.get(key);
      if (!entry) return null;
      const now = this.now();
      const row = await this.backend.get<ImageRow>("images", key);
      if (!row || now - entry.usedAt > this.limits.maxAgeMs) {
        await this.drop(index, [entry]);
        return null;
      }
      if (now - entry.usedAt > USE_AGAIN_MS) await this.mark(index, { ...entry, usedAt: now });
      return { bytes: row.bytes, mime: row.mime };
    });
  }

  /**
   * Keeps an image. `stillWanted` is asked when the write runs, and after it:
   * a sign-out in between leaves nothing behind.
   */
  save(image: ImageKey, saved: SavedImage, stillWanted: () => boolean): Promise<void> {
    if (saved.bytes.byteLength > this.limits.imageBytes) return Promise.resolve();
    return this.serial(async (index) => {
      const key = rowKey(image);
      if (!stillWanted() || index.has(key)) return;
      const entry: IndexRow = {
        key,
        hostKey: image.hostKey,
        thumbnail: image.thumbnail,
        bytes: saved.bytes.byteLength,
        usedAt: this.now(),
      };
      // Room first, and the index before the bytes: what fails halfway leaves
      // an entry without bytes, which the next read drops, never bytes that
      // nothing names.
      await this.makeRoom(index, entry.bytes);
      await this.mark(index, entry);
      // A copy of its own: storing a view would store the whole buffer under it.
      await this.backend.put<ImageRow>("images", {
        key,
        mime: saved.mime,
        bytes: saved.bytes.slice(),
      });
      if (!stillWanted()) await this.drop(index, [entry]);
    });
  }

  /** Forgets every image of one saved host. */
  clearHost(hostKey: string): Promise<void> {
    return this.serial((index) =>
      this.drop(
        index,
        [...index.values()].filter((entry) => entry.hostKey === hostKey),
      ),
    );
  }

  /** Forgets the images of every host not named. */
  keepHosts(hostKeys: ReadonlySet<string>): Promise<void> {
    return this.serial((index) =>
      this.drop(
        index,
        [...index.values()].filter((entry) => !hostKeys.has(entry.hostKey)),
      ),
    );
  }

  /** Forgets everything. */
  clearAll(): Promise<void> {
    return this.serial((index) => this.drop(index, [...index.values()]));
  }

  private async mark(index: Map<string, IndexRow>, entry: IndexRow): Promise<void> {
    await this.backend.put("imageIndex", entry);
    index.set(entry.key, entry);
  }

  private async drop(index: Map<string, IndexRow>, entries: readonly IndexRow[]): Promise<void> {
    for (const { key } of entries) {
      await this.backend.delete("images", key);
      await this.backend.delete("imageIndex", key);
      index.delete(key);
    }
  }

  private async makeRoom(index: Map<string, IndexRow>, bytes: number): Promise<void> {
    const oldest = this.now() - this.limits.maxAgeMs;
    const expired = [...index.values()].filter((entry) => entry.usedAt < oldest);
    await this.drop(index, expired);
    let total = [...index.values()].reduce((sum, entry) => sum + entry.bytes, bytes);
    if (total <= this.limits.totalBytes) return;
    const going: IndexRow[] = [];
    const byWorth = [...index.values()].sort(
      (left, right) =>
        Number(left.thumbnail) - Number(right.thumbnail) || left.usedAt - right.usedAt,
    );
    for (const entry of byWorth) {
      if (total <= this.limits.totalBytes) break;
      going.push(entry);
      total -= entry.bytes;
    }
    await this.drop(index, going);
  }
}
