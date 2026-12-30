/**
 * This device's one saved-threads store (ADR-094), and the ways to forget it.
 *
 * Kept apart from the app store so account code can forget saved threads
 * without loading the whole store. Saves and forgets are ordered in the
 * databases themselves (`fence.ts`): a save needs the pass its connection got at
 * its hello ({@link reachSaved}), and a forget, in any tab, ends every pass from
 * before it. Chat images and work kept from the IDE (`keptWork.ts`) follow the
 * same rule, each in a database of its own.
 */

import { newestOld } from "../../keptHost";
import { keptComputers, ownersOf } from "../keptComputers";
import {
  endRefusals,
  expiredTargets,
  forgetRefusal,
  noteLeft,
  noteReplaced,
  refusalOf,
  setSignedOutElsewhere,
  targetExpired,
} from "../refusals";
import { closeDatabasesWhile, guarded, IMAGES, indexedDbBackend } from "./backend";
import type { Pass } from "./fence";
import { tellThreadsForgotten } from "./forgotten";
import {
  DESKTOP_IMAGE_LIMITS,
  ImageCache,
  type ImageKey,
  PHONE_IMAGE_LIMITS,
  type SavedImage,
} from "./imageCache";
import {
  dropWorkFromBefore,
  dropWorkOrigins,
  forgetAllWork,
  forgetWorkOf,
  leaveAllWork,
  startKeptWork,
  workAccount,
} from "./keptWork";
import { ThreadCache } from "./threadCache";

/** The store; `undefined` until first asked for, `null` where there is none. */
let threadCache: ThreadCache | null | undefined;
/**
 * Names the last sign-out on this device, for every tab of it. A tab that
 * finds another one than it knew was left open across a sign-out made in
 * another tab: it saves nothing more until it is loaded again, or signs out
 * itself.
 */
const FORGOTTEN_KEY = "rein.saved.forgotten";

/** What was so at that sign-out: a {@link Leaving}. */
const LEAVING_KEY = "rein.saved.left";

type Leaving = {
  /** The sign-out it is about. */
  mark: string;
  /** When the last of what an older build kept was written, by the clock of then ({@link newestOld}). */
  newest: number;
  /** This device's row in the account that ended; null where that was not known. */
  device: string | null;
  /** What {@link hereSince} said for that account. */
  since: number | null;
};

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
  const leaving: Leaving = { mark, newest: newestOld(), device: row(), since: hereSince() };
  try {
    if (typeof window === "undefined") return;
    window.localStorage.setItem(FORGOTTEN_KEY, mark);
    knownMark = mark;
    window.localStorage.setItem(LEAVING_KEY, JSON.stringify(leaving));
  } catch {
    // A locked-down webview has no other tab to tell.
  }
}

/** Whether another tab signed this device out since this one was loaded or signed out itself. */
export function signedOutElsewhere(): boolean {
  const mark = forgottenMark();
  return mark !== null && mark !== knownMark;
}
setSignedOutElsewhere(signedOutElsewhere);

/** Somebody signed in here after that. The databases stay closed until the page is loaded again. */
let isOver = false;

/**
 * Whether this page is left over from a session that another tab ended. What the
 * databases hold is the next one's then, also once that is this page's own: what it
 * knows of them, and its connections' leave to write, is from before.
 */
export function isLeftOver(): boolean {
  return isOver || signedOutElsewhere();
}
closeDatabasesWhile(isLeftOver);

/** The last sign-out this tab knows of: what it keeps for the account is kept under it. */
export function accountMark(): string | null {
  return knownMark;
}

/** What was noted at that sign-out; null where storage did not take it. */
function lastLeaving(): Leaving | null {
  try {
    const noted = JSON.parse(window.localStorage.getItem(LEAVING_KEY) ?? "null") as Leaving | null;
    return noted !== null && noted.mark === knownMark ? noted : null;
  } catch {
    return null;
  }
}

/**
 * When that sign-out was; null when none is known of. Not before what an older build had
 * kept by then: a clock that was ahead dated it later.
 */
function signedOutAt(): number | null {
  const at = Number.parseInt(knownMark?.split("-")[0] ?? "", 36);
  return Number.isNaN(at) ? null : Math.max(at, lastLeaving()?.newest ?? 0);
}

let arrival: () => number | null = () => null;
let row: () => string | null = () => null;

/**
 * The account's store says since when nobody but the account of now can have been here,
 * and which row this device has in it: the same one after a sign-out, and never another
 * account's.
 */
export function setAccountArrival(came: () => number | null, device: () => string | null): void {
  arrival = came;
  row = device;
}

/**
 * From when on what is kept without a name can only be of whoever is here now; null
 * where nobody else is known to have been. The last sign-out says it, and for an account
 * also when this device came to it: a build from before that noted no sign-out. Where the
 * account that signed out last is back, that sign-out parts nobody's words.
 */
export function hereSince(): number | null {
  const last = lastLeaving();
  if (last?.device && last.device === row()) return last.since ?? null;
  const [left, came] = [signedOutAt(), arrival()];
  return left === null || came === null ? (left ?? came) : Math.max(left, came);
}

/**
 * A hello named the daemon a computer's connection reached. Returns the pass its
 * saves need; null when nothing may be saved: there is no store, or another tab
 * signed this device out. `target` names the way in, when that is trusted.
 */
export function reachSaved(target: string | null, hostKey: string): Pass | null {
  if (signedOutElsewhere()) return null;
  savedImages()?.reach(target, hostKey);
  return savedThreads()?.reach(target, hostKey) ?? null;
}

/** The saved-threads store, or null when this browser keeps no IndexedDB. */
export function savedThreads(): ThreadCache | null {
  if (threadCache === undefined) {
    const backend = indexedDbBackend();
    threadCache = backend ? new ThreadCache(guarded(backend)) : null;
    // The app asks for its saved threads as it starts.
    if (backend) startKeptWork();
    if (threadCache) followHosts(threadCache);
  }
  return threadCache;
}

/** Images go with the threads they belong to, and by the same rule. */
function followHosts(threads: ThreadCache): void {
  threads.onHostGone = async (hostKey) => {
    await savedImages()
      ?.clearHost(hostKey)
      .catch(() => undefined);
  };
  // A computer added again meanwhile only has its images downloaded once more.
  threads.onForgotten = async (names) => {
    await savedImages()
      ?.forget(names)
      .catch(() => undefined);
  };
}

/** Replaces the store (tests); `null` turns saving off. */
export function replaceSavedThreads(cache: ThreadCache | null): void {
  threadCache = cache;
  if (cache) followHosts(cache);
}

// ---------------------------------------------------------------------------
// Chat images (ADR-297)
//
// They belong to the saved threads: kept only for a computer whose threads
// are, and gone with them, in every way those go.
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
      ? new ImageCache(guarded(backend), phone ? PHONE_IMAGE_LIMITS : DESKTOP_IMAGE_LIMITS)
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

/**
 * Leave to keep an image that is about to be downloaded, or null when none may
 * be. A sign-out or a removal during the download ends it.
 */
export function savedImagePass(hostKey: string): Pass | null {
  return signedOutElsewhere() ? null : (savedImages()?.pass(hostKey) ?? null);
}

/** Keeps an image by the pass taken before its download. */
export async function saveImage(
  image: ImageKey,
  saved: SavedImage,
  pass: Pass | null = savedImagePass(image.hostKey),
): Promise<void> {
  const images = savedImages();
  if (!images || !pass || signedOutElsewhere()) return;
  try {
    await swept;
    await images.save(image, saved, pass);
  } catch {
    // A full or refused store keeps what it had.
  }
}

/**
 * Forgets every saved thread on this device. Signing out calls it: nothing
 * from an account stays readable after leaving it.
 */
export async function forgetSavedThreads(): Promise<void> {
  tellThreadsForgotten(() => true);
  markForgotten();
  // They are emptied, and this page starts anew with them.
  isOver = false;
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
 * This tab's account ends after another tab signed it out: what is stored by now
 * belongs to whoever signed in since. Only what this tab holds in memory goes.
 */
export function leaveSavedThreads(): void {
  tellThreadsForgotten(() => true);
  leaveAllWork();
}

/**
 * Somebody signs in in this tab: what is stored is this tab's again, also when
 * another one had signed it out. The databases only once the page is loaded again
 * ({@link isLeftOver}).
 */
export function joinStoredAccount(): void {
  isOver ||= signedOutElsewhere();
  knownMark = forgottenMark();
}

/**
 * Forgets what one target (`machine:<id>`, `paired:<daemon key>`) last
 * reached, and that daemon's saved threads, when the person removes or
 * replaces it. In a window left over from before a sign-out in another one, only what it
 * holds itself: what is stored is the next session's by then.
 */
export async function forgetSavedTarget(target: string): Promise<void> {
  if (signedOutElsewhere()) {
    void forgetWorkOf(target, null, true);
    tellThreadsForgotten((forgotten) => forgotten === target);
    return;
  }
  forgetRefusal(target);
  const at = Date.now();
  const work = forgetWorkOf(target, null);
  tellThreadsForgotten((forgotten) => forgotten === target);
  // Storage that refuses the delete refused the writes too.
  const names = await savedThreads()
    ?.clearTarget(target)
    .catch(() => []);
  // The same daemon's work, whichever way it was reached. The images went first,
  // and the computer may be back by now.
  const others = (names ?? []).filter((name) => name !== target);
  await Promise.all([work, ...others.map((name) => dropWorkFromBefore(name, at))]);
}

/**
 * Another pairing takes the place of `target`'s, or a daemon at an address does:
 * the person did not remove that computer. What was saved of it goes, and what
 * they wrote and did not send or save is kept, and offered under its name (ADR-323).
 * The transport says so again with each handshake, which changes nothing.
 */
export async function leaveReplacedPairing(target: string): Promise<void> {
  if (refusalOf(target)?.replaced !== true) {
    const [owner = ""] = ownersOf(target);
    const known = keptComputers()[owner];
    noteReplaced(target, { name: known?.name ?? "", host: known?.hosts[0] ?? null });
  }
  const is = (other: string) => other === target;
  const origins = dropWorkOrigins(is);
  tellThreadsForgotten(is);
  await savedThreads()
    ?.clearTarget(target)
    .catch(() => []);
  await origins;
}

/**
 * Deletes what has been hidden long enough: the threads and images of
 * computers that refused this device all that time (`keptDataAccess`). Their
 * records stay, so nothing of them is shown or kept until one is accepted.
 */
export async function forgetLongRefused(): Promise<void> {
  // What is stored is the next session's once another tab signed this device out.
  if (signedOutElsewhere() || expiredTargets().length === 0) return;
  // Asked again as each runs: another tab may just have been accepted. One that waits
  // past a sign-out in another tab finds the databases closed.
  const origins = dropWorkOrigins((target) => targetExpired(target));
  await savedThreads()
    ?.leaveTargets((target) => targetExpired(target))
    .catch(() => undefined);
  await origins;
}

/** Forgets one daemon's saved threads by its host key, whatever target reached it. */
export async function forgetSavedHost(hostKey: string): Promise<void> {
  const work = forgetWorkOf(null, hostKey);
  await savedThreads()
    ?.clearHost(hostKey)
    .catch(() => undefined);
  await work;
}

/**
 * The account this device is signed in to when a question goes out to it. What
 * it answers is about that account's computers only, and may come after a
 * sign-out, and a sign-in as somebody else, made in another tab.
 */
export type AskedAccount = { mark: string | null; threads: Pass | null; work: Pass };

/** Null when another tab signed this device out: nothing it is told counts here any more. */
export function askedAccount(): AskedAccount | null {
  if (signedOutElsewhere()) return null;
  return { mark: knownMark, threads: savedThreads()?.account() ?? null, work: workAccount() };
}

/**
 * Forgets saved threads of rein-connect machines no longer in the account,
 * after a complete machine list: a removed computer takes its threads with it.
 * Only while the account is the one the list was `asked` of. Each database is
 * asked again inside its own transaction.
 */
export function forgetRemovedMachines(
  machineIds: Iterable<string>,
  asked: AskedAccount | null = askedAccount(),
): void {
  const isSameAccount = () => asked !== null && !signedOutElsewhere() && knownMark === asked.mark;
  if (asked === null || !isSameAccount()) return;
  const keep = new Set(machineIds);
  const gone = (target: string) =>
    target.startsWith("machine:") && !keep.has(target.slice("machine:".length));
  // The account's answer, not the person's: what they wrote and did not send is
  // kept, and offered under the name of the computer that left.
  noteLeft(gone);
  void dropWorkOrigins(gone, asked.work).then((left) => {
    if (left.length > 0 && isSameAccount()) noteLeft(gone, left);
  });
  tellThreadsForgotten(gone);
  void savedThreads()
    ?.keepMachines(keep, asked.threads ?? undefined)
    .catch(() => undefined);
}
