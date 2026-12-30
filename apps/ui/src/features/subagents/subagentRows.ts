/**
 * One list of every subagent a thread has, past and present (ADR-155).
 *
 * A thread can have two kinds: rein's own (`SubagentView`, child threads the
 * daemon supervises) and the harness's own (`NativeSubagent`, Claude's `Agent`
 * tool runs, journaled on the thread). The Subagents tab and the timeline show
 * them as one kind of row, grouped the way T3 Code's panel does: work that is
 * still going (or waiting on the person) on top, newest first, each with its
 * nested subagents under it; finished ones below, folded by default.
 */

import type { NativeSubagent, SubagentView, ThreadSummary } from "@/gen";
import { isTurnRunning } from "@/lib/agent";
import { i18n } from "@/lib/i18n";
import type { ThreadLog, TurnItem } from "@/lib/store/projection";

export type SubagentRowStatus =
  | "starting"
  | "running"
  | "waiting"
  | "scheduled"
  | "completed"
  | "failed"
  | "stopped";

export type SubagentRow = {
  /** `sa:<subagent id>` for rein's own, `native:<task id>` for the harness's. */
  key: string;
  title: string;
  status: SubagentRowStatus;
  /** Still working or waiting on the person. */
  active: boolean;
  /** 1 for a subagent of the thread's own agent. */
  depth: number;
  /** The row this one nests under, when it is nested. */
  parentKey: string | null;
  startedAt: string;
  finishedAt: string | null;
  model: string | null;
  /** Which kind it is, with the record behind it. */
  source: { kind: "rein"; view: SubagentView } | { kind: "native"; subagent: NativeSubagent };
  /**
   * The parent's subagent this one is nested in, when it runs inside a child
   * on another computer (ADR-157): stopping it, answering it and opening it
   * go through that child.
   */
  via?: SubagentView;
};

export type SubagentGroups = {
  /** Running and waiting rows, each followed by its nested rows. */
  active: SubagentRow[];
  /** Finished rows, each followed by its nested rows. */
  finished: SubagentRow[];
  /** Rows waiting on the person. */
  waiting: number;
  total: number;
};

const ACTIVE: ReadonlySet<SubagentRowStatus> = new Set([
  "starting",
  "running",
  "waiting",
  "scheduled",
]);

export function isActiveStatus(status: SubagentRowStatus): boolean {
  return ACTIVE.has(status);
}

/** Every harness subagent in a thread's log, newest view of each. */
export function nativeSubagentsOf(log: ThreadLog | undefined): NativeSubagent[] {
  if (!log) return [];
  const byId = new Map<string, NativeSubagent>();
  for (const turn of log.turns) {
    for (const item of turn.items) {
      if (item.kind === "native_subagent") byId.set(item.subagent.task_id, item.subagent);
    }
  }
  return [...byId.values()];
}

/**
 * Whether the thread's session can still be running a harness subagent.
 *
 * A subagent the stream left running cannot outlive the session: when the
 * thread has no turn open and no background task with its id, the session
 * that ran it is gone (a daemon restart, a crash) and the row reads as
 * stopped rather than running forever.
 */
function nativeStillRunning(subagent: NativeSubagent, thread: ThreadSummary | undefined): boolean {
  if (!thread) return true;
  if (isTurnRunning(thread)) return true;
  return (thread.waits ?? []).some(
    (wait) => wait.kind === "task" && wait.task_id === subagent.task_id,
  );
}

function nativeStatus(
  subagent: NativeSubagent,
  thread: ThreadSummary | undefined,
): SubagentRowStatus {
  switch (subagent.status) {
    case "running":
    case "awaiting_approval":
      if (!nativeStillRunning(subagent, thread)) return "stopped";
      return subagent.status === "running" ? "running" : "waiting";
    case "completed":
      return "completed";
    case "failed":
      return "failed";
    case "stopped":
      return "stopped";
  }
}

function reinStatus(view: SubagentView): SubagentRowStatus {
  switch (view.state) {
    case "starting":
      return "starting";
    case "running":
      return "running";
    case "awaiting_approval":
      return "waiting";
    case "scheduled":
      return "scheduled";
    case "completed":
      return "completed";
    case "failed":
    case "budget_exceeded":
      return "failed";
    case "cancelled":
      return "stopped";
  }
}

/** A child's name: the title it was given, else its task. */
export function subagentTitle(view: SubagentView): string {
  return view.launch?.title ?? view.task;
}

export function rowFromView(view: SubagentView): SubagentRow {
  const status = reinStatus(view);
  return {
    key: `sa:${view.subagent_id}`,
    title: subagentTitle(view),
    status,
    active: isActiveStatus(status),
    depth: Math.max(1, view.depth),
    parentKey: null,
    startedAt: view.started_at ?? view.created_at,
    finishedAt: view.finished_at,
    model: view.model || null,
    source: { kind: "rein", view },
  };
}

export function rowFromNative(
  subagent: NativeSubagent,
  thread: ThreadSummary | undefined,
): SubagentRow {
  const status = nativeStatus(subagent, thread);
  return {
    key: `native:${subagent.task_id}`,
    title: subagent.title,
    status,
    active: isActiveStatus(status),
    depth: Math.max(1, subagent.depth),
    parentKey: subagent.parent_task_id ? `native:${subagent.parent_task_id}` : null,
    startedAt: subagent.started_at,
    finishedAt: subagent.finished_at,
    model: subagent.model,
    source: { kind: "native", subagent },
  };
}

/**
 * The subagents a child on another computer runs itself, as that computer
 * reported them (ADR-157): its harness's own and the rein subagents it
 * started, nested under the child's row.
 */
export function nestedRows(view: SubagentView): SubagentRow[] {
  // A child on another computer reports what it runs in `remote`; one here
  // in `nested`. Either way the rows are the same.
  const remote = view.remote ?? view.nested;
  if (!remote) return [];
  const own = `sa:${view.subagent_id}`;
  const natives = (remote.native_subagents ?? []).map((subagent): SubagentRow => {
    // As reported: a background task can keep working (and asking) after the
    // child returned its answer. Its computer reports it stopped when it ends
    // or the child's session is torn down.
    const status = nativeStatus(subagent, undefined);
    return {
      key: `nested:${view.subagent_id}:native:${subagent.task_id}`,
      title: subagent.title,
      status,
      active: isActiveStatus(status),
      depth: Math.max(1, view.depth) + Math.max(1, subagent.depth),
      parentKey: subagent.parent_task_id
        ? `nested:${view.subagent_id}:native:${subagent.parent_task_id}`
        : own,
      startedAt: subagent.started_at,
      finishedAt: subagent.finished_at,
      model: subagent.model,
      source: { kind: "native", subagent },
      via: view,
    };
  });
  const children = (remote.subagents ?? []).map((child): SubagentRow => {
    const row = rowFromView(child);
    return { ...row, depth: Math.max(1, view.depth) + 1, parentKey: own, via: view };
  });
  return [...natives, ...children];
}

/** The id a nested row is stopped by through its child: a task id or a subagent id. */
export function nestedId(row: SubagentRow): string {
  return row.source.kind === "native" ? row.source.subagent.task_id : row.source.view.subagent_id;
}

type Node = { row: SubagentRow; children: Node[]; subtreeActive: boolean; sortTime: number };

function time(value: string | null): number {
  const parsed = value ? Date.parse(value) : Number.NaN;
  return Number.isFinite(parsed) ? parsed : 0;
}

/** Live work first, then the newest, then a stable key order (T3 Code's order). */
function compare(left: Node, right: Node): number {
  if (left.subtreeActive !== right.subtreeActive) return left.subtreeActive ? -1 : 1;
  if (left.sortTime !== right.sortTime) return right.sortTime - left.sortTime;
  return left.row.key < right.row.key ? -1 : left.row.key > right.row.key ? 1 : 0;
}

function flatten(nodes: Node[], into: SubagentRow[], depth: number): void {
  for (const node of nodes) {
    into.push(depth === node.row.depth ? node.row : { ...node.row, depth });
    flatten(node.children, into, depth + 1);
  }
}

/** Groups a thread's subagents for the panel. */
export function groupSubagents(rows: SubagentRow[]): SubagentGroups {
  const nodes = new Map<string, Node>();
  for (const row of rows) {
    nodes.set(row.key, {
      row,
      children: [],
      subtreeActive: row.active,
      sortTime: Math.max(time(row.startedAt), time(row.finishedAt)),
    });
  }
  const roots: Node[] = [];
  for (const node of nodes.values()) {
    const parent = node.row.parentKey ? nodes.get(node.row.parentKey) : undefined;
    if (parent && parent !== node) parent.children.push(node);
    else roots.push(node);
  }
  // A parent with live work under it stays with the live rows, and its
  // newest descendant decides where it sorts.
  const settle = (node: Node): void => {
    for (const child of node.children) {
      settle(child);
      node.subtreeActive ||= child.subtreeActive;
      node.sortTime = Math.max(node.sortTime, child.sortTime);
    }
    node.children.sort(compare);
  };
  for (const root of roots) settle(root);
  roots.sort(compare);

  const active: SubagentRow[] = [];
  const finished: SubagentRow[] = [];
  flatten(
    roots.filter((root) => root.subtreeActive),
    active,
    1,
  );
  flatten(
    roots.filter((root) => !root.subtreeActive),
    finished,
    1,
  );
  return {
    active,
    finished,
    waiting: rows.filter((row) => row.status === "waiting").length,
    total: rows.length,
  };
}

/** The status word for a row, in the panel's vocabulary. */
export function rowStatusLabel(row: SubagentRow): string {
  if (row.source.kind === "rein")
    return i18n.t(`threadShell:subagents.state.${row.source.view.state}`);
  return i18n.t(`threadShell:subagents.native.status.${row.status}`);
}

/** Elapsed time as `m:ss` (or `h:mm:ss`), from start to finish or to `now`. */
export function elapsedLabel(row: Pick<SubagentRow, "startedAt" | "finishedAt">, now: number) {
  const start = time(row.startedAt);
  if (!start) return "";
  const end = row.finishedAt ? time(row.finishedAt) : now;
  const seconds = Math.max(0, Math.floor((end - start) / 1_000));
  const hours = Math.floor(seconds / 3_600);
  const minutes = Math.floor((seconds % 3_600) / 60);
  const rest = String(seconds % 60).padStart(2, "0");
  return hours > 0 ? `${hours}:${String(minutes).padStart(2, "0")}:${rest}` : `${minutes}:${rest}`;
}

/**
 * A turn's items with each harness subagent standing where it was launched
 * (ADR-155): its line takes the place of the `Agent` tool call that started
 * it, as T3 Code's timeline does. A subagent whose launch is not in the turn
 * (a nested one, or one whose call fell out of a saved copy) stays where its
 * first view arrived.
 */
export function placeSubagentLines(items: readonly TurnItem[]): TurnItem[] {
  const launches = new Map<string, TurnItem>();
  for (const item of items) {
    if (item.kind === "native_subagent" && item.subagent.tool_call_id) {
      launches.set(item.subagent.tool_call_id, item);
    }
  }
  if (launches.size === 0) return [...items];
  const placed: TurnItem[] = [];
  const moved = new Set<TurnItem>();
  for (const item of items) {
    if (item.kind === "tool") {
      const line = launches.get(item.toolCall.tool_call_id);
      if (line) {
        placed.push(line);
        moved.add(line);
        continue;
      }
    }
    if (item.kind === "native_subagent" && moved.has(item)) continue;
    placed.push(item);
  }
  return placed;
}

/** "Can't reach <computer>" while an unfinished child's computer is out of reach. */
export function unreachableLabel(view: Pick<SubagentView, "remote" | "state">): string | null {
  if (!view.remote || view.remote.reachable) return null;
  if (
    view.state === "completed" ||
    view.state === "failed" ||
    view.state === "cancelled" ||
    view.state === "budget_exceeded"
  ) {
    return null;
  }
  return i18n.t("threadShell:subagents.remote.unreachable", { name: view.remote.machine_name });
}
