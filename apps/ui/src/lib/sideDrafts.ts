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
  /** Saves the entry; null removes it at once. */
  write: (parts: readonly string[], value: T | null) => void;
  /** Every entry whose key starts with `parts`: the rest of its key, and its value. */
  list: (parts: readonly string[]) => { rest: string[]; value: T }[];
  /** Every entry of this device, with the whole of its key. */
  all: () => { parts: string[]; value: T; updatedAt: number }[];
  /** Told the whole key of each entry that changed. */
  subscribe: (listener: (parts: string[]) => void) => () => void;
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
 * coming next; null when it is about no thread.
 */
export function createSideDrafts<T>(
  prefix: string,
  parse: (value: unknown) => T | null,
  now: () => number = Date.now,
  hostAt: (parts: readonly string[]) => number | null = () => null,
): SideDrafts<T> {
  const entries = new Map<string, Entry<T>>();
  const pending = new Set<string>();
  const listeners = new Set<(parts: string[]) => void>();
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
      const raw = JSON.stringify(entry);
      try {
        // Refused for a while, it may not be the latest any more: another window's
        // later words stay, as with a thread's draft.
        const there = parseEntry(storage.getItem(key));
        if (there && there.updatedAt > entry.updatedAt) {
          pending.delete(key);
          entries.set(key, there);
          changed(key);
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

  function changed(key: string): void {
    const parts = partsOf(key);
    for (const listener of [...listeners]) listener(parts);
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
    // Another window saved or removed one.
    window.addEventListener("storage", (event) => {
      if (!loaded || !event.key?.startsWith(prefix) || pending.has(event.key)) return;
      const entry = parseEntry(event.newValue);
      if (entry) entries.set(event.key, entry);
      else entries.delete(event.key);
      changed(event.key);
    });
  }

  return {
    read(parts) {
      load();
      return entries.get(keyOf(parts))?.value ?? null;
    },
    write(parts, value) {
      load();
      const key = keyOf(parts);
      if (value === null) {
        if (!entries.delete(key)) return;
        pending.delete(key);
        removeStored(key);
      } else {
        entries.set(key, { value, updatedAt: now() });
        pending.add(key);
        dropOldest();
        if (timer !== null) clearTimeout(timer);
        timer = setTimeout(flush, DRAFT_WRITE_DELAY_MS);
      }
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
};

/** By host and thread: one queued message is open for editing at a time. */
export const queuedEdits = createSideDrafts<QueuedEdit>(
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
        }
      : null;
  },
  Date.now,
  () => 0,
);

/** What was typed in a form, by field; a field nobody typed in is not there. */
export type FormDraft = Readonly<Record<string, string>>;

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
);
