import type { Attachment, ThreadId } from "@/gen";
import { hostRefused, keptDataAccess } from "./refusals";

/**
 * Replies the outbox holds, kept on this device across reloads (ADR-093).
 *
 * A reply the person sent while the computer was out of reach, or whose
 * answer a drop lost, lives in the outbox in memory. This keeps a copy per
 * (host, thread) in localStorage, the storage drafts use, written when the
 * reply is held and removed when the daemon accepts it or the person
 * discards it. On the next start the outbox takes them back as rows and
 * resends them under the same id where that is safe.
 *
 * Every storage call is guarded: a locked-down webview keeps the outbox in
 * memory only, as before.
 */

export const HELD_REPLY_KEY_PREFIX = "rein.heldReplies.v1.";
/** Most replies kept per thread, matching the outbox's own limit. */
export const MAX_HELD_PER_THREAD = 20;
/** A held reply older than this is dropped when the app loads, as a draft is. */
export const HELD_REPLY_MAX_AGE_MS = 30 * 24 * 60 * 60 * 1000;
/** One older than this is not sent by itself any more: it comes back as Not sent. */
export const HELD_REPLY_RESEND_MS = 7 * 24 * 60 * 60 * 1000;

/** Where a held reply stood when it was last written. */
export type HeldStatus = "waiting" | "gaveUp" | "refused" | "uncertain";

/** One held reply, as stored. */
export type HeldReply = {
  /** The client message id it is sent under. */
  clientMessageId: string;
  text: string;
  attachments: Attachment[];
  /** When the person sent it (the row's time). */
  at: string;
  /** When it first waited; the give-up clock runs from here. */
  since: number;
  daemonMachineId: string | null;
  /**
   * The computer the thread is on (ADR-115), as the app keys it. Missing on a
   * reply kept before the app connected to several computers at once: it is
   * read as the computer in front at the start.
   */
  machine?: string;
  maybeSent: boolean;
  maybeSentUnkeyed: boolean;
  status: HeldStatus;
  /** It was meant to steer the turn `observedTurn` names, not to follow it. */
  steer?: boolean;
  observedTurn?: string | null;
};

/** One thread's held replies, as `readAllHeldReplies` returns them. */
export type HeldThread = { host: string; threadId: ThreadId; replies: HeldReply[] };

/** The storage held replies use; `undefined` means the browser's. */
let injected: HeldReplyStorage | null | undefined;

/** The part of `Storage` held replies need. */
export type HeldReplyStorage = Pick<
  Storage,
  "getItem" | "setItem" | "removeItem" | "key" | "length"
>;

/** Points held replies at another storage, or back at the browser's; for tests. */
export function setHeldReplyStorageForTests(next: HeldReplyStorage | null | undefined): void {
  injected = next;
}

function storage(): HeldReplyStorage | null {
  if (injected !== undefined) return injected;
  try {
    if (typeof window === "undefined") return null;
    return window.localStorage;
  } catch {
    return null;
  }
}

/** A key part with its dots encoded too, so the separator stays unique. */
function encodePart(part: string): string {
  return encodeURIComponent(part).replaceAll(".", "%2E");
}

function keyFor(host: string, threadId: ThreadId): string {
  return `${HELD_REPLY_KEY_PREFIX}${encodePart(host)}.${encodePart(threadId)}`;
}

function parseKey(key: string): { host: string; threadId: ThreadId } | null {
  if (!key.startsWith(HELD_REPLY_KEY_PREFIX)) return null;
  const parts = key.slice(HELD_REPLY_KEY_PREFIX.length).split(".");
  if (parts.length !== 2) return null;
  try {
    return {
      host: decodeURIComponent(parts[0] ?? ""),
      threadId: decodeURIComponent(parts[1] ?? ""),
    };
  } catch {
    return null;
  }
}

function isHeldReply(value: unknown): value is HeldReply {
  if (typeof value !== "object" || value === null) return false;
  const reply = value as Partial<HeldReply>;
  return (
    typeof reply.clientMessageId === "string" &&
    typeof reply.text === "string" &&
    Array.isArray(reply.attachments) &&
    typeof reply.at === "string" &&
    typeof reply.since === "number" &&
    typeof reply.maybeSent === "boolean" &&
    typeof reply.maybeSentUnkeyed === "boolean" &&
    (reply.machine === undefined || typeof reply.machine === "string") &&
    (reply.steer === undefined || typeof reply.steer === "boolean") &&
    (reply.observedTurn === undefined ||
      reply.observedTurn === null ||
      typeof reply.observedTurn === "string") &&
    (reply.status === "waiting" ||
      reply.status === "gaveUp" ||
      reply.status === "refused" ||
      reply.status === "uncertain")
  );
}

function readKey(store: HeldReplyStorage, key: string): HeldReply[] {
  try {
    const raw = store.getItem(key);
    if (!raw) return [];
    const parsed: unknown = JSON.parse(raw);
    return Array.isArray(parsed) ? parsed.filter(isHeldReply) : [];
  } catch {
    return [];
  }
}

function writeKey(store: HeldReplyStorage, key: string, replies: HeldReply[]): void {
  try {
    if (replies.length === 0) store.removeItem(key);
    else store.setItem(key, JSON.stringify(replies));
  } catch {
    // A full or locked store keeps the reply in memory only.
  }
}

/**
 * Writes (or rewrites) one held reply. A thread keeps its newest
 * [`MAX_HELD_PER_THREAD`]; an older one past that is no longer kept.
 */
export function saveHeldReply(host: string, threadId: ThreadId, reply: HeldReply): void {
  const store = storage();
  if (!store) return;
  const key = keyFor(host, threadId);
  const kept = readKey(store, key);
  const index = kept.findIndex((held) => held.clientMessageId === reply.clientMessageId);
  // A rewrite keeps the reply's place, so the stored order stays the order
  // the replies were written in.
  const next =
    index >= 0 ? kept.map((held, at) => (at === index ? reply : held)) : [...kept, reply];
  writeKey(store, key, next.slice(-MAX_HELD_PER_THREAD));
}

/** Forgets one held reply: the daemon accepted it, or the person discarded it. */
export function removeHeldReply(host: string, threadId: ThreadId, clientMessageId: string): void {
  const store = storage();
  if (!store) return;
  const key = keyFor(host, threadId);
  const kept = readKey(store, key);
  const left = kept.filter((held) => held.clientMessageId !== clientMessageId);
  if (left.length !== kept.length) writeKey(store, key, left);
}

/**
 * Every held reply on this device, oldest first per thread; stale ones go. One
 * for a computer that refuses this device stays however old it is: it could
 * neither be sent nor seen meanwhile (ADR-297).
 */
export function readAllHeldReplies(now = Date.now()): HeldThread[] {
  const store = storage();
  if (!store) return [];
  const keys: string[] = [];
  try {
    for (let index = 0; index < store.length; index += 1) {
      const key = store.key(index);
      if (key?.startsWith(HELD_REPLY_KEY_PREFIX)) keys.push(key);
    }
  } catch {
    return [];
  }
  const threads: HeldThread[] = [];
  for (const key of keys) {
    const target = parseKey(key);
    const replies = readKey(store, key);
    const fresh = replies
      .filter(
        (reply) =>
          now - reply.since < HELD_REPLY_MAX_AGE_MS ||
          (target !== null && hostRefused(target.host)) ||
          (reply.machine !== undefined && keptDataAccess(reply.machine) !== "use"),
      )
      .map((reply) =>
        reply.status === "waiting" && now - reply.since >= HELD_REPLY_RESEND_MS
          ? { ...reply, status: "gaveUp" as const }
          : reply,
      );
    if (fresh.length !== replies.length) writeKey(store, key, fresh);
    if (target && fresh.length > 0) threads.push({ ...target, replies: fresh });
  }
  return threads;
}
