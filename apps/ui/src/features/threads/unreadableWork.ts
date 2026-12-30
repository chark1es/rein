/**
 * What the dialog of unreadable conversations asks a computer for (ADR-302): its
 * list, a copy of one conversation as a file, and another try at reading one.
 */
import { saveFile } from "@/features/attachments/download";
import type { DamagedThread, SeqEvent, ThreadId } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { clientSource, errorWords, toProtoError } from "@/lib/client/errors";
import { i18n } from "@/lib/i18n";
import { joinSentences } from "@/lib/i18n/sentences";
import { shareFile, shareRoute } from "@/lib/platform/share";
import { clientFor, retryThreadList } from "@/lib/store/appStore";
import type { MachineKey } from "@/lib/store/machines";

/** An error in the app's words, with what to do about it. */
export function whyNot(error: unknown): string {
  const { message, hint } = errorWords(toProtoError(error));
  return joinSentences([message, hint]);
}

export async function listDamaged(app: ReinClient): Promise<DamagedThread[]> {
  return (await app.request({ type: "list_damaged_threads" })).threads;
}

// ---------------------------------------------------------------------------
// Export
// ---------------------------------------------------------------------------

/** Why an export ended before its file was whole. */
export type Stopped = "closed" | "connection";

/** The rows a page left out: the daemon names them in its note, as `[12, 13]`. */
export function rowsLeftOut(note: string): number[] {
  const named = /\[([\d,\s]*)\]/.exec(note)?.[1] ?? "";
  return named
    .split(",")
    .map((row) => row.trim())
    .filter((row) => row !== "")
    .map(Number);
}

/** `work`, or the signal's reason as soon as it is given up: a late answer goes nowhere. */
function unlessStopped<T>(work: Promise<T>, signal: AbortSignal): Promise<T> {
  return new Promise((resolve, reject) => {
    const stop = () => reject(signal.reason);
    if (signal.aborted) stop();
    signal.addEventListener("abort", stop, { once: true });
    work.then(resolve, reject).finally(() => signal.removeEventListener("abort", stop));
  });
}

/** A name every system takes, from the conversation's own. */
function fileName(thread: DamagedThread): string {
  const title = (thread.title ?? "")
    // biome-ignore lint/suspicious/noControlCharactersInRegex: no file name may hold them
    .replace(/[\u0000-\u001f\\/:*?"<>|]+/g, " ")
    .trim()
    .slice(0, 80)
    .trim();
  return `${title || thread.thread_id}.json`;
}

/**
 * Reads every page of a conversation into one JSON file. The pages are turned to
 * text as they come, so a long conversation is never held twice.
 */
export async function readExport(
  app: Pick<ReinClient, "request">,
  thread: DamagedThread,
  signal: AbortSignal,
): Promise<{ file: File; leftOut: number }> {
  const parts: string[] = [`{\n"conversation": ${JSON.stringify(thread)},\n"events": [`];
  const leftOut: number[] = [];
  let after = 0;
  let first = true;
  for (;;) {
    const page = await unlessStopped(
      app.request({
        type: "export_damaged_thread",
        thread_id: thread.thread_id,
        after_seq: after,
      }),
      signal,
    );
    const rows = page.events.map((event: SeqEvent) => JSON.stringify(event)).join(",\n");
    if (rows) {
      parts.push(first ? "\n" : ",\n", rows);
      first = false;
    }
    leftOut.push(...rowsLeftOut(page.note));
    if (!page.more) break;
    // A page that leads nowhere would be asked for without end.
    if (page.next_seq <= after) throw new Error(i18n.t("dialogs:unreadable.exportStuck"));
    after = page.next_seq;
  }
  parts.push(`\n],\n"unreadable_rows": ${JSON.stringify(leftOut)}\n}\n`);
  return {
    file: new File(parts, fileName(thread), { type: "application/json" }),
    leftOut: leftOut.length,
  };
}

/** Hands the file to this device: a download, or the share sheet in the phone apps. */
export async function handOver(file: File): Promise<"saved" | "cancelled" | "failed"> {
  if (shareRoute() !== "native") {
    saveFile(file, file.name);
    return "saved";
  }
  const shared = await shareFile(file);
  return shared === "shared" ? "saved" : shared;
}

// ---------------------------------------------------------------------------
// Try again
// ---------------------------------------------------------------------------

/** The daemon reads the whole conversation again before it answers. */
const RETRY_MS = 120_000;
/** Its words for "nothing changed", which the app has in the person's language. */
const STILL_UNREADABLE = "The saved conversation still cannot be read. Its data has been kept.";

export type Tried = { to: "readable" } | { to: "still" } | { to: "unknown"; why: string };

/**
 * Asks the computer to read a conversation again, and reads its thread list once
 * it could: the conversation is in it from then on, and the count is lower. That
 * is done whether or not the dialog is still open.
 */
export async function tryAgain(machine: MachineKey | null, id: ThreadId): Promise<Tried> {
  const app = clientFor(machine);
  if (!app) return { to: "unknown", why: i18n.t("dialogs:unreadable.gone") };
  try {
    await app.request({ type: "retry_damaged_thread", thread_id: id }, { timeoutMs: RETRY_MS });
  } catch (error) {
    const proto = toProtoError(error);
    if (proto.code === "conflict" && proto.message === STILL_UNREADABLE) return { to: "still" };
    // Not waiting any more: another device was first.
    const isDone = proto.code === "not_found" || (clientSource(proto) && (await isGone(app, id)));
    if (!isDone) return { to: "unknown", why: whyNot(error) };
  }
  await retryThreadList(machine);
  return { to: "readable" };
}

/** No answer came, but the computer may have done it: its list knows. */
async function isGone(app: ReinClient, id: ThreadId): Promise<boolean> {
  try {
    return !(await listDamaged(app)).some((thread) => thread.thread_id === id);
  } catch {
    return false;
  }
}
