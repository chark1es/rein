/**
 * Images and files downloaded this session, kept so a chat image that scrolls
 * back into view, a thread opened again or a viewer paged back and forth is
 * not downloaded again (t3code #18824).
 *
 * Blob ids are content addresses (BLAKE3 of the bytes), so the bytes behind
 * an id never change and are always safe to keep. Each entry is keyed by the
 * computer it came from, the id and the variant (thumbnail or full), holds a
 * `Blob` (each viewer makes and revokes its own object URL) and counts its
 * bytes against a budget: the least recently used entries go first. Two
 * viewers asking for the same entry at once share one download, which stops
 * once nobody waits for it any more.
 *
 * Images of a computer whose threads this device saves are kept on the device
 * too (ADR-297, `lib/store/cache/imageCache.ts`), so one is not downloaded
 * again after a restart and draws without a connection.
 */

import { onAccountTeardown } from "@/features/remote/accountTeardown";
import type { AttachmentId } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { i18n } from "@/lib/i18n";
import { MEMORY_PRESSURE_EVENT } from "@/lib/platform/memoryPressure";
import { onThreadsForgotten } from "@/lib/store/cache/forgotten";
import {
  loadSavedImage,
  savedImageHost,
  savedImagePass,
  saveImage,
} from "@/lib/store/cache/instance";
import { downloadBlob } from "./download";

/** Bytes kept on a phone, where memory is tight. */
export const PHONE_CACHE_BYTES = 24 * 1024 * 1024;
/** Bytes kept on a desktop or in a browser. */
export const DESKTOP_CACHE_BYTES = 96 * 1024 * 1024;

function onPhone(): boolean {
  return typeof navigator !== "undefined" && /Android|iPhone|iPad|iPod/i.test(navigator.userAgent);
}

let budget = onPhone() ? PHONE_CACHE_BYTES : DESKTOP_CACHE_BYTES;
/** Kept entries, least recently used first. */
const kept = new Map<string, Blob>();
let keptBytes = 0;
/** Grows as all of it is let go: a download that began before that is shown, and not kept. */
let cleared = 0;

type Flight = {
  promise: Promise<Blob>;
  controller: AbortController;
  waiting: number;
};
const flights = new Map<string, Flight>();

/** A number per client object: two computers' entries never share a key. */
const clientNumbers = new WeakMap<ReinClient, number>();
let nextClientNumber = 0;

/**
 * An entry's key: by its computer where that is known, so a rebuilt client (a
 * computer switched, a pairing renewed) finds what the last one downloaded.
 */
function cacheKey(client: ReinClient, id: AttachmentId, thumbnail: boolean): string {
  const variant = `${id}:${thumbnail ? "t" : "f"}`;
  const host = savedImageHost(client);
  if (host !== null) return `${host}:${variant}`;
  let number = clientNumbers.get(client);
  if (number === undefined) {
    nextClientNumber += 1;
    number = nextClientNumber;
    clientNumbers.set(client, number);
  }
  return `${number}:${variant}`;
}

function keep(key: string, blob: Blob): void {
  // Larger than the whole budget: shown, never kept.
  if (blob.size > budget) return;
  const previous = kept.get(key);
  if (previous) {
    kept.delete(key);
    keptBytes -= previous.size;
  }
  kept.set(key, blob);
  keptBytes += blob.size;
  for (const [oldest, entry] of kept) {
    if (keptBytes <= budget) break;
    kept.delete(oldest);
    keptBytes -= entry.size;
  }
}

/** The kept blob for this entry, marked as just used; undefined when not kept. */
export function peekBlob(
  client: ReinClient,
  id: AttachmentId,
  thumbnail = false,
): Blob | undefined {
  const key = cacheKey(client, id, thumbnail);
  const blob = kept.get(key);
  if (blob) {
    kept.delete(key);
    kept.set(key, blob);
  }
  return blob;
}

/** How long the device's copy may take before the download starts anyway. */
const SAVED_IMAGE_WAIT_MS = 500;

/**
 * An image this device has, in memory or kept with the saved threads: its
 * thumbnail, else the whole one. Null when it has neither: the computer is
 * never asked.
 */
export async function deviceImage(client: ReinClient, id: AttachmentId): Promise<Blob | null> {
  const hostKey = savedImageHost(client);
  for (const thumbnail of [true, false]) {
    const blob = peekBlob(client, id, thumbnail);
    if (blob) return blob;
    const saved = hostKey === null ? null : await loadSavedImage({ hostKey, id, thumbnail });
    if (saved) return new Blob([new Uint8Array(saved.bytes).buffer], { type: saved.mime });
  }
  return null;
}

/** The entry's bytes: this device's copy, else downloaded, and then kept here. */
async function readBlob(
  client: ReinClient,
  id: AttachmentId,
  thumbnail: boolean,
  hostKey: string,
  signal: AbortSignal,
): Promise<Blob> {
  const image = { hostKey, id, thumbnail };
  // Taken before the download: a sign-out or a removal during it stores nothing.
  const pass = savedImagePass(hostKey);
  let timer: ReturnType<typeof setTimeout> | undefined;
  const late = new Promise<null>((resolve) => {
    timer = setTimeout(() => resolve(null), SAVED_IMAGE_WAIT_MS);
  });
  const saved = await Promise.race([loadSavedImage(image), late]);
  clearTimeout(timer);
  if (signal.aborted) throw aborted();
  if (saved) return new Blob([new Uint8Array(saved.bytes).buffer], { type: saved.mime });
  const { bytes, mime } = await downloadBlob(client, id, { thumbnail, signal });
  if (mime.startsWith("image/")) void saveImage(image, { bytes, mime }, pass);
  return new Blob([new Uint8Array(bytes).buffer], { type: mime });
}

function aborted(): Error {
  return Object.assign(new Error(i18n.t("threadShell:attachments.cancelled")), {
    name: "AbortError",
  });
}

/**
 * The blob (or its thumbnail), from the cache or downloaded once however many
 * ask at the same time. `signal` stops waiting; the download itself stops
 * when every caller stopped waiting.
 */
export function cachedBlob(
  client: ReinClient,
  id: AttachmentId,
  options: { thumbnail?: boolean; signal?: AbortSignal } = {},
): Promise<Blob> {
  const thumbnail = options.thumbnail ?? false;
  const hit = peekBlob(client, id, thumbnail);
  if (hit) return Promise.resolve(hit);
  const { signal } = options;
  if (signal?.aborted) return Promise.reject(aborted());
  const key = cacheKey(client, id, thumbnail);
  let flight = flights.get(key);
  if (!flight) {
    const controller = new AbortController();
    const hostKey = savedImageHost(client);
    const reading =
      hostKey !== null
        ? readBlob(client, id, thumbnail, hostKey, controller.signal)
        : downloadBlob(client, id, { thumbnail, signal: controller.signal }).then(
            ({ bytes, mime }) => new Blob([new Uint8Array(bytes).buffer], { type: mime }),
          );
    const began = cleared;
    const promise = reading
      .then((blob) => {
        if (began === cleared) keep(key, blob);
        return blob;
      })
      .finally(() => {
        if (flights.get(key)?.promise === promise) flights.delete(key);
      });
    // A flight nobody waits for still settles; its rejection is nobody's.
    promise.catch(() => undefined);
    flight = { promise, controller, waiting: 0 };
    flights.set(key, flight);
  }
  const current = flight;
  current.waiting += 1;
  return new Promise<Blob>((resolve, reject) => {
    let done = false;
    const leave = () => {
      if (done) return;
      done = true;
      signal?.removeEventListener("abort", onAbort);
      current.waiting -= 1;
    };
    const onAbort = () => {
      leave();
      // The last one waiting stopped: nobody needs the bytes in flight.
      if (current.waiting === 0 && flights.get(key) === current) {
        flights.delete(key);
        current.controller.abort();
      }
      reject(aborted());
    };
    signal?.addEventListener("abort", onAbort, { once: true });
    current.promise.then(
      (blob) => {
        if (done) return;
        leave();
        resolve(blob);
      },
      (error: unknown) => {
        if (done) return;
        leave();
        reject(error);
      },
    );
  });
}

/**
 * Lets go of every kept blob: a sign-out, a computer that was removed or replaced,
 * memory pressure. Downloads in flight go on, for who waits for them.
 */
export function clearBlobCache(): void {
  cleared += 1;
  kept.clear();
  keptBytes = 0;
}

/** What the cache holds (tests). */
export function blobCacheStats(): { entries: number; bytes: number; inFlight: number } {
  return { entries: kept.size, bytes: keptBytes, inFlight: flights.size };
}

/** Changes the byte budget, trimming at once (tests). */
export function setBlobCacheBudgetForTests(bytes: number | null): void {
  budget = bytes ?? (onPhone() ? PHONE_CACHE_BYTES : DESKTOP_CACHE_BYTES);
  for (const [oldest, entry] of kept) {
    if (keptBytes <= budget) break;
    kept.delete(oldest);
    keptBytes -= entry.size;
  }
}

if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
  // Images can all be downloaded again: they are the first thing to let go.
  window.addEventListener(MEMORY_PRESSURE_EVENT, clearBlobCache);
}

// Only a window that loaded this feature can have account data to forget.
onAccountTeardown(clearBlobCache);
// All of it, not only that computer's: the others' are downloaded again when needed.
onThreadsForgotten(clearBlobCache);
