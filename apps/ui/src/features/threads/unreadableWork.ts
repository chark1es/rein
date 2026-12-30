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
import { SHARE_FILE_MAX, shareFile, shareRoute } from "@/lib/platform/share";
import { clientFor, forgetLoadError, retryThreadList, sliceFor } from "@/lib/store/appStore";
import type { MachineKey } from "@/lib/store/machines";
import { noteRepaired } from "./repaired";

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

/** The file would be more than this device can take. */
export class TooLarge extends Error {}

/** The most bytes an export may have here: the phone apps' share sheet has a limit. */
export function exportLimit(): number {
  return shareRoute() === "native" ? SHARE_FILE_MAX : Number.POSITIVE_INFINITY;
}

/**
 * The rows a page left out: the daemon names them in its note, as `[12, 13]`. How many
 * they are, a newer one says itself (`omitted_count`).
 */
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
    .replace(/[\s\u0000-\u001f\\/:*?"<>|]+/g, " ")
    .trim()
    .slice(0, 80)
    .trim();
  return `${title || thread.thread_id}.json`;
}

/**
 * Reads every page of a conversation into one JSON file. The pages are turned to
 * text as they come, so a long conversation is never held twice, and none is asked
 * for once the file has more than `maxBytes`.
 */
export async function readExport(
  app: Pick<ReinClient, "request">,
  thread: DamagedThread,
  signal: AbortSignal,
  maxBytes = Number.POSITIVE_INFINITY,
): Promise<{ file: File; leftOut: number }> {
  const parts: string[] = [];
  const encoder = new TextEncoder();
  let bytes = 0;
  const add = (text: string) => {
    if (Number.isFinite(maxBytes)) bytes += encoder.encode(text).byteLength;
    if (bytes > maxBytes) throw new TooLarge();
    parts.push(text);
  };
  add(`{\n"conversation": ${JSON.stringify(thread)},\n"events": [`);
  const named: number[] = [];
  let leftOut = 0;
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
    // i18n-ignore-next-line: the rows of a JSON file, not a list a person reads
    const rows = page.events.map((event: SeqEvent) => JSON.stringify(event)).join(",\n");
    if (rows) {
      add(first ? "\n" : ",\n");
      add(rows);
      first = false;
    }
    const rowsNamed = rowsLeftOut(page.note);
    named.push(...rowsNamed);
    leftOut += page.omitted_count ?? rowsNamed.length;
    if (!page.more) break;
    // A page that leads nowhere would be asked for without end.
    if (page.next_seq <= after) throw new Error(i18n.t("dialogs:unreadable.exportStuck"));
    after = page.next_seq;
  }
  add(`\n],\n"unreadable_rows": ${JSON.stringify(named)}\n}\n`);
  return {
    file: new File(parts, fileName(thread), { type: "application/json" }),
    leftOut,
  };
}

/**
 * Hands the file to this device: a download, or the share sheet in the phone apps.
 * Not once `signal` is given up: it is a private file, and nobody waits for it.
 */
export async function handOver(
  file: File,
  signal: AbortSignal,
): Promise<"saved" | "cancelled" | "failed"> {
  if (signal.aborted) return "cancelled";
  if (shareRoute() !== "native") {
    saveFile(file, file.name);
    return "saved";
  }
  const shared = await shareFile(file, signal);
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
export async function tryAgain(
  machine: MachineKey | null,
  id: ThreadId,
  /** Its work stays on hold also when its history can be read (`reason` `supervisor`). */
  isOnHold = false,
): Promise<Tried> {
  const app = clientFor(machine);
  if (!app) return { to: "unknown", why: i18n.t("dialogs:unreadable.gone") };
  // The run that is asked: one that starts meanwhile reads the conversation itself.
  const boot = sliceFor(machine)?.daemonBootId ?? null;
  try {
    await app.request({ type: "retry_damaged_thread", thread_id: id }, { timeoutMs: RETRY_MS });
  } catch (error) {
    const proto = toProtoError(error);
    if (proto.code === "conflict" && proto.message === STILL_UNREADABLE) return { to: "still" };
    // No answer came, or it is not waiting any more: another device may have been first.
    if (proto.code !== "not_found" && !clientSource(proto)) {
      return { to: "unknown", why: whyNot(error) };
    }
    const now = await whereIs(app, id);
    if (now === "missing") {
      await retryThreadList(machine);
      return { to: "unknown", why: i18n.t("dialogs:unreadable.missing") };
    }
    if (now !== "readable") return { to: "unknown", why: whyNot(error) };
  }
  noteRepaired(boot, id, isOnHold);
  forgetLoadError(machine, id);
  await retryThreadList(machine);
  return { to: "readable" };
}

/**
 * Where a conversation is now. Not being among the unreadable ones says little: the
 * computer may have gone back to a backup that never had it. Only the conversation
 * itself says that it can be read, also a subagent's, which no thread list has.
 */
async function whereIs(
  app: ReinClient,
  id: ThreadId,
): Promise<"readable" | "damaged" | "missing" | "unsure"> {
  try {
    await app.request({
      type: "get_thread",
      thread_id: id,
      since_seq: 0,
      tail_turns: 1,
      skip_summaries: true,
    });
    return "readable";
  } catch (error) {
    if (toProtoError(error).code !== "not_found") return "unsure";
  }
  try {
    const isListed = (await listDamaged(app)).some((thread) => thread.thread_id === id);
    return isListed ? "damaged" : "missing";
  } catch {
    return "unsure";
  }
}
