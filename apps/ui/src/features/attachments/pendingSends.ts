import { useSyncExternalStore } from "react";

import type { ComposerReference } from "@/lib/composerReferences";
import { type DraftRevision, onThreadDraftDiscarded, onThreadDraftMoved } from "@/lib/drafts";
import { sliceFor, store } from "@/lib/store/appStore";
import type { MachineKey } from "@/lib/store/machines";

import { threadTrayKey } from "./persistence";

/**
 * Replies on their way, by tray (ADR-260). They outlive the composer that
 * sent them: one opened again for the same thread shows the wait and its
 * Cancel, and refuses a second send. One thread's send never holds up another.
 */

/** Waiting for its files to upload, or on its way to the daemon. */
export type SendPhase = "uploads" | "sending";

/** The computer a waiting send needs: its connection, and the thread's host there. */
type SendTarget = { machine: MachineKey | null; host: string };

type PendingSend =
  | { phase: "sending" }
  | { phase: "uploads"; abort: AbortController; target: SendTarget };

const sends = new Map<string, PendingSend>();
const listeners = new Set<() => void>();
let stopWatching: (() => void) | null = null;

function set(trayKey: string, send: PendingSend | null): void {
  if (send) sends.set(trayKey, send);
  else sends.delete(trayKey);
  const waiting = [...sends.values()].some((item) => item.phase === "uploads");
  if (waiting && !stopWatching) stopWatching = store.subscribe(endUnreachable);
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

/**
 * Out of reach, a wait ends and the draft stays, whichever page is open: the
 * uploads go on by themselves, but the send would leave at a moment nobody sees.
 */
function endUnreachable(): void {
  for (const send of [...sends.values()]) {
    if (send.phase === "uploads" && !reachable(send.target)) send.abort.abort();
  }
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

/** Marks the tray's send as on its way; also once its uploads are done. */
export function beginSend(trayKey: string): void {
  set(trayKey, { phase: "sending" });
}

/** The send now waits for its uploads; the signal aborts when the wait is called off. */
export function waitForUploads(trayKey: string, target: SendTarget): AbortSignal {
  const abort = new AbortController();
  set(trayKey, { phase: "uploads", abort, target });
  return abort.signal;
}

/** Calls off a wait for uploads. A send already on its way is not stopped. */
export function cancelUploadWait(trayKey: string): void {
  const send = sends.get(trayKey);
  if (send?.phase === "uploads") send.abort.abort();
}

export function endSend(trayKey: string): void {
  set(trayKey, null);
}

// The tray a wait names is gone (a start got its real id, or failed): its
// files are no longer there, and the words must not leave without them.
onThreadDraftMoved((host, from) => cancelUploadWait(threadTrayKey(host, from)));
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
  revision: DraftRevision | null;
  /** The chips that went with it, which the row now holds too. */
  references: readonly ComposerReference[];
};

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
