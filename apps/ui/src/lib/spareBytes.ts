/**
 * Spare file bytes kept with composer drafts (`features/attachments/
 * persistence.ts`): a committed file's small copy, kept beside its blob
 * reference so a draft reopened after the daemon's sweep can upload it again.
 *
 * They are a convenience and share `localStorage` with what is essential: the
 * draft text and device settings. So they are bounded across every stored
 * tray (newest trays win; older ones keep only their references), and any
 * write the quota refuses gives them up before giving up itself.
 *
 * Lives in `lib` with no imports so the draft and setting stores can free
 * space without depending on the attachment feature.
 */

export const ATTACHMENT_KEY_PREFIX = "rein.attachments.v1.";

/** File bytes (before base64) kept as spare copies across all trays. */
export const MAX_SPARE_BYTES = 1536 * 1024;

/** The storage a draft store writes to; `localStorage` in the app. */
export type QuotaStorage = Pick<Storage, "getItem" | "setItem" | "removeItem" | "key" | "length">;

type LooseItem = { blob?: unknown; data?: unknown; size?: unknown; [field: string]: unknown };
type LooseTray = { updatedAt: number; items: LooseItem[]; [field: string]: unknown };

function isSpare(item: LooseItem): boolean {
  return item.blob != null && typeof item.data === "string" && item.data.length > 0;
}

/** File bytes of one spare copy: its size, or what its base64 decodes to. */
function spareBytes(item: LooseItem): number {
  if (typeof item.size === "number" && Number.isFinite(item.size) && item.size >= 0) {
    return item.size;
  }
  return Math.ceil(((item.data as string).length * 3) / 4);
}

function readTray(storage: QuotaStorage, key: string): LooseTray | null {
  try {
    const raw = storage.getItem(key);
    if (!raw) return null;
    const parsed = JSON.parse(raw) as unknown;
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return null;
    const tray = parsed as LooseTray;
    if (!Array.isArray(tray.items) || typeof tray.updatedAt !== "number") return null;
    return tray;
  } catch {
    return null;
  }
}

function trayKeys(storage: QuotaStorage): string[] {
  const keys: string[] = [];
  try {
    for (let index = 0; index < storage.length; index += 1) {
      const key = storage.key(index);
      if (key?.startsWith(ATTACHMENT_KEY_PREFIX)) keys.push(key);
    }
  } catch {
    // Nothing to free when the store cannot be listed.
  }
  return keys;
}

/** Rewrites a tray with its references only; true when it was smaller after. */
function stripSpares(storage: QuotaStorage, key: string, tray: LooseTray): boolean {
  const items = tray.items.map((item) => {
    if (!isSpare(item)) return item;
    const { data: _bytes, ...reference } = item;
    return reference;
  });
  try {
    // A shorter value replacing a longer one; a store that still refuses it
    // keeps the old record, which is no worse than before.
    storage.setItem(key, JSON.stringify({ ...tray, items }));
    return true;
  } catch {
    return false;
  }
}

/**
 * Keeps spare copies within `budget` across all trays: trays are taken
 * newest first (`keep`, the tray just written, before every other), and each
 * tray whose copies no longer fit keeps only its references. True when any
 * tray was rewritten.
 */
export function boundSpareBytes(
  storage: QuotaStorage | null,
  options: { budget?: number; keep?: string } = {},
): boolean {
  if (!storage) return false;
  const budget = options.budget ?? MAX_SPARE_BYTES;
  const trays: { key: string; tray: LooseTray; bytes: number }[] = [];
  for (const key of trayKeys(storage)) {
    const tray = readTray(storage, key);
    if (!tray) continue;
    const bytes = tray.items.filter(isSpare).reduce((sum, item) => sum + spareBytes(item), 0);
    if (bytes > 0) trays.push({ key, tray, bytes });
  }
  trays.sort((a, b) => {
    if (a.key === options.keep) return -1;
    if (b.key === options.keep) return 1;
    return b.tray.updatedAt - a.tray.updatedAt;
  });
  let left = budget;
  let freed = false;
  for (const entry of trays) {
    if (entry.bytes <= left) {
      left -= entry.bytes;
      continue;
    }
    // Once one tray does not fit, every older one keeps references only: a
    // smaller older tray never wins over a newer one.
    left = 0;
    if (stripSpares(storage, entry.key, entry.tray)) freed = true;
  }
  return freed;
}

/**
 * Gives up every spare copy except the tray `keep`'s, to make room for a write
 * the quota refused. True when anything was freed, so the write is worth
 * trying again.
 */
export function freeSpareBytes(storage: QuotaStorage | null, keep?: string): boolean {
  if (!storage) return false;
  let freed = false;
  for (const key of trayKeys(storage)) {
    if (key === keep) continue;
    const tray = readTray(storage, key);
    if (!tray?.items.some(isSpare)) continue;
    if (stripSpares(storage, key, tray)) freed = true;
  }
  return freed;
}

/**
 * Writes a value; when the quota refuses it, the spare file copies kept with
 * attachment trays are given up and the write tried once more. Draft text is
 * what a person typed: it outranks a copy of a file the daemon already has.
 */
export function setFreeingSpares(storage: QuotaStorage, key: string, value: string): void {
  try {
    storage.setItem(key, value);
  } catch (error) {
    if (!freeSpareBytes(storage)) throw error;
    storage.setItem(key, value);
  }
}

const forgetListeners = new Set<() => void>();

/** Runs when signing out forgets every spare copy: in-memory trays drop theirs too. */
export function onSpareBytesForgotten(listener: () => void): () => void {
  forgetListeners.add(listener);
  return () => forgetListeners.delete(listener);
}

/**
 * Leaving the account forgets every spare copy, stored or in memory: raw file
 * contents do not outlive the session that attached them. The references (and
 * the draft text) stay, as they always have across a sign-out.
 */
export function forgetSpareBytes(storage: QuotaStorage | null = browserStorage()): void {
  freeSpareBytes(storage);
  for (const listener of [...forgetListeners]) {
    try {
      listener();
    } catch {
      // One tray store's cleanup never stops the rest.
    }
  }
}

/** The app's `localStorage`, or null where there is none or it is blocked. */
export function browserStorage(): QuotaStorage | null {
  try {
    if (typeof window === "undefined") return null;
    return window.localStorage;
  } catch {
    return null;
  }
}
