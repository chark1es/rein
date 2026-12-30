/**
 * This device's one saved-threads store (ADR-094), and the ways to forget it.
 *
 * Kept apart from the app store so account code can forget saved threads
 * without loading the whole store, and so a forget can be ordered against the
 * saves the app store makes: every forget starts a new epoch, and a save that
 * began in an older epoch is dropped. Forgetting one computer starts one for
 * that computer alone; the others go on being saved. Work kept from the IDE goes
 * with the threads (`keptWork.ts`).
 */

import { endRefusals, expiredTargets, targetExpired } from "../refusals";
import { IMAGES, indexedDbBackend } from "./backend";
import { tellThreadsForgotten } from "./forgotten";
import {
  DESKTOP_IMAGE_LIMITS,
  ImageCache,
  type ImageKey,
  PHONE_IMAGE_LIMITS,
  type SavedImage,
} from "./imageCache";
import { dropWorkOrigins, forgetAllWork, forgetWorkOf, startKeptWork } from "./keptWork";
import { ThreadCache } from "./threadCache";

/** The store; `undefined` until first asked for, `null` where there is none. */
let threadCache: ThreadCache | null | undefined;
let epoch = 0;
/** How often one target, and one saved host, was forgotten. */
const targetEpochs = new Map<string, number>();
const hostEpochs = new Map<string, number>();
/**
 * Names the last sign-out on this device, for every tab of it. A tab that
 * finds another one than it knew was left open across a sign-out made in
 * another tab: it saves nothing more until it is loaded again, or signs out
 * itself.
 */
const FORGOTTEN_KEY = "rein.saved.forgotten";

function forgottenMark(): string | null {
  try {
    return typeof window === "undefined" ? null : window.localStorage.getItem(FORGOTTEN_KEY);
  } catch {
    return null;
  }
}

let knownMark = forgottenMark();

function markForgotten(): void {
  const mark = `${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}`;
  try {
    if (typeof window === "undefined") return;
    window.localStorage.setItem(FORGOTTEN_KEY, mark);
    knownMark = mark;
  } catch {
    // A locked-down webview has no other tab to tell.
  }
}

/** Whether another tab signed this device out since this one was loaded or signed out itself. */
export function signedOutElsewhere(): boolean {
  const mark = forgottenMark();
  return mark !== null && mark !== knownMark;
}

/** The saved host each target's connection last reached. */
const reached = new Map<string, string>();

/** One computer's saves: the target it is reached through, and its saved host. */
export type SaveScope = { target?: string | null; hostKey?: string | null };

function forget(epochs: Map<string, number>, key: string): void {
  epochs.set(key, (epochs.get(key) ?? 0) + 1);
}

/**
 * Records the identity a connection reached (the app store does, at each
 * hello, for every computer). Forgetting its target also forgets this host,
 * even before the first save wrote the target's pointer.
 */
export function noteLiveIdentity(identity: { target: string | null; hostKey: string }): void {
  if (identity.target !== null) reached.set(identity.target, identity.hostKey);
}

/** The saved-threads store, or null when this browser keeps no IndexedDB. */
export function savedThreads(): ThreadCache | null {
  if (threadCache === undefined) {
    const backend = indexedDbBackend();
    threadCache = backend ? new ThreadCache(backend) : null;
    // The app asks for its saved threads as it starts.
    if (backend) startKeptWork();
    if (threadCache) threadCache.onHostGone = forgetImagesOf;
  }
  return threadCache;
}

/** Replaces the store (tests); `null` turns saving off. */
export function replaceSavedThreads(cache: ThreadCache | null): void {
  threadCache = cache;
  if (cache) cache.onHostGone = forgetImagesOf;
  epoch += 1;
  reached.clear();
}

// ---------------------------------------------------------------------------
// Chat images (ADR-297)
//
// They belong to the saved threads: kept only for a computer whose threads
// are, and gone with them, in every way those go. The epochs above fence their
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

/** Keeps an image whose host was at epoch `since` before the download, unless forgotten meanwhile. */
export async function saveImage(image: ImageKey, saved: SavedImage, since: number): Promise<void> {
  const images = savedImages();
  if (!images) return;
  try {
    await swept;
    await images.save(image, saved, () => since === savedThreadsEpoch(image));
  } catch {
    // A full or refused store keeps what it had.
  }
}

async function forgetImagesOf(hostKey: string): Promise<void> {
  await savedImages()
    ?.clearHost(hostKey)
    .catch(() => undefined);
}

/**
 * Changes whenever what `scope` names is forgotten: with everything, by its
 * target or by its host. The counters only grow, so their sum is the same only
 * while none of them moved. After a sign-out in another tab it is NaN, which
 * equals nothing: no save of this tab passes its check again.
 */
export function savedThreadsEpoch({ target, hostKey }: SaveScope = {}): number {
  if (signedOutElsewhere()) return Number.NaN;
  return (
    epoch +
    (target ? (targetEpochs.get(target) ?? 0) : 0) +
    (hostKey ? (hostEpochs.get(hostKey) ?? 0) : 0)
  );
}

/**
 * Forgets every saved thread on this device. Signing out calls it: nothing
 * from an account stays readable after leaving it.
 */
export async function forgetSavedThreads(): Promise<void> {
  epoch += 1;
  tellThreadsForgotten(() => true);
  markForgotten();
  endRefusals((target) => target.startsWith("machine:"));
  const work = forgetAllWork();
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
  await Promise.all([images, work]);
}

/**
 * Forgets what one target (`machine:<id>`, `paired:<daemon key>`) last
 * reached, and that daemon's saved threads, when the person removes or
 * replaces it.
 */
export async function forgetSavedTarget(target: string): Promise<void> {
  const connected = reached.get(target);
  forget(targetEpochs, target);
  if (connected !== undefined) forget(hostEpochs, connected);
  reached.delete(target);
  endRefusals((refused) => refused === target);
  const work = forgetWorkOf(target, connected ?? null);
  tellThreadsForgotten((forgotten) => forgotten === target);
  const cache = savedThreads();
  try {
    await cache?.clearTarget(target);
    if (connected !== undefined) await cache?.clearHost(connected);
  } catch {
    // Storage that refuses the delete refused the writes too.
  }
  await work;
}

/**
 * Deletes what has been hidden long enough: the threads and images of
 * computers that refused this device all that time (`keptDataAccess`). Their
 * records stay, so nothing of them is shown or kept until one is accepted.
 */
export async function forgetLongRefused(): Promise<void> {
  const expired = expiredTargets();
  if (expired.length === 0) return;
  for (const target of expired) forget(targetEpochs, target);
  // Asked again for each row, like the threads below.
  const origins = dropWorkOrigins((target) => targetExpired(target));
  await savedThreads()
    // Asked again as it runs: another tab may just have been accepted.
    ?.leaveTargets(
      (target) => targetExpired(target),
      (gone) => {
        for (const hostKey of gone) forget(hostEpochs, hostKey);
      },
    )
    .catch(() => undefined);
  await origins;
}

/** Forgets one daemon's saved threads by its host key, whatever target reached it. */
export async function forgetSavedHost(hostKey: string): Promise<void> {
  forget(hostEpochs, hostKey);
  const work = forgetWorkOf(null, hostKey);
  await savedThreads()
    ?.clearHost(hostKey)
    .catch(() => undefined);
  await work;
}

/**
 * Forgets saved threads of rein-connect machines no longer in the account,
 * after a complete machine list: a removed computer takes its threads with it.
 */
export function forgetRemovedMachines(machineIds: Iterable<string>): void {
  const keep = new Set(machineIds);
  const gone = (target: string) =>
    target.startsWith("machine:") && !keep.has(target.slice("machine:".length));
  endRefusals(gone);
  // The account's answer, not the person's: unsaved words stay (`keptWork.ts`).
  void dropWorkOrigins(gone);
  tellThreadsForgotten(gone);
  const cache = savedThreads();
  if (!cache) return;
  // A connected computer left the account: nothing it shows may be written
  // back, now or by a save already queued (rule A).
  for (const [target, hostKey] of reached) {
    if (!gone(target)) continue;
    forget(targetEpochs, target);
    forget(hostEpochs, hostKey);
    reached.delete(target);
  }
  void cache
    .keepMachines(keep, (hosts) => {
      for (const hostKey of hosts) forget(hostEpochs, hostKey);
    })
    .catch(() => undefined);
}
