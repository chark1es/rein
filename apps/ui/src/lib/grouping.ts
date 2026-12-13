import type { ThreadSummary } from "@/gen";

/**
 * A project is a workspace folder on one host. Threads are grouped by that
 * pair only — the daemon carries both fields on every summary, so no extra
 * project registry is needed.
 *
 * A conversation imported from a linked worktree runs there, so its working
 * folder stays the worktree; `project_path` names the checkout it belongs to,
 * which is what the sidebar groups by.
 */
export type ProjectGroup = {
  key: string;
  name: string;
  host: string;
  threads: ThreadSummary[];
};

/**
 * The folder part of the chats group's key. Chats have no project, so every
 * chat on a host shares one sidebar group instead of one per chat folder; no
 * real path starts with a NUL.
 */
export const CHATS_FOLDER = "\u0000chats";

export function projectKey(
  thread: Pick<ThreadSummary, "host" | "workspace_path" | "project_path" | "chat">,
): string {
  if (thread.chat) return `${thread.host}\u0000${CHATS_FOLDER}`;
  return `${thread.host}\u0000${thread.project_path ?? thread.workspace_path}`;
}

/** Whether a group key is a host's chats group. */
export function isChatsKey(key: string): boolean {
  return key.endsWith(`\u0000${CHATS_FOLDER}`);
}

export function projectName(workspacePath: string): string {
  // A Windows host names its folders with backslashes.
  const parts = workspacePath.split(/[\\/]/).filter(Boolean);
  return parts.at(-1) ?? "Workspace";
}

export function monogram(name: string): string {
  const first = [...name].find((char) => /[a-z0-9]/i.test(char));
  return (first ?? "?").toUpperCase();
}

/**
 * Two letters naming a project, for a place too narrow for its name (a thread
 * row's state slot). A hyphenated or multi-word name gives one letter per
 * word, so "rein" and "rein-connect" read apart; a single word gives its first
 * two letters.
 */
export function projectAbbreviation(name: string): string {
  // Letters and digits of any script count; characters, not UTF-16 units.
  const words = name.split(/[^\p{L}\p{N}]+/u).filter(Boolean);
  const initials = words.map((word) => [...word][0] ?? "");
  const short = initials.length >= 2 ? initials.join("") : (words[0] ?? "");
  // Upper-case first: a letter may grow ("ß" is "SS"), and the cap holds after.
  return [...short.toUpperCase()].slice(0, 2).join("") || "?";
}

/** Groups keep the order in which their first thread appears in the list. */
export function groupThreads(threads: ThreadSummary[]): ProjectGroup[] {
  const groups = new Map<string, ProjectGroup>();
  for (const thread of threads) {
    const key = projectKey(thread);
    const existing = groups.get(key);
    if (existing) {
      existing.threads.push(thread);
      continue;
    }
    groups.set(key, {
      key,
      name: projectName(thread.workspace_path),
      host: thread.host,
      threads: [thread],
    });
  }
  return [...groups.values()];
}
