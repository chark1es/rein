import { DRAFT_MAX_AGE_MS, type DraftStorage, isLocalThreadId } from "@/lib/drafts";
import { ATTACHMENT_KEY_PREFIX, boundSpareBytes, freeSpareBytes } from "@/lib/spareBytes";

/**
 * Composer attachments kept on this device, beside the draft text, so a tray
 * survives a reload or restart (ADR-075).
 *
 * A file the daemon has committed is stored as its blob reference: after a
 * reload it is sent by id, never uploaded again. A small one keeps its bytes
 * beside the reference while they fit: the daemon sweeps unsent uploads after
 * a day, while a draft lives 30 days, so a draft reopened later uploads those
 * bytes again instead of asking for the file. A file still uploading (or
 * whose upload failed) is stored with its bytes while they are small, so the
 * reload can finish the upload; a larger one in flight at reload is lost,
 * and its blob reference is stored the moment it commits.
 *
 * Every tray has its own localStorage key. Storage is bounded four ways: a
 * byte cap per file and per tray, a cap on the spare copies across all trays
 * (newest trays keep theirs, `lib/spareBytes.ts`), a cap on stored trays
 * (oldest dropped), and the text drafts' age limit. A write the quota refuses
 * first gives up other trays' spare copies, then stored bytes from the last
 * file back until it fits; when nothing fits, the stored record keeps only
 * the items still in the tray.
 */

export { ATTACHMENT_KEY_PREFIX };
/** Bytes are kept only for files this size or smaller (before base64). */
export const MAX_STORED_FILE_BYTES = 768 * 1024;
/** Bytes stored across one tray, so a few pastes cannot fill the quota. */
export const MAX_STORED_TRAY_BYTES = 1024 * 1024;
export const MAX_STORED_TRAYS = 50;
/** More than a message can carry, for a rewind that put extra back. */
export const MAX_STORED_ITEMS = 20;

export type StoredBlobRef = {
  id: string;
  name: string;
  mime: string;
  size: number;
  /** Whether the daemon made a thumbnail; absent when not known. */
  thumbnail?: boolean;
};

export type StoredAttachment = {
  /**
   * The tray item's own id, stable across reloads. A submission names the
   * items it sent by this id, never by blob id: two chips can hold the same
   * content (the same screenshot pasted twice) and are still two items.
   */
  key?: string;
  name: string;
  mime: string;
  size: number;
  /** Committed on the daemon: restored and sent by id. */
  blob?: StoredBlobRef;
  /**
   * Base64 bytes: of a file not committed yet, so a reload can upload it, or
   * beside `blob`, so a file the daemon swept can be uploaded again.
   */
  data?: string;
};

export type StoredTray = { updatedAt: number; items: StoredAttachment[] };

export type AttachmentStoreOptions = {
  now?: () => number;
  maxAgeMs?: number;
  maxTrays?: number;
};

const TRAY_SEPARATOR = "\u001f";
const THREAD_TRAY_PREFIX = "thread:";
const NEW_THREAD_TRAY_PREFIX = "new-thread:";

/**
 * The tray of one thread's composer. Keyed by host like the text: thread ids
 * only have to be unique on one host.
 */
export function threadTrayKey(host: string, threadId: string): string {
  return `${THREAD_TRAY_PREFIX}${host}${TRAY_SEPARATOR}${threadId}`;
}

/** The tray of one new-thread draft slot on one host. */
export function newThreadTrayKey(host: string, slot: string): string {
  return `${NEW_THREAD_TRAY_PREFIX}${host}${TRAY_SEPARATOR}${slot}`;
}

export function isNewThreadTrayKey(key: string): boolean {
  return key.startsWith(NEW_THREAD_TRAY_PREFIX);
}

/** The host and slot of a new-thread draft's tray; null for any other tray. */
export function parseNewThreadTrayKey(key: string): { host: string; target: string } | null {
  if (!isNewThreadTrayKey(key)) return null;
  const separator = key.indexOf(TRAY_SEPARATOR);
  if (separator < 0) return null;
  return {
    host: key.slice(NEW_THREAD_TRAY_PREFIX.length, separator),
    target: key.slice(separator + TRAY_SEPARATOR.length),
  };
}

/** An optimistic thread's tray stays in memory: its temporary id may be reused. */
export function isPersistentTrayKey(key: string): boolean {
  if (!key.startsWith(THREAD_TRAY_PREFIX)) return true;
  const separator = key.indexOf(TRAY_SEPARATOR);
  return separator < 0 || !isLocalThreadId(key.slice(separator + 1));
}

export function attachmentStorageKey(trayKey: string): string {
  return `${ATTACHMENT_KEY_PREFIX}${encodeURIComponent(trayKey)}`;
}

export function parseAttachmentStorageKey(key: string): string | null {
  if (!key.startsWith(ATTACHMENT_KEY_PREFIX)) return null;
  try {
    return decodeURIComponent(key.slice(ATTACHMENT_KEY_PREFIX.length));
  } catch {
    return null;
  }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return Boolean(value) && typeof value === "object" && !Array.isArray(value);
}

function parseBlobRef(value: unknown): StoredBlobRef | null {
  if (!isRecord(value)) return null;
  const { id, name, mime, size, thumbnail } = value;
  if (typeof id !== "string" || id.length === 0) return null;
  if (typeof name !== "string" || typeof mime !== "string") return null;
  if (typeof size !== "number" || !Number.isFinite(size) || size < 0) return null;
  return { id, name, mime, size, ...(typeof thumbnail === "boolean" ? { thumbnail } : {}) };
}

function parseItem(value: unknown): StoredAttachment | null {
  if (!isRecord(value)) return null;
  const { key, name, mime, size, blob, data } = value;
  if (key !== undefined && (typeof key !== "string" || key.length === 0 || key.length > 128)) {
    return null;
  }
  if (typeof name !== "string" || typeof mime !== "string") return null;
  if (typeof size !== "number" || !Number.isFinite(size) || size < 0) return null;
  const ref = blob === undefined ? null : parseBlobRef(blob);
  if (blob !== undefined && !ref) return null;
  if (data !== undefined && typeof data !== "string") return null;
  // An item with neither can be neither sent nor uploaded.
  if (!ref && (typeof data !== "string" || data.length === 0)) return null;
  return {
    ...(typeof key === "string" ? { key } : {}),
    name,
    mime,
    size,
    ...(ref ? { blob: ref } : {}),
    ...(typeof data === "string" && data.length > 0 ? { data } : {}),
  };
}

export function parseStoredTray(raw: string | null): StoredTray | null {
  if (!raw) return null;
  try {
    const parsed = JSON.parse(raw) as unknown;
    if (!isRecord(parsed)) return null;
    const { updatedAt, items } = parsed;
    if (typeof updatedAt !== "number" || !Number.isFinite(updatedAt)) return null;
    if (!Array.isArray(items)) return null;
    const valid: StoredAttachment[] = [];
    for (const item of items.slice(0, MAX_STORED_ITEMS)) {
      const next = parseItem(item);
      if (next) valid.push(next);
    }
    if (valid.length === 0) return null;
    return { updatedAt, items: valid };
  } catch {
    return null;
  }
}

/**
 * Applies the byte budget: bytes stay only while they fit under the per-file
 * and per-tray caps, files not committed yet first (they need them to survive
 * a reload at all), then committed ones (kept to upload again after a sweep).
 * A committed file over the budget keeps its reference; an uncommitted one
 * over it is left out, since it cannot survive a reload.
 */
export function boundTrayItems(items: StoredAttachment[]): StoredAttachment[] {
  const listed = items.slice(0, MAX_STORED_ITEMS);
  let budget = MAX_STORED_TRAY_BYTES;
  const keepsBytes = new Set<StoredAttachment>();
  for (const committed of [false, true]) {
    for (const item of listed) {
      if (Boolean(item.blob) !== committed || !item.data) continue;
      if (item.size > MAX_STORED_FILE_BYTES || item.size > budget) continue;
      budget -= item.size;
      keepsBytes.add(item);
    }
  }
  const bounded: StoredAttachment[] = [];
  for (const item of listed) {
    const base = {
      ...(item.key === undefined ? {} : { key: item.key }),
      name: item.name,
      mime: item.mime,
      size: item.size,
    };
    const data = keepsBytes.has(item) && item.data ? { data: item.data } : {};
    if (item.blob) bounded.push({ ...base, blob: item.blob, ...data });
    else if (keepsBytes.has(item)) bounded.push({ ...base, ...data });
  }
  return bounded;
}

/** The item a full quota gives up bytes from next, or -1: a committed file's first. */
function nextBytesToDrop(items: StoredAttachment[]): number {
  for (let index = items.length - 1; index >= 0; index -= 1) {
    if (items[index]?.blob && items[index]?.data) return index;
  }
  return items.map((item) => Boolean(item.data)).lastIndexOf(true);
}

/** Base64 of a byte array, in slices so a large file does not overflow the stack. */
export function bytesToBase64(bytes: Uint8Array): string {
  let binary = "";
  const step = 0x8000;
  for (let index = 0; index < bytes.length; index += step) {
    binary += String.fromCharCode(...bytes.subarray(index, index + step));
  }
  return btoa(binary);
}

export function base64ToBytes(data: string): Uint8Array | null {
  try {
    const binary = atob(data);
    const bytes = new Uint8Array(binary.length);
    for (let index = 0; index < binary.length; index += 1) bytes[index] = binary.charCodeAt(index);
    return bytes;
  } catch {
    return null;
  }
}

export function readBrowserStorage(): DraftStorage | null {
  try {
    if (typeof window === "undefined") return null;
    return window.localStorage;
  } catch {
    return null;
  }
}

function attachmentKeys(storage: DraftStorage | null): string[] {
  if (!storage) return [];
  try {
    const keys: string[] = [];
    for (let index = 0; index < storage.length; index += 1) {
      const key = storage.key(index);
      if (key?.startsWith(ATTACHMENT_KEY_PREFIX)) keys.push(key);
    }
    return keys;
  } catch {
    return [];
  }
}

/** A file in a tray this session holds. */
export type LiveTrayFile = {
  key: string;
  name: string;
  /** Storage had it when this tab last loaded or wrote the tray. */
  stored: boolean;
};

/** The trays in memory, where a file too large to store is only. */
export type LiveTrays = {
  keys: () => Iterable<string>;
  files: (trayKey: string) => readonly LiveTrayFile[];
};

let liveTrays: LiveTrays | null = null;

/**
 * `use-attachments.ts` says what it holds once it is loaded. A list of drafts
 * asks here, so it does not load the uploads itself.
 */
export function provideLiveTrays(trays: LiveTrays): void {
  liveTrays = trays;
}

/** The new-thread slots of `hosts` with a tray, stored or in this session. Reads keys only. */
export function newThreadTraySlots(hosts: ReadonlySet<string>): { host: string; target: string }[] {
  const stored = attachmentKeys(readBrowserStorage()).map(parseAttachmentStorageKey);
  const keys = new Set([...stored, ...(liveTrays?.keys() ?? [])]);
  return [...keys].flatMap((key) => {
    const slot = key === null ? null : parseNewThreadTrayKey(key);
    return slot && hosts.has(slot.host) ? [slot] : [];
  });
}

/**
 * The names of the files a box that opens on the tray now would show, and when
 * it was stored. Reads only: no file is decoded, no upload is made, and
 * nothing is removed from storage.
 */
export function peekTray(trayKey: string): { files: { name: string }[]; updatedAt: number } | null {
  let raw: string | null = null;
  try {
    raw = readBrowserStorage()?.getItem(attachmentStorageKey(trayKey)) ?? null;
  } catch {
    // Storage blocked: only what this session holds.
  }
  const tray = parseStoredTray(raw);
  const stored = tray && tray.updatedAt >= Date.now() - DRAFT_MAX_AGE_MS ? tray : null;
  const storedKeys = new Set(stored?.items.map((item) => item.key));
  const live = liveTrays?.files(trayKey) ?? [];
  const liveKeys = new Set(live.map((file) => file.key));
  const files = [
    // One that was stored and is not now was sent or removed in another window.
    ...live.filter((file) => !file.stored || storedKeys.has(file.key)),
    ...(stored?.items ?? []).filter((item) => !item.key || !liveKeys.has(item.key)),
  ].map(({ name }) => ({ name }));
  if (files.length === 0) return null;
  // Not stored yet: from this session, so as new as any.
  return { files, updatedAt: stored?.updatedAt ?? Date.now() };
}

export type AttachmentStore = ReturnType<typeof createAttachmentStore>;

export function createAttachmentStore(
  storage: DraftStorage | null,
  options: AttachmentStoreOptions = {},
) {
  const now = options.now ?? Date.now;
  const maxAgeMs = options.maxAgeMs ?? DRAFT_MAX_AGE_MS;
  const maxTrays = options.maxTrays ?? MAX_STORED_TRAYS;
  let swept = false;

  const storedKeys = () => attachmentKeys(storage);

  function removeKey(key: string): void {
    try {
      storage?.removeItem(key);
    } catch {
      // The next sweep tries again.
    }
  }

  function readKey(key: string): StoredTray | null | "unreadable" {
    if (!storage) return null;
    let raw: string | null;
    try {
      raw = storage.getItem(key);
    } catch {
      return "unreadable";
    }
    if (raw === null) return null;
    const tray = parseStoredTray(raw);
    if (!tray) removeKey(key);
    return tray;
  }

  /** Drops corrupt and expired trays, then the oldest past the cap. Once per load. */
  function sweep(): void {
    if (swept || !storage) return;
    swept = true;
    const cutoff = now() - maxAgeMs;
    const live: { key: string; updatedAt: number }[] = [];
    for (const key of storedKeys()) {
      const tray = readKey(key);
      if (tray === null || tray === "unreadable") continue;
      if (tray.updatedAt < cutoff) {
        removeKey(key);
        continue;
      }
      live.push({ key, updatedAt: tray.updatedAt });
    }
    if (live.length <= maxTrays) return;
    live.sort((a, b) => a.updatedAt - b.updatedAt);
    for (const entry of live.slice(0, live.length - maxTrays)) removeKey(entry.key);
  }

  function read(trayKey: string): StoredTray | null {
    sweep();
    const tray = readKey(attachmentStorageKey(trayKey));
    return tray === "unreadable" ? null : tray;
  }

  /** False when storage refused the tray. */
  function write(trayKey: string, items: StoredAttachment[]): boolean {
    if (!storage) return false;
    sweep();
    const key = attachmentStorageKey(trayKey);
    const bounded = boundTrayItems(items);
    if (bounded.length === 0) {
      removeKey(key);
      return true;
    }
    const updatedAt = now();
    // A full quota: give up bytes from the end, one file at a time, until the
    // tray fits: a committed file's spare copy first, then files that would
    // need them to upload. References (a few bytes each) are never given up.
    let fitting = bounded;
    let written = false;
    // Other trays' spare copies go first: this tray is the one in use.
    let othersFreed = false;
    for (;;) {
      try {
        const tray: StoredTray = { updatedAt, items: fitting };
        storage.setItem(key, JSON.stringify(tray));
        written = true;
        break;
      } catch {
        if (!othersFreed) {
          othersFreed = true;
          if (freeSpareBytes(storage, key)) continue;
        }
        const last = nextBytesToDrop(fitting);
        if (last < 0) break;
        const dropped = fitting[last];
        if (dropped?.blob) {
          const { data: _bytes, ...reference } = dropped;
          fitting = fitting.map((item, index) => (index === last ? reference : item));
        } else {
          fitting = fitting.filter((_, index) => index !== last);
        }
        if (fitting.length === 0) break;
      }
    }
    if (!written) keepLiveSubset(key, bounded);
    // Spare copies across all trays stay within their budget, this one's first.
    else if (fitting.some((item) => item.blob && item.data))
      boundSpareBytes(storage, { keep: key });
    // A new key may push the store past its cap.
    const keys = storedKeys();
    if (keys.length > maxTrays) {
      swept = false;
      sweep();
    }
    return written;
  }

  /**
   * Nothing of the new tray fits. The record already stored is kept, but only
   * the items still in the live tray: an item since sent or removed must not
   * come back after a reload, and an item still there keeps the bytes it had.
   */
  function keepLiveSubset(key: string, live: StoredAttachment[]): void {
    const previous = readKey(key);
    if (previous === "unreadable" || previous === null) return;
    const liveKeys = new Set(live.flatMap((item) => (item.key ? [item.key] : [])));
    const kept = previous.items.filter((item) => item.key !== undefined && liveKeys.has(item.key));
    if (kept.length === previous.items.length) return;
    try {
      if (kept.length === 0) storage?.removeItem(key);
      else storage?.setItem(key, JSON.stringify({ ...previous, items: kept }));
    } catch {
      // Smaller than what is stored and still refused: drop it rather than
      // let a sent file come back.
      removeKey(key);
    }
  }

  function remove(trayKey: string): void {
    removeKey(attachmentStorageKey(trayKey));
  }

  /** Every stored tray key, for clearing trays this session never opened. */
  function trayKeys(): string[] {
    const keys: string[] = [];
    for (const key of storedKeys()) {
      const trayKey = parseAttachmentStorageKey(key);
      if (trayKey !== null) keys.push(trayKey);
    }
    return keys;
  }

  return { read, write, remove, trayKeys };
}
