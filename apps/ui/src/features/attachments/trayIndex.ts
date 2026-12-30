/** Saved drafts list file names without loading the composer's byte conversion and writes. */
import { DRAFT_MAX_AGE_MS, type DraftStorage, isLocalThreadId } from "@/lib/drafts";
import { threadPlace } from "@/lib/keptHost";
import { ATTACHMENT_KEY_PREFIX } from "@/lib/spareBytes";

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

const TRAY_SEPARATOR = "\u001f";
const THREAD_TRAY_PREFIX = "thread:";
const NEW_THREAD_TRAY_PREFIX = "new-thread:";

/**
 * The tray of one thread's composer. Keyed by host like the text: thread ids
 * only have to be unique on one host.
 */
export function threadTrayKey(host: string, threadId: string): string {
  return `${THREAD_TRAY_PREFIX}${threadPlace(host, threadId).join(TRAY_SEPARATOR)}`;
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

/** The host a tray is kept under; null for one that names none. */
export function trayHost(key: string): string | null {
  const end = key.indexOf(TRAY_SEPARATOR);
  return end < 0 ? null : key.slice(key.indexOf(":") + 1, end);
}

/** The thread a tray is for; null for a next thread's. */
export function trayThread(key: string): string | null {
  if (!key.startsWith(THREAD_TRAY_PREFIX)) return null;
  return key.slice(key.indexOf(TRAY_SEPARATOR) + 1);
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

export function readBrowserStorage(): DraftStorage | null {
  try {
    if (typeof window === "undefined") return null;
    return window.localStorage;
  } catch {
    return null;
  }
}

export function attachmentKeys(storage: DraftStorage | null): string[] {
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
