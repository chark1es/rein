import { beforeEach, describe, expect, it } from "vitest";

import { type CacheBackend, memoryBackend } from "./backend";
import { ImageCache, type ImageCacheLimits } from "./imageCache";
import {
  forgetSavedTarget,
  forgetSavedThreads,
  loadSavedImage,
  replaceSavedImages,
  replaceSavedThreads,
  savedThreadsEpoch,
  saveImage,
} from "./instance";
import { ThreadCache } from "./threadCache";

const LIMITS: ImageCacheLimits = { totalBytes: 100, imageBytes: 60, maxAgeMs: 1_000 };
const wanted = () => true;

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
    await cache.save(image("a"), png(10), wanted);
    const again = new ImageCache(backend, LIMITS, () => now);
    expect(await again.load(image("a"))).toEqual(png(10));
    expect(await again.load(image("a", true))).toBeNull();
    expect(await again.load(image("a", false, "journal:jrn_b"))).toBeNull();
  });

  it("stays within its total: full images go before thumbnails, the oldest first", async () => {
    await cache.save(image("thumb", true), png(20), wanted);
    now += 1;
    await cache.save(image("old"), png(40), wanted);
    now += 1;
    await cache.save(image("new"), png(40), wanted);
    now += 1;
    await cache.save(image("newest"), png(40), wanted);
    expect(await kept("old", "new", "newest")).toEqual(["new", "newest"]);
    expect(await cache.load(image("thumb", true))).not.toBeNull();
    // Its bytes are gone, not only its entry.
    expect(await backend.getAll("images")).toHaveLength(3);
  });

  it("never keeps an image too large, nor one unused for too long", async () => {
    await cache.save(image("huge"), png(61), wanted);
    await cache.save(image("stale"), png(10), wanted);
    now += LIMITS.maxAgeMs + 1;
    expect(await kept("huge", "stale")).toEqual([]);
    expect(await backend.getAll("images")).toEqual([]);
  });

  it("keeps nothing of a write that a forget overtook", async () => {
    let still = true;
    const slow: CacheBackend = {
      ...backend,
      put: async (store, row) => {
        // The person signs out while the bytes are being written.
        if (store === "images") still = false;
        await backend.put(store, row);
      },
    };
    cache = new ImageCache(slow, LIMITS, () => now);
    await cache.save(image("a"), png(10), () => still);
    expect(await backend.getAll("images")).toEqual([]);
    expect(await backend.getAll("imageIndex")).toEqual([]);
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
      await saveImage(own, png(10), savedThreadsEpoch(own));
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
    const before = savedThreadsEpoch(image("late"));
    const leaving = forgetSavedThreads();
    await saveImage(image("late"), png(10), before);
    await leaving;
    expect([await has("a"), await has("b")]).toEqual([false, false]);
    expect(await loadSavedImage(image("late"))).toBeNull();
  });
});
