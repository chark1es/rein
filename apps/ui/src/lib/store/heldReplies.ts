import type { Attachment, ThreadId } from "@/gen";
import { hostRefused, refuses } from "./refusals";

/**
 * Replies the outbox holds, kept on this device across reloads (ADR-093).
 *
 * A reply the person sent while the computer was out of reach, or whose
 * answer a drop lost, lives in the outbox in memory. This keeps a copy of each
 * in localStorage, the storage drafts use, written when the reply is held and
 * removed when the daemon accepts it or the person discards it. On the next
 * start the outbox takes them back as rows and resends them under the same id
 * where that is safe.
 *
 * Each reply has a record of its own, so keeping one never reads or rewrites
 * another (ADR-315). Before that a thread's replies were one list, written back
 * with every change: a read that failed once left only the newest. Such a list
 * is still read, and changed only after it was read whole. What this build
 * does not know in it stays as it is.
 *
 * Every storage call is guarded: a locked-down webview keeps the outbox in
 * memory only, and `saveHeldReply` says so.
 */

export const HELD_REPLY_KEY_PREFIX = "rein.heldReplies.v1.";
/** A held reply older than this is dropped when the app loads, as a draft is. */
export const HELD_REPLY_MAX_AGE_MS = 30 * 24 * 60 * 60 * 1000;
/** One older than this is not sent by itself any more: it comes back as Not sent. */
export const HELD_REPLY_RESEND_MS = 7 * 24 * 60 * 60 * 1000;

/** Where a held reply stood when it was last written. */
export type HeldStatus = "waiting" | "gaveUp" | "refused" | "uncertain";

/**
 * The computer behind a connection, as this device knows it without asking the
 * computer in use now: what its data is kept under (`machine:<id>`, or a direct
 * pairing's `paired:<pinned key>`), and the journal its hello named. Null for
 * what was not known.
 */
export type ComputerIdentity = { target: string | null; hostKey: string | null };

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
  /**
   * Its place among the replies of its thread, larger for a later one. `since` does
   * not say that for good: a start gives a reply a new clock. Missing on a reply an
   * older build kept, where `since` has to do.
   */
  order?: number;
  daemonMachineId: string | null;
  /**
   * The computer the thread is on (ADR-115), as the app keys it. Missing on a
   * reply kept before the app connected to several computers at once: it is
   * read as the computer in front at the start.
   */
  machine?: string;
  /**
   * Whom it was written for. `machine` alone does not say for a direct pairing:
   * that is `local`, whichever computer it is with. Missing on a reply an older
   * build kept.
   */
  identity?: ComputerIdentity;
  maybeSent: boolean;
  maybeSentUnkeyed: boolean;
  /**
   * The run of the daemon it may have arrived at (`ReinClient.history`). Missing with
   * `maybeSent` on a reply an older build sent: no run is known to have it.
   */
  sentTo?: string;
  status: HeldStatus;
  /** It was meant to steer the turn `observedTurn` names, not to follow it. */
  steer?: boolean;
  observedTurn?: string | null;
};

/** One thread's held replies, as `readAllHeldReplies` returns them. */
export type HeldThread = { host: string; threadId: ThreadId; replies: HeldReply[] };

/** Where a reply stands among those of its thread. */
export const heldOrder = ({ order, since }: Pick<HeldReply, "order" | "since">): number =>
  order ?? since;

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

/** Null where there is none at all; throws where the browser refuses it. */
function openStorage(): HeldReplyStorage | null {
  if (injected !== undefined) return injected;
  return typeof window === "undefined" ? null : window.localStorage;
}

function storage(): HeldReplyStorage | null {
  try {
    return openStorage();
  } catch {
    return null;
  }
}

/** A key part with its dots encoded too, so the separator stays unique. */
function encodePart(part: string): string {
  return encodeURIComponent(part).replaceAll(".", "%2E");
}

/** What a thread's keys start with, and the key of its list from before ADR-315. */
function threadKey(host: string, threadId: ThreadId): string {
  return `${HELD_REPLY_KEY_PREFIX}${encodePart(host)}.${encodePart(threadId)}`;
}

function recordKey(host: string, threadId: ThreadId, clientMessageId: string): string {
  return `${threadKey(host, threadId)}.${encodePart(clientMessageId)}`;
}

/** Whose key it is; `id` is null for a thread's old list. */
function parseKey(key: string): { host: string; threadId: ThreadId; id: string | null } | null {
  const parts = key.slice(HELD_REPLY_KEY_PREFIX.length).split(".");
  if (parts.length !== 2 && parts.length !== 3) return null;
  try {
    const [host = "", threadId = "", id = null] = parts.map(decodeURIComponent);
    return { host, threadId, id };
  } catch {
    return null;
  }
}

function isIdentity(value: unknown): value is ComputerIdentity {
  if (typeof value !== "object" || value === null) return false;
  const { target, hostKey } = value as Partial<ComputerIdentity>;
  return [target, hostKey].every((name) => name === null || typeof name === "string");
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
    (reply.order === undefined || typeof reply.order === "number") &&
    typeof reply.maybeSent === "boolean" &&
    typeof reply.maybeSentUnkeyed === "boolean" &&
    (reply.sentTo === undefined || typeof reply.sentTo === "string") &&
    (reply.machine === undefined || typeof reply.machine === "string") &&
    (reply.identity === undefined || isIdentity(reply.identity)) &&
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

/**
 * In a record's place: this reply is over with, but the old list that still
 * has it could not be changed. It must not come back, or it could go twice.
 */
const GONE = "gone";

/**
 * In a record's place where no database can note it: a daemon has this reply. Another
 * window that still shows it must not send it again, whatever the person presses there.
 */
type Accepted = { acceptedAt: number };
const isAccepted = (record: unknown): record is Accepted =>
  typeof (record as Partial<Accepted> | null | undefined)?.acceptedAt === "number";

/** What a key holds, or undefined when it holds nothing. Throws when it cannot be read. */
function readKey(store: HeldReplyStorage, key: string): unknown {
  const raw = store.getItem(key);
  return raw === null ? undefined : (JSON.parse(raw) as unknown);
}

/** Whether a key holds the mark, asked twice: a read that fails once does not say no. */
function holdsAccepted(store: HeldReplyStorage, key: string): boolean {
  try {
    return isAccepted(readKey(store, key));
  } catch {
    try {
      return isAccepted(readKey(store, key));
    } catch {
      return false;
    }
  }
}

/** A thread's old list, all of it. Throws unless it could be read whole. */
function readList(store: HeldReplyStorage, key: string): unknown[] {
  const list = readKey(store, key);
  if (list === undefined) return [];
  if (Array.isArray(list)) return list;
  // i18n-ignore-next-line: caught here, never shown
  throw new Error("not a list of held replies");
}

function writeList(store: HeldReplyStorage, key: string, list: readonly unknown[]): void {
  if (list.length === 0) store.removeItem(key);
  else store.setItem(key, JSON.stringify(list));
}

/** The copy that is there, with what became of the reply and nothing else. */
function asItWas(there: HeldReply, { maybeSent, maybeSentUnkeyed, status }: HeldReply): HeldReply {
  const { sentTo: _run, ...kept } = there;
  return { ...kept, maybeSent, maybeSentUnkeyed, status };
}

/**
 * Writes (or rewrites) one held reply. False when the browser refused: the
 * reply is then only in memory, and goes when the app closes. False as well when it may
 * have left, and the old list still says to an older build that it never did, or cannot
 * be read. False, with nothing written, where a daemon has it by now: that note is not
 * written over.
 */
export function saveHeldReply(host: string, threadId: ThreadId, reply: HeldReply): boolean {
  try {
    const store = openStorage();
    if (!store) return true;
    const key = recordKey(host, threadId, reply.clientMessageId);
    if (holdsAccepted(store, key)) return false;
    try {
      store.setItem(key, JSON.stringify(reply));
    } catch (error) {
      // A full storage takes what is no longer than before: that it left is what counts.
      const there = readKey(store, key);
      if (!reply.maybeSent || !isHeldReply(there)) throw error;
      store.setItem(key, JSON.stringify(asItWas(there, reply)));
    }
    return noteInList(store, threadKey(host, threadId), reply) || !reply.maybeSent;
  } catch {
    return false;
  }
}

/**
 * A build from before ADR-315 reads the old list alone. Where that has the reply, it says
 * the same as the record: that it left already, or such a build would send it once more.
 * False where the list has it and could not be written, or does not say whether it has it.
 */
function noteInList(store: HeldReplyStorage, key: string, reply: HeldReply): boolean {
  const read = (): unknown[] | null => {
    try {
      return readList(store, key);
    } catch {
      return null;
    }
  };
  // The second look is for a refusal that was over at once.
  const list = read() ?? read();
  if (list === null) return false;
  const isIt = (held: unknown): held is HeldReply =>
    isHeldReply(held) && held.clientMessageId === reply.clientMessageId;
  if (!list.some(isIt)) return true;
  const written = (next: (held: HeldReply) => HeldReply): boolean => {
    try {
      writeList(
        store,
        key,
        list.map((held) => (isIt(held) ? next(held) : held)),
      );
      return true;
    } catch {
      return false;
    }
  };
  // A full storage takes what is no longer than before.
  return written(() => reply) || written((held) => asItWas(held, reply));
}

/** Forgets one held reply: the daemon accepted it, or the person discarded it. */
export function removeHeldReply(host: string, threadId: ThreadId, clientMessageId: string): void {
  const store = storage();
  if (!store) return;
  const record = recordKey(host, threadId, clientMessageId);
  try {
    const list = threadKey(host, threadId);
    const all = readList(store, list);
    const left = all.filter(
      (held) => !isHeldReply(held) || held.clientMessageId !== clientMessageId,
    );
    if (left.length !== all.length) writeList(store, list, left);
    if (!isHeldReplyAccepted(host, threadId, clientMessageId)) store.removeItem(record);
  } catch {
    // That a daemon has it says more, and keeps it out of the old list as well.
    if (isHeldReplyAccepted(host, threadId, clientMessageId)) return;
    try {
      store.setItem(record, JSON.stringify(GONE));
    } catch {
      // Nothing can be written: it was marked as maybe sent before it went.
    }
  }
}

/** Notes that a daemon has the reply, where the database cannot ({@link Accepted}). */
export function noteHeldReplyAccepted(host: string, threadId: ThreadId, id: string): void {
  try {
    const accepted: Accepted = { acceptedAt: Date.now() };
    openStorage()?.setItem(recordKey(host, threadId, id), JSON.stringify(accepted));
  } catch {
    // Nothing on this device can be written.
  }
}

export function isHeldReplyAccepted(host: string, threadId: ThreadId, id: string): boolean {
  try {
    const store = openStorage();
    return store !== null && holdsAccepted(store, recordKey(host, threadId, id));
  } catch {
    return false;
  }
}

/** The id of the reply whose stored copy `key` is; null for any other key. */
export function heldReplyIdIn(key: string): string | null {
  return key.startsWith(HELD_REPLY_KEY_PREFIX) ? (parseKey(key)?.id ?? null) : null;
}

/**
 * What a reply's stored copy says now; another window can have changed it.
 *
 * - `over`: accepted, or discarded. There is no copy any more, or a mark in its place.
 * - `unread`: storage does not say. That is not "never sent": the copy may tell of a
 *   send that a daemon without message ids would take a second time.
 * - Else whether it may have reached a daemon, and one that knows no repeats.
 */
export type HeldCopy =
  | "over"
  | "unread"
  | Pick<HeldReply, "maybeSent" | "maybeSentUnkeyed" | "sentTo">;

export function heldReplyCopy(host: string, threadId: ThreadId, clientMessageId: string): HeldCopy {
  try {
    const store = openStorage();
    if (!store) return { maybeSent: false, maybeSentUnkeyed: false };
    const record = readKey(store, recordKey(host, threadId, clientMessageId));
    if (record === GONE || isAccepted(record)) return "over";
    if (record !== undefined) return isHeldReply(record) ? record : "unread";
    const listed = readList(store, threadKey(host, threadId)).find(
      (held) => isHeldReply(held) && held.clientMessageId === clientMessageId,
    );
    return isHeldReply(listed) ? listed : "over";
  } catch {
    return "unread";
  }
}

/** The id of every reply with a stored copy here; null where storage does not say. */
export function storedReplyIds(): Set<string> | null {
  try {
    const store = openStorage();
    const ids = new Set<string>();
    for (let index = 0; index < (store?.length ?? 0); index += 1) {
      const key = store?.key(index);
      const target = key?.startsWith(HELD_REPLY_KEY_PREFIX) ? parseKey(key) : null;
      if (!store || !key || !target) continue;
      if (target.id !== null) ids.add(target.id);
      else
        for (const held of readList(store, key))
          if (isHeldReply(held)) ids.add(held.clientMessageId);
    }
    return ids;
  } catch {
    return null;
  }
}

/** What one thread's keys hold together. */
type Kept = {
  host: string;
  threadId: ThreadId;
  /** The old list, or null when it could not be read. */
  list: unknown[] | null;
  records: HeldReply[];
  /** The ids that have a record, whether or not it could be read. */
  own: Set<string>;
  gone: Set<string>;
};

/** Whether the browser keeps this page from its storage altogether: then nothing is missing. */
const isBlocked = (error: unknown) =>
  (error as { name?: unknown } | null)?.name === "SecurityError";

/**
 * Every held reply on this device, oldest first per thread; stale ones go. One
 * for a computer that refuses this device stays however old it is: it could
 * neither be sent nor seen meanwhile (ADR-297).
 *
 * `onUnread` is told of each thread that the browser refused to read some of, and
 * null when it did not even say which there are. They stay where they are, and can
 * be asked for again.
 */
export function readAllHeldReplies(
  now = Date.now(),
  onUnread?: (threadId: ThreadId | null) => void,
): HeldThread[] {
  let store: HeldReplyStorage | null;
  try {
    store = openStorage();
  } catch (error) {
    if (!isBlocked(error)) onUnread?.(null);
    return [];
  }
  if (!store) return [];
  const keys: string[] = [];
  try {
    for (let index = 0; index < store.length; index += 1) {
      const key = store.key(index);
      if (key?.startsWith(HELD_REPLY_KEY_PREFIX)) keys.push(key);
    }
  } catch {
    onUnread?.(null);
    return [];
  }
  const threads = new Map<string, Kept>();
  const unread = new Set<ThreadId>();
  for (const key of keys) {
    const target = parseKey(key);
    if (!target) continue;
    const { host, threadId, id } = target;
    const thread = threadKey(host, threadId);
    const kept: Kept = threads.get(thread) ?? {
      host,
      threadId,
      list: [],
      records: [],
      own: new Set(),
      gone: new Set(),
    };
    threads.set(thread, kept);
    if (id !== null) kept.own.add(id);
    try {
      if (id === null) {
        kept.list = readList(store, key);
        continue;
      }
      const record = readKey(store, key);
      if (record === GONE) kept.gone.add(id);
      else if (isAccepted(record)) {
        if (now - record.acceptedAt >= HELD_REPLY_MAX_AGE_MS) store.removeItem(key);
      } else if (isHeldReply(record)) kept.records.push(record);
    } catch (error) {
      if (id === null) kept.list = null;
      // Text that is no JSON reads the same the next time.
      if (!(error instanceof SyntaxError)) unread.add(threadId);
    }
  }
  for (const threadId of unread) onUnread?.(threadId);
  const from = store;
  return [...threads.values()].flatMap((kept) => {
    const replies = freshReplies(from, kept, now);
    return replies.length > 0 ? [{ host: kept.host, threadId: kept.threadId, replies }] : [];
  });
}

/** A thread's replies in the order they were sent; what is stale or over with leaves storage. */
function freshReplies(store: HeldReplyStorage, kept: Kept, now: number): HeldReply[] {
  const { host, threadId, records, own, gone } = kept;
  const isStale = (reply: HeldReply) =>
    now - reply.since >= HELD_REPLY_MAX_AGE_MS &&
    !hostRefused(host) &&
    !(reply.machine !== undefined && refuses(reply.machine));
  const list = kept.list ?? [];
  const left = list.filter(
    (held) => !isHeldReply(held) || !(gone.has(held.clientMessageId) || isStale(held)),
  );
  try {
    if (left.length !== list.length) writeList(store, threadKey(host, threadId), left);
    // The mark is needed for as long as the list may still have the reply.
    if (kept.list !== null) for (const id of gone) store.removeItem(recordKey(host, threadId, id));
    for (const reply of records) {
      if (isStale(reply)) store.removeItem(recordKey(host, threadId, reply.clientMessageId));
    }
  } catch {
    // They go the next time.
  }
  return [
    // A record is newer than the same reply in the old list, also one that cannot be
    // read now: it may say that the reply gave up, left already or is over with.
    ...left.filter(isHeldReply).filter((reply) => !own.has(reply.clientMessageId)),
    ...records.filter((reply) => !isStale(reply)),
  ]
    .sort((a, b) => heldOrder(a) - heldOrder(b))
    .map((reply) =>
      reply.status === "waiting" && now - reply.since >= HELD_REPLY_RESEND_MS
        ? { ...reply, status: "gaveUp" as const }
        : reply,
    );
}
