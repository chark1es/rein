import { useSyncExternalStore } from "react";

import type { QueuedMessage } from "@/gen";
import type { ComposerReference } from "@/lib/composerReferences";
import { type DraftRevision, onThreadDraftDiscarded, onThreadDraftMoved } from "@/lib/drafts";
import { i18n } from "@/lib/i18n";
import { openThread, pushToast, sliceFor, store } from "@/lib/store/appStore";
import { type MachineKey, scopedThreadId } from "@/lib/store/machines";
import { dismissToast } from "@/lib/toast";

import { threadTrayKey } from "./persistence";

/**
 * Replies on their way, by tray (ADR-260). They outlive the composer that
 * sent them: one opened again for the same thread shows the wait and its
 * Cancel, and refuses a second send. One thread's send never holds up another.
 */

/** Waiting for its files to upload, or on its way to the daemon. */
export type SendPhase = "uploads" | "sending";

/** The thread a waiting send is for, and the computer it needs: its connection, and the host there. */
export type SendTarget = {
  machine: MachineKey | null;
  host: string;
  threadId: string;
  title: string;
};

/** Why a wait was called off; the wait's signal carries it as its reason. */
type WaitEnd = "cancelled" | "unreachable" | "moved";

type PendingSend =
  | { phase: "sending" }
  | {
      phase: "uploads";
      abort: AbortController;
      target: SendTarget;
      /** Runs while the computer is out of reach. */
      grace: ReturnType<typeof setTimeout> | null;
    };

/**
 * How long a waiting send outlives its connection. A phone that changes
 * networks is back within seconds, and the uploads go on by themselves; a
 * message that left minutes later, unseen, would surprise.
 */
export const RECONNECT_GRACE_MS = 30_000;

const sends = new Map<string, PendingSend>();
const listeners = new Set<() => void>();
let stopWatching: (() => void) | null = null;

function set(trayKey: string, send: PendingSend | null): void {
  const previous = sends.get(trayKey);
  if (previous?.phase === "uploads" && previous.grace !== null) clearTimeout(previous.grace);
  if (send) sends.set(trayKey, send);
  else sends.delete(trayKey);
  const waiting = [...sends.values()].some((item) => item.phase === "uploads");
  if (waiting && !stopWatching) stopWatching = store.subscribe(watchReach);
  if (!waiting && stopWatching) {
    stopWatching();
    stopWatching = null;
  }
  for (const listener of [...listeners]) listener();
}

function reachable({ machine, host }: SendTarget): boolean {
  const slice = sliceFor(machine);
  return slice?.connection.status === "online" && (slice.hosts[host]?.online ?? false);
}

/** Ends each wait whose computer stays out of reach, whichever page is open. */
function watchReach(): void {
  for (const send of sends.values()) {
    if (send.phase !== "uploads") continue;
    if (!reachable(send.target)) {
      send.grace ??= setTimeout(() => endWait(send, "unreachable"), RECONNECT_GRACE_MS);
    } else if (send.grace !== null) {
      clearTimeout(send.grace);
      send.grace = null;
    }
  }
}

function endWait(send: PendingSend | undefined, why: WaitEnd): void {
  if (send?.phase === "uploads") send.abort.abort(why);
}

export function sendPhase(trayKey: string): SendPhase | null {
  return sends.get(trayKey)?.phase ?? null;
}

export function useSendPhase(trayKey: string): SendPhase | null {
  const read = () => sendPhase(trayKey);
  return useSyncExternalStore(subscribe, read, read);
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

const unsentNotice = (trayKey: string) => `unsent:${trayKey}`;

/** Marks the tray's send as on its way; also once its uploads are done. */
export function beginSend(trayKey: string): void {
  dismissToast(unsentNotice(trayKey));
  set(trayKey, { phase: "sending" });
}

/** The send now waits for its uploads; the signal aborts when the wait is called off. */
export function waitForUploads(trayKey: string, target: SendTarget): AbortSignal {
  const abort = new AbortController();
  set(trayKey, { phase: "uploads", abort, target, grace: null });
  watchReach();
  return abort.signal;
}

/** The person calls off a wait for uploads. A send already on its way is not stopped. */
export function cancelUploadWait(trayKey: string): void {
  endWait(sends.get(trayKey), "cancelled");
}

/**
 * Says that a send which waited for its uploads did not go, unless the person
 * called it off: they may be on another page, or have put the phone down,
 * believing it went. It stays until it is closed or the thread sends again.
 */
export function noticeUnsent(signal: AbortSignal, target: SendTarget, stage: "uploads" | "send") {
  if (signal.reason === "cancelled") return;
  const { machine, threadId } = target;
  const why =
    signal.reason === "unreachable" || !reachable(target)
      ? "unreachable"
      : stage === "uploads" && !signal.aborted
        ? "upload"
        : "other";
  pushToast({
    variant: "error",
    id: unsentNotice(threadTrayKey(target.host, threadId)),
    title: i18n.t("composer:unsent.title", {
      thread: target.title.trim() || i18n.t("sidebar:untitledThread"),
    }),
    description: i18n.t(`composer:unsent.${why}`),
    ttlMs: Number.POSITIVE_INFINITY,
    action: {
      label: i18n.t("composer:unsent.open"),
      onClick: () => openThread(machine === null ? threadId : scopedThreadId(machine, threadId)),
    },
  });
}

export function endSend(trayKey: string): void {
  set(trayKey, null);
}

// The tray a wait names is gone (a start got its real id, or failed): its
// files are no longer there, and the words must not leave without them. A
// start that failed says so itself, and leaves no thread to open.
onThreadDraftMoved((host, from, to) => {
  const send = sends.get(threadTrayKey(host, from));
  if (send?.phase === "uploads") send.target.threadId = to;
  endWait(send, "moved");
});
onThreadDraftDiscarded((host, threadId) => cancelUploadWait(threadTrayKey(host, threadId)));

/**
 * The text of a send the daemon could not confirm.
 *
 * The restored row may arrive after the reply. Until it does the draft is the
 * person's only copy, so it stays in the box; once the matching **May have
 * been delivered** row appears, that row is the copy and the draft is cleared
 * instead of inviting a second send of the same words.
 */
export type UnclearSend = {
  /** What was sent, references included, as the restored row holds it. */
  text: string;
  /** What the box held, to tell the person's newer typing apart. */
  boxText: string;
  /** It was a recalled prompt; the stored draft (`revision`) was not sent. */
  recalled: boolean;
  revision: DraftRevision | null;
  /** The chips that went with it, which the row now holds too. */
  references: readonly ComposerReference[];
  /** The files that went with it: each chip, and the upload it had then. */
  files: readonly { key: string; id: string }[];
  /** The queue's rows from before this send: never this send's own. */
  earlierRows: readonly string[];
  /** The id it was sent with, where the computer's queue names it (ADR-325). */
  clientMessageId?: string;
};

/**
 * Whether `row` is the one an unconfirmed send came back as: the one that names it,
 * whatever anybody made of its words since. An older daemon names none: there it is
 * the same words and the same files, and not a row that was already there at the press.
 */
export function isUnclearRow(sent: UnclearSend, row: QueuedMessage): boolean {
  if (sent.clientMessageId !== undefined) return row.client_message_id === sent.clientMessageId;
  if (!row.delivery_unknown || row.text.trim() !== sent.text) return false;
  if (sent.earlierRows.includes(row.message_id)) return false;
  const ids = (list: readonly { id: string }[]) =>
    list
      .map((file) => file.id)
      .sort()
      .join("\n");
  return ids(row.attachments) === ids(sent.files);
}

/** Unconfirmed sends by tray, until their row appears. */
export const unclearSends = new Map<string, UnclearSend>();

/** Forgets every send; for tests. */
export function resetPendingSends(): void {
  for (const trayKey of [...sends.keys()]) {
    cancelUploadWait(trayKey);
    endSend(trayKey);
  }
  unclearSends.clear();
}
