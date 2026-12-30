/**
 * Unsent words that are not a thread's draft: a queued message open for
 * editing, the answers typed for an agent's question or plan, and what is
 * typed in a form about a thread (ADR-260).
 *
 * They follow the drafts' rules (`drafts.ts`): kept on this device per computer
 * and thread (`keptHost.ts`), written soon after typing and when the page is hidden, dropped
 * after 30 days (never while their computer refuses this device), and held in
 * memory when storage refuses them. Each entry is its own key, so two windows on
 * different threads never erase each other's.
 */
import { removedAccounts } from "@/features/forge/removedAccounts";
import { DRAFT_MAX_AGE_MS, DRAFT_WRITE_DELAY_MS, installDraftFlushHandlers } from "./drafts";
import { formHostAt, keyPart, onKeptTaken, threadPlace } from "./keptHost";
import { addBusyCheck } from "./platform/otaSafeApply";
import { freeSpareBytes } from "./spareBytes";
import { hostRefused } from "./store/refusals";

/** Entries kept per store; the oldest go first. */
const MAX_ENTRIES = 100;

type Entry<T> = { value: T; updatedAt: number };

export type SideDrafts<T> = {
  /** The entry, the same object until it changes; null when there is none. */
  read: (parts: readonly string[]) => T | null;
  /** The entry as it is stored now, also when its event is still on the way here. */
  readNow: (parts: readonly string[]) => T | null;
  /**
   * Saves the entry; null removes it at once. With `isSameWords` it is no later one than
   * the entry was: words typed in another window since go over it.
   */
  write: (parts: readonly string[], value: T | null, isSameWords?: boolean) => void;
  /** Every entry whose key starts with `parts`: the rest of its key, and its value. */
  list: (parts: readonly string[]) => { rest: string[]; value: T }[];
  /** Every entry of this device, with the whole of its key. */
  all: () => { parts: string[]; value: T; updatedAt: number }[];
  /** Told the whole key of each entry that changed. */
  subscribe: (listener: (parts: string[]) => void) => () => void;
  /** Told as {@link subscribe} is, but only of what another window wrote or removed. */
  onElsewhere: (listener: (parts: string[]) => void) => () => void;
  /**
   * Removes the entry and answers it as it is stored now, whatever this window had read;
   * null also when another window took it first.
   */
  take: (parts: readonly string[]) => T | null;
  /** Writes what is waiting. */
  flush: () => void;
};

function browserStorage(): Storage | null {
  try {
    return typeof window === "undefined" ? null : (window.localStorage ?? null);
  } catch {
    return null;
  }
}

/**
 * A store under `prefix`; `parse` refuses a stored value it cannot use, and
 * `hostAt` says which part of a key is the host an entry is about, its thread
 * coming next; null when it is about no thread. An entry that `isOver` says yes to is
 * not stored any more: it stays on this page, for whoever has it on screen.
 */
export function createSideDrafts<T>(
  prefix: string,
  parse: (value: unknown) => T | null,
  now: () => number = Date.now,
  hostAt: (parts: readonly string[]) => number | null = () => null,
  isOver: (parts: readonly string[]) => boolean = () => false,
): SideDrafts<T> {
  const entries = new Map<string, Entry<T>>();
  const pending = new Set<string>();
  const listeners = new Set<(parts: string[]) => void>();
  const elsewhere = new Set<(parts: string[]) => void>();
  let loaded = false;
  let timer: ReturnType<typeof setTimeout> | null = null;

  const keyOf = (parts: readonly string[]) => {
    const at = hostAt(parts);
    const [host, thread] = at === null ? [] : [parts[at], parts[at + 1]];
    const place =
      at === null || host === undefined || thread === undefined
        ? parts
        : [...parts.slice(0, at), ...threadPlace(host, thread), ...parts.slice(at + 2)];
    return prefix + place.map(keyPart).join(".");
  };
  const partsOf = (key: string) => key.slice(prefix.length).split(".").map(decodeURIComponent);

  // An older build's entry is under its computer's own name now.
  onKeptTaken((from, to) => {
    const entry = entries.get(from);
    if (!entry) return;
    entries.delete(from);
    entries.set(to, entry);
  });

  function parseEntry(raw: string | null): Entry<T> | null {
    if (!raw) return null;
    try {
      const stored = JSON.parse(raw) as { value?: unknown; updatedAt?: unknown };
      if (typeof stored?.updatedAt !== "number") return null;
      const value = parse(stored.value);
      return value === null ? null : { value, updatedAt: stored.updatedAt };
    } catch {
      return null;
    }
  }

  /** The host an entry is about. */
  function hostOf(key: string): string {
    try {
      const parts = partsOf(key);
      const at = hostAt(parts);
      return at === null ? "" : (parts[at] ?? "");
    } catch {
      return "";
    }
  }

  function removeStored(key: string): void {
    try {
      browserStorage()?.removeItem(key);
    } catch {
      // The next load drops it by age.
    }
  }

  function load(): void {
    if (loaded) return;
    loaded = true;
    const storage = browserStorage();
    if (!storage) return;
    try {
      const keys = Array.from({ length: storage.length }, (_, index) => storage.key(index));
      for (const key of keys) {
        if (!key?.startsWith(prefix)) continue;
        const entry = parseEntry(storage.getItem(key));
        if (entry && (now() - entry.updatedAt <= DRAFT_MAX_AGE_MS || hostRefused(hostOf(key))))
          entries.set(key, entry);
        else removeStored(key);
      }
    } catch {
      // Unreadable storage: this page keeps what it is given.
    }
    dropOldest();
  }

  function dropOldest(): void {
    if (entries.size <= MAX_ENTRIES) return;
    const oldest = [...entries].sort((a, b) => a[1].updatedAt - b[1].updatedAt);
    for (const [key] of oldest.slice(0, entries.size - MAX_ENTRIES)) {
      entries.delete(key);
      pending.delete(key);
      removeStored(key);
    }
  }

  function flush(): void {
    if (timer !== null) clearTimeout(timer);
    timer = null;
    const storage = browserStorage();
    if (!storage) return;
    for (const key of [...pending]) {
      const entry = entries.get(key);
      if (!entry) continue;
      if (isOver(partsOf(key))) {
        pending.delete(key);
        removeStored(key);
        continue;
      }
      const raw = JSON.stringify(entry);
      try {
        // Refused for a while, it may not be the latest any more: another window's
        // later words stay, as with a thread's draft.
        const there = parseEntry(storage.getItem(key));
        if (there && there.updatedAt > entry.updatedAt) {
          pending.delete(key);
          entries.set(key, there);
          changed(key, true);
          continue;
        }
        try {
          storage.setItem(key, raw);
        } catch (error) {
          // Typed words outrank a spare copy of a file the daemon has.
          if (!freeSpareBytes(storage)) throw error;
          storage.setItem(key, raw);
        }
        pending.delete(key);
      } catch {
        // Full or blocked: the next flush tries again.
      }
    }
  }

  function changed(key: string, isElsewhere = false): void {
    const parts = partsOf(key);
    for (const listener of [...listeners, ...(isElsewhere ? elsewhere : [])]) listener(parts);
  }

  /**
   * An entry as it is stored now, whatever this window had read: another window can have
   * later words, or have taken it, and the event of either be still on its way here. What
   * waits here to be stored only gives way to later ones.
   */
  function storedNow(key: string): Entry<T> | null {
    const own = entries.get(key) ?? null;
    try {
      const raw = browserStorage()?.getItem(key) ?? null;
      const there = parseEntry(raw);
      // The very same one, whichever order its fields are in.
      const mine = parseEntry(JSON.stringify(own));
      if (raw !== null && JSON.stringify(there) === JSON.stringify(mine)) return own;
      if (!pending.has(key)) return raw === null ? null : (there ?? own);
      return there && own && there.updatedAt > own.updatedAt ? there : own;
    } catch {
      // Storage does not say, so the words are not given up.
      return own;
    }
  }

  function remove(key: string): void {
    if (!entries.delete(key)) return;
    pending.delete(key);
    removeStored(key);
    changed(key);
  }

  // What storage refuses is on this page alone.
  addBusyCheck(() => {
    flush();
    return pending.size > 0;
  });

  if (typeof window !== "undefined") {
    installDraftFlushHandlers(
      window,
      () => typeof document !== "undefined" && document.visibilityState === "hidden",
      flush,
    );
    // Whoever goes on typing in another window finds what was typed in this one.
    window.addEventListener("blur", flush);
    // Another window saved or removed one.
    window.addEventListener("storage", (event) => {
      if (!loaded || !event.key?.startsWith(prefix) || pending.has(event.key)) return;
      const entry = parseEntry(event.newValue);
      if (entry) entries.set(event.key, entry);
      else entries.delete(event.key);
      changed(event.key, true);
    });
  }

  return {
    read(parts) {
      load();
      return entries.get(keyOf(parts))?.value ?? null;
    },
    readNow(parts) {
      load();
      const key = keyOf(parts);
      const own = entries.get(key) ?? null;
      const now = storedNow(key);
      if (now !== own) {
        pending.delete(key);
        if (now) entries.set(key, now);
        else entries.delete(key);
        changed(key, true);
      }
      return entries.get(key)?.value ?? null;
    },
    write(parts, value, isSameWords = false) {
      load();
      const key = keyOf(parts);
      if (value === null) {
        remove(key);
        return;
      }
      const before = isSameWords ? entries.get(key) : undefined;
      entries.set(key, { value, updatedAt: before?.updatedAt ?? now() });
      pending.add(key);
      dropOldest();
      if (timer !== null) clearTimeout(timer);
      timer = setTimeout(flush, DRAFT_WRITE_DELAY_MS);
      changed(key);
    },
    list(parts) {
      load();
      const start = `${keyOf(parts)}.`;
      return [...entries]
        .filter(([key]) => key.startsWith(start))
        .map(([key, entry]) => ({
          rest: key.slice(start.length).split(".").map(decodeURIComponent),
          value: entry.value,
        }));
    },
    all() {
      load();
      return [...entries].map(([key, { value, updatedAt }]) => ({
        parts: partsOf(key),
        value,
        updatedAt,
      }));
    },
    subscribe(listener) {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    onElsewhere(listener) {
      elsewhere.add(listener);
      return () => elsewhere.delete(listener);
    },
    take(parts) {
      load();
      const key = keyOf(parts);
      const taken = storedNow(key);
      if (taken) entries.set(key, taken);
      remove(key);
      return taken?.value ?? null;
    },
    flush,
  };
}

/** The suggestions picked for one question (by `optionKey`) and the words typed. */
export type QuestionAnswer = { picked: string[]; text: string };

/** What was filled in on an approval's card and not sent. */
export type ApprovalDraft = {
  answers: QuestionAnswer[];
  /** What to change in a plan. */
  feedback: string;
  /** A plan approved here: its feedback goes with it, and is not handed back. */
  left?: boolean;
  /** The words the last answer sent from here carried, trimmed (`answerApproval`). */
  carried?: { answers: string[]; feedback: string };
};

function isCarried(value: ApprovalDraft["carried"]): value is NonNullable<typeof value> {
  return (
    typeof value?.feedback === "string" &&
    Array.isArray(value.answers) &&
    value.answers.every((text) => typeof text === "string")
  );
}

/** By host, thread and approval. */
export const approvalDrafts = createSideDrafts<ApprovalDraft>(
  "rein.approval-draft.v1.",
  (value) => {
    const draft = value as Partial<ApprovalDraft> | null;
    if (typeof draft?.feedback !== "string" || !Array.isArray(draft.answers)) return null;
    const valid = draft.answers.every(
      (answer) =>
        typeof answer?.text === "string" &&
        Array.isArray(answer.picked) &&
        answer.picked.every((key) => typeof key === "string"),
    );
    return valid
      ? {
          answers: draft.answers,
          feedback: draft.feedback,
          ...(draft.left === true ? { left: true } : {}),
          ...(isCarried(draft.carried) ? { carried: draft.carried } : {}),
        }
      : null;
  },
  Date.now,
  () => 0,
);

/**
 * A queued message's edit that was not saved: the message, both texts, and the version
 * of the message it was begun from (none in one an older build kept).
 */
export type QueuedEdit = {
  messageId: string;
  originalText: string;
  text: string;
  revision?: number;
  /**
   * The words of a Save whose answer is not there, or said that it failed: the message
   * can say them by now. `item` is the message's id in the transcript once it started.
   * Without one, from an older computer, `after` is the last message there at the Save.
   */
  sent?: { text: string; item?: string; after?: string };
};

function isSent(value: unknown): value is NonNullable<QueuedEdit["sent"]> {
  const sent = value as Partial<NonNullable<QueuedEdit["sent"]>> | null | undefined;
  return (
    typeof sent?.text === "string" &&
    [sent.item, sent.after].every((id) => id === undefined || typeof id === "string")
  );
}

const editStore = createSideDrafts<QueuedEdit>(
  "rein.queued-edit.v1.",
  (value) => {
    const edit = value as Partial<QueuedEdit> | null;
    return typeof edit?.messageId === "string" &&
      typeof edit.originalText === "string" &&
      typeof edit.text === "string"
      ? {
          messageId: edit.messageId,
          originalText: edit.originalText,
          text: edit.text,
          ...(typeof edit.revision === "number" ? { revision: edit.revision } : {}),
          ...(isSent(edit.sent) ? { sent: edit.sent } : {}),
        }
      : null;
  },
  Date.now,
  () => 0,
);

/** Where an older build kept the one edit of a thread, when that is of this message. */
function oldPlace([host = "", thread = "", messageId]: readonly string[]): string[] | null {
  const place = [host, thread];
  return messageId !== undefined && editStore.read(place)?.messageId === messageId ? place : null;
}

/**
 * By host, thread and message. An unsaved edit belongs to its message, as a draft does to
 * its thread, and not to the window it is typed in: every window on it shows the same
 * words and goes on from them, and edits of two messages never meet (ADR-310).
 */
export const queuedEdits: SideDrafts<QueuedEdit> = {
  ...editStore,
  read: (parts) => editStore.read(parts) ?? editStore.read(oldPlace(parts) ?? parts),
  readNow(parts) {
    const own = editStore.readNow(parts);
    const old = own ? null : oldPlace(parts);
    const there = old && editStore.readNow(old);
    // An older window may have opened another message there since.
    return own ?? (there?.messageId === parts[2] ? there : null);
  },
  write(parts, value, isSameWords) {
    const old = oldPlace(parts);
    editStore.write(parts, value, isSameWords);
    if (old) editStore.write(old, null);
  },
  list(parts) {
    const old = parts.length === 2 ? editStore.read(parts) : null;
    const own = editStore.list(parts);
    const isOwn = own.some(({ rest: [id] }) => id === old?.messageId);
    return old && !isOwn ? [...own, { rest: [old.messageId], value: old }] : own;
  },
  take: (parts) => editStore.take(parts) ?? editStore.take(oldPlace(parts) ?? parts),
};

/**
 * Whether everything a message can say says `text` already: only then there is nothing
 * left of an edit. `said` is what it does say, where that is known for certain.
 */
export function isSaidBy(
  { text, originalText, sent }: QueuedEdit,
  said: string | undefined,
): boolean {
  const can = said !== undefined ? [said] : [originalText, ...(sent ? [sent.text] : [])];
  return can.every((words) => words === text);
}

/** What was typed in a form, by field; a field nobody typed in is not there. */
export type FormDraft = Readonly<Record<string, string>>;

/** The forms that name their account next: on an issue (`issueEdits.tsx`) and a pull request (`keptText.ts`). */
const ACCOUNT_FORMS = new Set(["issue", "pr-line", "pr-edit"]);

/**
 * Text typed in a form and not sent yet: by the form's name, then by what the
 * form is about (its repository, host and thread). A dialog that closes, or a
 * view that moves on, loses none of it; `useFormDraft` reads it. A form about a
 * thread names its host next, but for `open-pr`, which names the repository first.
 */
export const formDrafts = createSideDrafts<FormDraft>(
  "rein.form-draft.v1.",
  (value) =>
    value !== null &&
    typeof value === "object" &&
    !Array.isArray(value) &&
    Object.values(value).every((text) => typeof text === "string")
      ? (value as FormDraft)
      : null,
  Date.now,
  formHostAt,
  ([form = "", account = ""]) => ACCOUNT_FORMS.has(form) && removedAccounts().includes(account),
);
