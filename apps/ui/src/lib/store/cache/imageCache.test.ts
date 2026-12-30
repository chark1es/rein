import { beforeEach, describe, expect, it } from "vitest";

import { fakeIndexedDb } from "@/test/indexedDb";
import { type CacheBackend, IMAGES, indexedDbBackend, memoryBackend } from "./backend";
import { ImageCache, type ImageCacheLimits } from "./imageCache";
import {
  forgetSavedTarget,
  forgetSavedThreads,
  loadSavedImage,
  replaceSavedImages,
  replaceSavedThreads,
  savedImagePass,
  saveImage,
} from "./instance";
import { ThreadCache } from "./threadCache";

const LIMITS: ImageCacheLimits = { totalBytes: 100, imageBytes: 60, maxAgeMs: 1_000 };

const png = (size: number) => ({ bytes: new Uint8Array(size).fill(7), mime: "image/png" });
const image = (id: string, thumbnail = false, hostKey = "journal:jrn_a") => ({
  hostKey,
  id,
  thumbnail,
});

describe("chat images kept on the device (ADR-297)", () => {
  let now = 1_000_000;
  let backend: CacheBackend;
  let cache: ImageCache;
  beforeEach(() => {
    now = 1_000_000;
    backend = memoryBackend();
    cache = new ImageCache(backend, LIMITS, () => now);
  });

  const kept = async (...ids: string[]) => {
    const found: string[] = [];
    for (const id of ids) if (await cache.load(image(id))) found.push(id);
    return found;
  };

  it("gives an image back after a restart, apart from its thumbnail and other computers' own", async () => {
    await cache.save(image("a"), png(10));
    const again = new ImageCache(backend, LIMITS, () => now);
    expect(await again.load(image("a"))).toEqual(png(10));
    expect(await again.load(image("a", true))).toBeNull();
    expect(await again.load(image("a", false, "journal:jrn_b"))).toBeNull();
  });

  it("stays within its total: full images go before thumbnails, the oldest first", async () => {
    await cache.save(image("thumb", true), png(20));
    now += 1;
    await cache.save(image("old"), png(40));
    now += 1;
    await cache.save(image("new"), png(40));
    now += 1;
    await cache.save(image("newest"), png(40));
    expect(await kept("old", "new", "newest")).toEqual(["new", "newest"]);
    expect(await cache.load(image("thumb", true))).not.toBeNull();
    // Its bytes are gone, not only its entry.
    expect(await backend.getAll("images")).toHaveLength(3);
  });

  it("never keeps an image too large, nor one unused for too long", async () => {
    await cache.save(image("huge"), png(61));
    await cache.save(image("stale"), png(10));
    now += LIMITS.maxAgeMs + 1;
    expect(await kept("huge", "stale")).toEqual([]);
    expect(await backend.getAll("images")).toEqual([]);
  });

  it("keeps nothing of a write that a sign-out in another tab overtook", async () => {
    const other = new ImageCache(backend, LIMITS, () => now);
    const overtaken: CacheBackend = {
      ...backend,
      change: async (...asked) => {
        // The person signs out while the bytes are on their way.
        await other.clearAll();
        return backend.change(...asked);
      },
    };
    cache = new ImageCache(overtaken, LIMITS, () => now);
    await cache.save(image("a"), png(10));
    expect(await backend.getAll("images")).toEqual([]);
    expect(await backend.getAll("imageIndex")).toEqual([
      { key: "generation", id: expect.any(String), at: expect.any(Number) },
    ]);
  });
});

describe("several tabs of one device", () => {
  const tabs = () => {
    const idb = fakeIndexedDb();
    const open = () => {
      const backend = indexedDbBackend(idb.factory, IMAGES);
      if (!backend) throw new Error("no backend");
      return new ImageCache(backend, { ...LIMITS, maxAgeMs: 60_000 });
    };
    return { idb, a: open(), b: open() };
  };
  const stored = (idb: ReturnType<typeof fakeIndexedDb>) =>
    [...(idb.rows("rein-image-cache", "images")?.keys() ?? [])] as string[];

  it("a sign-out in one takes what the other saved, and refuses its late writes", async () => {
    const { idb, a, b } = tabs();
    await a.save(image("a"), png(10));
    // Saved after the first tab looked at the store.
    await b.save(image("b"), png(10));
    expect(stored(idb)).toHaveLength(2);

    await a.clearAll();
    expect(stored(idb)).toEqual([]);
    expect(await b.load(image("b"))).toBeNull();
    await b.save(image("late"), png(10));
    expect(stored(idb)).toEqual([]);

    // The tab that signed out goes on with the next account.
    await a.save(image("next"), png(10));
    expect(await a.load(image("next"))).toEqual(png(10));
  });

  it("a computer removed in one is not kept again by the other", async () => {
    const { idb, a, b } = tabs();
    // Both are connected to it, and the other one is downloading.
    a.reach("machine:m_1", "journal:jrn_a");
    b.reach("machine:m_1", "journal:jrn_a");
    const downloading = b.pass("journal:jrn_a");
    await b.save(image("b"), png(10));
    await a.forget(["machine:m_1", "journal:jrn_a"]);
    await b.save(image("late"), png(10), downloading);
    await b.save(image("later"), png(10));
    await b.save(image("other", false, "journal:jrn_b"), png(10));
    expect(stored(idb)).toEqual([expect.stringContaining("journal:jrn_b")]);

    // Added back in the tab that removed it, it is kept there again.
    a.reach("machine:m_1", "journal:jrn_a");
    await a.save(image("again"), png(10));
    expect(stored(idb)).toHaveLength(2);
  });

  it("images that only went for their age are kept again by every tab", async () => {
    const { idb, a, b } = tabs();
    b.reach("machine:m_1", "journal:jrn_a");
    await a.save(image("a"), png(10));
    await a.clearHost("journal:jrn_a");
    await b.save(image("b"), png(10));
    expect(stored(idb)).toHaveLength(1);
  });

  it("one removed computer takes what every tab saved of it", async () => {
    const { idb, a, b } = tabs();
    await a.save(image("a"), png(10));
    await b.save(image("b"), png(10));
    await b.save(image("c", false, "journal:jrn_b"), png(10));
    await a.clearHost("journal:jrn_a");
    expect(stored(idb)).toEqual([expect.stringContaining("journal:jrn_b")]);
  });
});

describe("images go with the saved threads they belong to", () => {
  const host = {
    journalId: null,
    machineId: null,
    cursor: 1,
    threads: [],
    threadSeqs: {},
    hosts: [],
    localHostId: null,
  };
  let threads: ThreadCache;

  beforeEach(async () => {
    threads = new ThreadCache(memoryBackend());
    replaceSavedThreads(threads);
    replaceSavedImages(new ImageCache(memoryBackend(), LIMITS));
    for (const id of ["a", "b"]) {
      await threads.saveHost(`machine:m_${id}`, { ...host, hostKey: `journal:jrn_${id}` });
      const own = image("x", false, `journal:jrn_${id}`);
      await saveImage(own, png(10));
    }
  });
  const has = async (id: string) =>
    (await loadSavedImage(image("x", false, `journal:jrn_${id}`))) !== null;

  it("one removed computer takes its own", async () => {
    await forgetSavedTarget("machine:m_a");
    expect([await has("a"), await has("b")]).toEqual([false, true]);
  });

  it("a computer gone from the account takes its own", async () => {
    await threads.keepMachines(new Set(["m_b"]));
    expect([await has("a"), await has("b")]).toEqual([false, true]);
  });

  it("signing out takes all, and a download it interrupted stores nothing", async () => {
    const before = savedImagePass("journal:jrn_a");
    const leaving = forgetSavedThreads();
    await saveImage(image("late"), png(10), before);
    await leaving;
    expect([await has("a"), await has("b")]).toEqual([false, false]);
    expect(await loadSavedImage(image("late"))).toBeNull();
  });
});
