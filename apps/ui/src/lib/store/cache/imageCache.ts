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
 * generation (`fence.ts`).
 *
 * It has a database of its own. An older build opening a thread database it
 * does not know the version of could neither show nor delete saved threads.
 */

import type { CacheBackend } from "./backend";
import { Fence, isGeneration, type Pass, passOf } from "./fence";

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
  private readonly fence: Fence;

  constructor(
    private readonly backend: CacheBackend,
    private readonly limits: ImageCacheLimits,
    private readonly now: () => number = Date.now,
  ) {
    this.fence = new Fence(backend, "imageIndex");
  }

  private serial<T>(work: () => Promise<T>): Promise<T> {
    const run = async () => {
      await this.fence.open().catch(() => undefined);
      return work();
    };
    const next = this.queue.then(run, run);
    this.queue = next.catch(() => undefined);
    return next;
  }

  private async entries(): Promise<IndexRow[]> {
    const rows = await this.backend.getAll<IndexRow>("imageIndex");
    return rows.filter((row) => !isGeneration(row));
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
        const row: IndexRow = { ...entry, usedAt: now };
        // Only while it is still kept: another tab may have forgotten it.
        await this.backend.change("imageIndex", (rows) =>
          rows.some((other) => other.key === key) ? { put: [{ store: "imageIndex", row }] } : null,
        );
      }
      return { bytes: row.bytes, mime: row.mime };
    });
  }

  /** A hello named the computer behind `target`: what other tabs forget from here on is seen. */
  reach(target: string | null, hostKey: string): void {
    this.passFor(target === null ? [hostKey] : [hostKey, target]);
  }

  /** Leave to keep images of a saved host, as of when this tab reached its computer. */
  pass(hostKey: string): Pass {
    return this.passFor([hostKey]);
  }

  private passFor(names: readonly string[]): Pass {
    return passOf((began) =>
      this.serial(() =>
        this.fence.take(
          names.flatMap((name) => this.fence.namesWith(name)),
          began,
        ),
      ),
    );
  }

  /** Keeps an image, unless its computer was forgotten since `pass` was taken. */
  async save(
    image: ImageKey,
    saved: SavedImage,
    pass: Pass = this.pass(image.hostKey),
  ): Promise<void> {
    if (saved.bytes.byteLength > this.limits.imageBytes) return;
    const generations = await pass();
    await this.serial(async () => {
      const key = rowKey(image);
      if (await this.backend.get("imageIndex", key)) return;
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
      await this.fence.write(
        [
          { store: "imageIndex", row: entry },
          { store: "images", row },
        ],
        generations,
      );
    });
  }

  /**
   * Forgets the images of computers by their targets and hosts, and refuses what
   * any tab still downloads of them.
   */
  forget(names: readonly string[], at = Date.now()): Promise<void> {
    return this.serial(() =>
      this.fence.forget(
        (rows) => ({
          names,
          drop: (rows as readonly IndexRow[])
            .filter((row) => !isGeneration(row) && names.includes(row.hostKey))
            .flatMap(({ key }) => [
              { store: "images", key },
              { store: "imageIndex", key },
            ]),
        }),
        { at },
      ),
    );
  }

  /** Deletes every image of one saved host whose threads went for their age or for room. */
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
  clearAll(at = Date.now()): Promise<void> {
    return this.serial(() => this.fence.reset(at));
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
