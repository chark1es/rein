/**
 * This device's one saved-threads store (ADR-094), and the ways to forget it.
 *
 * Kept apart from the app store so account code can forget saved threads
 * without loading the whole store, and so a forget can be ordered against the
 * saves the app store makes: every forget starts a new epoch, and a save that
 * began in an older epoch is dropped.
 */

import { IMAGES, indexedDbBackend } from "./backend";
import {
  DESKTOP_IMAGE_LIMITS,
  ImageCache,
  type ImageKey,
  PHONE_IMAGE_LIMITS,
  type SavedImage,
} from "./imageCache";
import { ThreadCache } from "./threadCache";

/** The store; `undefined` until first asked for, `null` where there is none. */
let threadCache: ThreadCache | null | undefined;
let epoch = 0;
/** The daemon the live connection reached, and the target it was reached through. */
let live: { target: string | null; hostKey: string } | null = null;

/**
 * Records the identity the live connection reached (the app store does, at
 * each hello). Forgetting its target also forgets this host, even before
 * the first save wrote the target's pointer.
 */
export function noteLiveIdentity(
  identity: { target: string | null; hostKey: string } | null,
): void {
  live = identity;
}

/** The saved-threads store, or null when this browser keeps no IndexedDB. */
export function savedThreads(): ThreadCache | null {
  if (threadCache === undefined) {
    const backend = indexedDbBackend();
    threadCache = backend ? new ThreadCache(backend) : null;
    if (threadCache) threadCache.onHostGone = forgetImagesOf;
  }
  return threadCache;
}

/** Replaces the store (tests); `null` turns saving off. */
export function replaceSavedThreads(cache: ThreadCache | null): void {
  threadCache = cache;
  if (cache) cache.onHostGone = forgetImagesOf;
  epoch += 1;
  live = null;
}

// ---------------------------------------------------------------------------
// Chat images (ADR-297)
//
// They belong to the saved threads: kept only for a computer whose threads
// are, and gone with them, in every way those go. The epoch above fences their
// writes too.
// ---------------------------------------------------------------------------

/** The images' store; `undefined` until first asked for, `null` where there is none. */
let imageCache: ImageCache | null | undefined;

function savedImages(): ImageCache | null {
  if (imageCache === undefined) {
    const threads = savedThreads();
    const backend = threads ? indexedDbBackend(undefined, IMAGES) : null;
    const phone =
      typeof navigator !== "undefined" && /Android|iPhone|iPad|iPod/i.test(navigator.userAgent);
    imageCache = backend
      ? new ImageCache(backend, phone ? PHONE_IMAGE_LIMITS : DESKTOP_IMAGE_LIMITS)
      : null;
    // Threads can go without this build seeing it (an older one signed out):
    // what they left is dropped before anything is read.
    if (threads && imageCache) {
      const images = imageCache;
      swept = threads
        .hostKeys()
        .then((keys) => images.keepHosts(new Set(keys)))
        .catch(() => undefined);
    }
  }
  return imageCache;
}

let swept: Promise<void> = Promise.resolve();

/** Replaces the images' store (tests); `null` turns it off. */
export function replaceSavedImages(cache: ImageCache | null): void {
  imageCache = cache;
  swept = Promise.resolve();
}

/** Which saved host a client's images belong to; null for one whose threads are not saved. */
let imageHost: (client: object) => string | null = () => null;

/** The app store says whose a client's images are (it knows the computers). */
export function setImageHost(resolve: (client: object) => string | null): void {
  imageHost = resolve;
}

export function savedImageHost(client: object): string | null {
  return imageHost(client);
}

/** An image kept on this device, or null. Never throws. */
export async function loadSavedImage(image: ImageKey): Promise<SavedImage | null> {
  const images = savedImages();
  if (!images) return null;
  try {
    await swept;
    return await images.load(image);
  } catch {
    return null;
  }
}

/** Keeps an image downloaded since `since` ({@link savedThreadsEpoch}), unless forgotten meanwhile. */
export async function saveImage(image: ImageKey, saved: SavedImage, since: number): Promise<void> {
  const images = savedImages();
  if (!images) return;
  try {
    await swept;
    await images.save(image, saved, () => since === epoch);
  } catch {
    // A full or refused store keeps what it had.
  }
}

async function forgetImagesOf(hostKey: string): Promise<void> {
  await savedImages()
    ?.clearHost(hostKey)
    .catch(() => undefined);
}

/** Changes whenever saved threads are forgotten. */
export function savedThreadsEpoch(): number {
  return epoch;
}

/**
 * Forgets every saved thread on this device. Signing out calls it: nothing
 * from an account stays readable after leaving it.
 */
export async function forgetSavedThreads(): Promise<void> {
  epoch += 1;
  // Both start now, whoever waits for this; the images not only through hosts
  // still saved.
  const images = savedImages()
    ?.clearAll()
    .catch(() => undefined);
  const cache = savedThreads();
  try {
    await cache?.clearAll();
  } catch {
    // Storage that refuses the delete refused the writes too.
  }
  await images;
}

/**
 * Forgets what one target (`machine:<id>`, `paired:<daemon key>`) last
 * reached, and that daemon's saved threads, when the person removes or
 * replaces it.
 */
export async function forgetSavedTarget(target: string): Promise<void> {
  epoch += 1;
  const cache = savedThreads();
  if (!cache) return;
  const connected = live !== null && live.target === target ? live.hostKey : null;
  try {
    await cache.clearTarget(target);
    if (connected !== null) await cache.clearHost(connected);
  } catch {
    // Storage that refuses the delete refused the writes too.
  }
}

/**
 * Forgets saved threads of rein-connect machines no longer in the account,
 * after a complete machine list: a removed computer takes its threads with it.
 */
export function forgetRemovedMachines(machineIds: Iterable<string>): void {
  const cache = savedThreads();
  if (!cache) return;
  const keep = new Set(machineIds);
  // The live connection's computer left the account: nothing it shows may be
  // written back, now or by a save already queued (rule A).
  const retire = () => {
    epoch += 1;
    live = null;
  };
  if (live?.target?.startsWith("machine:") && !keep.has(live.target.slice("machine:".length))) {
    retire();
  }
  void cache
    .keepMachines(keep, (gone) => {
      if (live !== null && gone.has(live.hostKey)) retire();
    })
    .catch(() => undefined);
}
