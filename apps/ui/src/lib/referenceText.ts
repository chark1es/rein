/**
 * References as text: what a message with references says to the agent, and
 * which thread a pasted link names.
 */
import type { ThreadSummary } from "@/gen";
import type { ThreadLog } from "@/lib/store/projection";
import type { ComposerReference, ReferenceWords } from "./composerReferences";

/** The longest excerpt of a referenced thread's latest reply. */
export const LATEST_REPLY_CHARS = 600;

/** The newest assistant message in a loaded log, trimmed to one excerpt. */
export function latestReply(log: ThreadLog | undefined | null): string | null {
  if (!log) return null;
  for (let turn = log.turns.length - 1; turn >= 0; turn -= 1) {
    const items = log.turns[turn]?.items ?? [];
    for (let index = items.length - 1; index >= 0; index -= 1) {
      const item = items[index];
      if (item?.kind !== "message" || item.role !== "assistant") continue;
      const text = item.text.replace(/\s+/g, " ").trim();
      if (!text) continue;
      return text.length > LATEST_REPLY_CHARS
        ? `${text.slice(0, LATEST_REPLY_CHARS - 1).trimEnd()}…`
        : text;
    }
  }
  return null;
}

/**
 * The message a harness receives: the typed text, then one line per chip.
 *
 * A thread line names its title, id, harness and folder; when this device has
 * the thread's log loaded, an excerpt of its latest reply follows. A thread
 * that is no longer known keeps the title the chip was made with.
 */
export function serializeMessage(
  text: string,
  references: readonly ComposerReference[],
  words: ReferenceWords,
  lookup: {
    thread: (id: string) => ThreadSummary | undefined;
    log: (id: string) => ThreadLog | undefined;
    harnessName: (summary: ThreadSummary) => string;
  },
): string {
  if (references.length === 0) return text;
  const lines: string[] = [];
  for (const reference of references) {
    if (reference.kind === "pr") {
      lines.push(
        words.pr({ number: reference.number, title: reference.title, url: reference.url }),
      );
      continue;
    }
    const summary = lookup.thread(reference.threadId);
    lines.push(
      words.thread({
        title: summary?.title || reference.title,
        id: reference.threadId,
        harness: summary ? lookup.harnessName(summary) : "",
        workspace: summary?.workspace_path ?? "",
      }),
    );
    const latest = latestReply(lookup.log(reference.threadId));
    if (latest) lines.push(words.threadLatest({ text: latest }));
  }
  const body = text.trimEnd();
  return body ? `${body}\n\n${lines.join("\n")}` : lines.join("\n");
}

/**
 * The thread a pasted rein link opens, when it is one this device knows.
 *
 * A link is `<origin>[/<base>]/t/<id>` (Copy link's format). Only a thread in
 * `known` counts: anything else stays the text that was pasted.
 */
export function threadIdFromLink(text: string, known: (id: string) => boolean): string | null {
  const trimmed = text.trim();
  if (!trimmed || /\s/.test(trimmed)) return null;
  let url: URL;
  try {
    url = new URL(trimmed);
  } catch {
    return null;
  }
  if (url.protocol !== "http:" && url.protocol !== "https:" && url.protocol !== "tauri:") {
    return null;
  }
  const match = /\/t\/([^/?#]+)\/?$/.exec(url.pathname);
  if (!match?.[1]) return null;
  let id: string;
  try {
    id = decodeURIComponent(match[1]);
  } catch {
    return null;
  }
  return known(id) ? id : null;
}
