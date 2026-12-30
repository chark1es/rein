import type { Project, ThreadSummary } from "@/gen";
import { projectKey, projectName } from "@/lib/grouping";
import { paletteScorer } from "@/lib/palette";

/** One place a new thread can start: a registered project, or a folder threads already ran in. */
export type ChooserProject = {
  key: string;
  host: string;
  path: string;
  name: string;
  /** A registered git project: worktree and start-from-origin apply. */
  git: boolean;
  /** Latest thread activity in it, else when it was added (ms since epoch). */
  lastActivity: number;
  /** The project of the thread on screen. */
  current: boolean;
};

export type ChooserRow =
  | { kind: "project"; value: string; project: ChooserProject }
  | { kind: "chat"; value: typeof CHAT_VALUE }
  | { kind: "add"; value: typeof ADD_VALUE };

export const CHAT_VALUE = "new-thread:chat";
export const ADD_VALUE = "new-thread:add-project";

/**
 * The projects a new thread can start in, most recently used first, like T3
 * Code's "New thread in…": every registered project on a host that can start
 * threads, plus folders that only have threads so far. Chats are not
 * projects. The current thread's project leads, so Enter starts beside it.
 */
export function chooserProjects(input: {
  projects: readonly Project[];
  threads: readonly ThreadSummary[];
  /** Hosts a new thread can start on now. */
  hosts: ReadonlySet<string>;
  /** The thread on screen, when there is one. */
  current: ThreadSummary | null;
}): ChooserProject[] {
  const { projects, threads, hosts, current } = input;
  const activity = new Map<string, number>();
  for (const thread of threads) {
    if (thread.chat || thread.parent_thread_id) continue;
    const key = projectKey(thread);
    const at = Date.parse(thread.last_activity) || 0;
    activity.set(key, Math.max(activity.get(key) ?? 0, at));
  }
  const currentKey = current && !current.chat ? projectKey(current) : null;
  const entries = new Map<string, ChooserProject>();
  for (const project of projects) {
    if (!hosts.has(project.host)) continue;
    const key = projectKey({ host: project.host, workspace_path: project.path });
    entries.set(key, {
      key,
      host: project.host,
      path: project.path,
      name: project.name,
      git: project.git,
      lastActivity: activity.get(key) ?? (Date.parse(project.created_at) || 0),
      current: key === currentKey,
    });
  }
  for (const thread of threads) {
    if (thread.chat || thread.parent_thread_id || !hosts.has(thread.host)) continue;
    const key = projectKey(thread);
    if (entries.has(key)) continue;
    const path = thread.project_path ?? thread.workspace_path;
    if (!path) continue;
    entries.set(key, {
      key,
      host: thread.host,
      path,
      name: projectName(path),
      git: false,
      lastActivity: activity.get(key) ?? 0,
      current: key === currentKey,
    });
  }
  return [...entries.values()].sort(
    (left, right) =>
      Number(right.current) - Number(left.current) ||
      right.lastActivity - left.lastActivity ||
      left.name.localeCompare(right.name, undefined, { sensitivity: "base" }),
  );
}

/**
 * The chooser's rows for what was typed. With nothing typed, "No project"
 * sits after the first project (T3 Code's place for it: after the pinned and
 * preferred projects, which here is the most recent one), and "Add project…"
 * always ends the list. A search ranks the projects and keeps the two actions
 * when their words match.
 */
export function chooserRows(
  projects: readonly ChooserProject[],
  query: string,
  words: { chat: string; chatKeywords: string[]; add: string; addKeywords: string[] },
): ChooserRow[] {
  const chat: ChooserRow = { kind: "chat", value: CHAT_VALUE };
  const add: ChooserRow = { kind: "add", value: ADD_VALUE };
  const rows = projects.map(
    (project): ChooserRow => ({ kind: "project", value: `project:${project.key}`, project }),
  );
  if (!query.trim()) {
    const at = Math.min(1, rows.length);
    return [...rows.slice(0, at), chat, ...rows.slice(at), add];
  }
  const scoreOf = paletteScorer(query);
  const ranked = projects
    .map((project) => ({ project, score: scoreOf(project.name, [project.path]) }))
    .filter((entry) => entry.score > 0)
    .sort((left, right) => right.score - left.score)
    .map(
      ({ project }): ChooserRow => ({ kind: "project", value: `project:${project.key}`, project }),
    );
  return [
    ...ranked,
    ...(scoreOf(words.chat, words.chatKeywords) > 0 ? [chat] : []),
    ...(scoreOf(words.add, words.addKeywords) > 0 ? [add] : []),
  ];
}
