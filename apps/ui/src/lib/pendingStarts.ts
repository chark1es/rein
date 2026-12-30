import type { RuntimeMode } from "@/gen";
import type { ComposerReference } from "@/lib/composerReferences";
import { joinMoves, keyNow } from "@/lib/keptHost";
import { type NewThreadDraftSubmission, slotHostOf } from "@/lib/newThreadDraft";
import type { CreateThreadInput } from "@/lib/store/appStore";

/**
 * A new-thread draft's start that has not answered yet (ADR-062).
 *
 * Start saves this beside the draft's slot (host + folder) before it sends
 * `create_thread`, and removes it when the daemon answers. While it exists the
 * draft shows "Starting…", and a close and reopen, a reconnect or a reload
 * sends the same start again under the same start id, which the daemon runs
 * at most once. One draft can never become two threads.
 */
export type PendingDraftStart = {
  startId: string;
  /** What Start sent, so a reopen or a reload can send the same start. */
  input: Omit<CreateThreadInput, "fromDraft" | "startId">;
  /** The draft text it sent and the slot revision it came from. */
  submission: NewThreadDraftSubmission;
  /**
   * The draft's tray items (by item id) the start carries, so a start sent
   * again after a reload takes exactly those chips out of the draft.
   */
  attachmentKeys?: string[];
  /** The draft's chips the start carries, for the same reason. */
  references?: ComposerReference[];
  /** The permission mode picked for the draft, when one was. */
  pickedMode?: RuntimeMode;
  at: number;
};

const KEY_PREFIX = "rein.pendingStart.v1.";

/**
 * A saved start older than this is dropped instead of sent again: the person
 * has long since moved on, and the text is still in the draft to start anew.
 */
export const PENDING_START_MAX_AGE_MS = 24 * 60 * 60 * 1000;

/** Used when the browser keeps no storage (a private window, a test). */
const memory = new Map<string, string>();

function storage(): Pick<Storage, "getItem" | "setItem" | "removeItem"> | null {
  try {
    return typeof window === "undefined" ? null : window.localStorage;
  } catch {
    return null;
  }
}

function key(host: string, slotWorkspace: string): string {
  return keyNow(`${KEY_PREFIX}${encodeURIComponent(host)}.${encodeURIComponent(slotWorkspace)}`);
}

joinMoves({
  // Memory is only read where there is no storage, and nothing moves there.
  isWaiting: () => false,
  store: () => undefined,
  follow: (from, to) => {
    const start = memory.get(from);
    memory.delete(from);
    if (start !== undefined) memory.set(to, start);
  },
});

function readRaw(name: string): string | null {
  try {
    const stored = storage()?.getItem(name);
    if (stored !== null && stored !== undefined) return stored;
  } catch {
    // Fall back to this page's memory.
  }
  return memory.get(name) ?? null;
}

function removeRaw(name: string): void {
  memory.delete(name);
  try {
    storage()?.removeItem(name);
  } catch {
    // Nothing more to remove.
  }
}

function parse(raw: string): PendingDraftStart | null {
  try {
    const value = JSON.parse(raw) as Partial<PendingDraftStart> | null;
    if (
      !value ||
      typeof value.startId !== "string" ||
      typeof value.at !== "number" ||
      typeof value.input !== "object" ||
      value.input === null ||
      typeof value.submission !== "object" ||
      value.submission === null
    ) {
      return null;
    }
    const keys = value.attachmentKeys;
    if (
      keys !== undefined &&
      (!Array.isArray(keys) || keys.some((entry) => typeof entry !== "string"))
    ) {
      const { attachmentKeys: _ignored, ...rest } = value;
      return rest as PendingDraftStart;
    }
    return value as PendingDraftStart;
  } catch {
    return null;
  }
}

/** The start pending for a draft slot, if one is. `host` is the slot's (`newThreadHost`). */
export function readPendingDraftStart(
  host: string,
  slotWorkspace: string,
  now: number = Date.now(),
): PendingDraftStart | null {
  const name = key(host, slotWorkspace);
  const raw = readRaw(name);
  if (raw === null) return null;
  const value = parse(raw);
  if (!value || now - value.at > PENDING_START_MAX_AGE_MS) {
    removeRaw(name);
    return null;
  }
  // One an older build saved does not say whose slot it came from.
  if (host === slotHostOf(value.submission)) return value;
  return { ...value, submission: { ...value.submission, slotHost: host } };
}

/** Saves a start for its draft slot before it is sent. */
export function writePendingDraftStart(start: PendingDraftStart): void {
  const name = key(slotHostOf(start.submission), start.submission.slotWorkspace);
  const raw = JSON.stringify(start);
  memory.set(name, raw);
  try {
    storage()?.setItem(name, raw);
  } catch {
    // Kept in memory for this page.
  }
}

/** Forgets a slot's start once the daemon answered it, and only that start. */
export function clearPendingDraftStart(start: PendingDraftStart): void {
  const name = key(slotHostOf(start.submission), start.submission.slotWorkspace);
  const raw = readRaw(name);
  if (raw !== null && parse(raw)?.startId !== start.startId) return;
  removeRaw(name);
}
