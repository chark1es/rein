/**
 * Thread groups (ADR-145), as T3 Code's Labs → Thread groups: threads with a
 * shared goal listed together, across projects and computers.
 *
 * A group has no record of its own. Each member carries `{id, name}` on its
 * own computer, and the lists merge members by id. A computer whose Thread
 * groups switch is off lists its threads as ordinary rows, so every function
 * here takes `inGroups`, which says whether a row's computer has it on.
 *
 * This module is pure: it sorts, merges and words nothing. The store sends
 * the requests and the components draw the rows.
 */
import type { ThreadGroup, ThreadGroupRef, ThreadSummary } from "@/gen";
import { isArchived, isSettled, isUnread, isWorking, needsAttention } from "@/lib/inbox";

/** The longest group name, as the daemon checks it. */
export const GROUP_NAME_MAX = 80;

/** Whether a row's computer has Thread groups on. */
export type InGroups = (thread: ThreadSummary) => boolean;

/** A thread's group while its computer lists groups, else none. */
export function groupOf(thread: ThreadSummary, inGroups: InGroups): ThreadGroupRef | null {
  return thread.group && inGroups(thread) ? thread.group : null;
}

/** Whether `a`'s name is newer than `b`'s: the daemon's rule, so every device agrees. */
export function namedAfter(
  a: Pick<ThreadGroup, "name" | "named_at">,
  b: Pick<ThreadGroup, "name" | "named_at">,
): boolean {
  const at = Date.parse(a.named_at) - Date.parse(b.named_at);
  if (at !== 0) return at > 0;
  return a.name > b.name;
}

/** One group as every connected computer's members make it up. */
export type MergedGroup = {
  id: string;
  /** The newest name any member carries. */
  name: string;
  namedAt: string;
  /**
   * Members on computers with the switch on, in the order they joined. An
   * archived one keeps its group, so a rename or ungroup reaches it too; a
   * count shown to the person uses `unarchivedMembers`.
   */
  members: ThreadSummary[];
};

function joinedMs(thread: ThreadSummary): number {
  const at = Date.parse(thread.group?.joined_at ?? "");
  return Number.isFinite(at) ? at : 0;
}

/** A group's order: the first thread to join lists first, new ones below. */
export function byJoin(left: ThreadSummary, right: ThreadSummary): number {
  return (
    joinedMs(left) - joinedMs(right) ||
    (left.thread_id < right.thread_id ? -1 : left.thread_id > right.thread_id ? 1 : 0)
  );
}

/**
 * Every group the rows make up, by id. A side chat or subagent child never
 * lists as a row, so it never makes up a group either.
 */
export function mergeGroups(
  threads: Iterable<ThreadSummary>,
  inGroups: InGroups,
): Map<string, MergedGroup> {
  const groups = new Map<string, MergedGroup>();
  for (const thread of threads) {
    if (thread.side_chat_of != null || thread.parent_thread_id != null) continue;
    const group = groupOf(thread, inGroups);
    if (!group) continue;
    const known = groups.get(group.id);
    if (!known) {
      groups.set(group.id, {
        id: group.id,
        name: group.name,
        namedAt: group.named_at,
        members: [thread],
      });
      continue;
    }
    known.members.push(thread);
    if (namedAfter(group, { name: known.name, named_at: known.namedAt })) {
      known.name = group.name;
      known.namedAt = group.named_at;
    }
  }
  for (const group of groups.values()) group.members.sort(byJoin);
  return groups;
}

/** The members a group's count names: archived ones are in no count (ADR-250). */
export function unarchivedMembers(group: MergedGroup): ThreadSummary[] {
  return group.members.filter((thread) => !isArchived(thread));
}

/** The group as a request names it, with its newest name. */
export function asGroup(group: MergedGroup): ThreadGroup {
  return { id: group.id, name: group.name, named_at: group.namedAt };
}

/** A run of a section's list: a thread by itself, or a group's heading and its rows. */
export type SectionUnit =
  | { kind: "thread"; thread: ThreadSummary }
  | { kind: "group"; group: MergedGroup; rows: ThreadSummary[] };

/**
 * A section's rows as T3 lists them with groups on. In Pinned a group takes
 * the place of its first pinned member; in Active, groups list above the
 * ungrouped threads, the group a thread joined most recently first, so a
 * group stays in place while its threads run or finish. A group's rows are
 * in the order they joined.
 */
export function sectionUnits(
  rows: readonly ThreadSummary[],
  section: "pinned" | "active",
  groups: ReadonlyMap<string, MergedGroup>,
  inGroups: InGroups,
): SectionUnit[] {
  const byGroup = new Map<string, ThreadSummary[]>();
  for (const thread of rows) {
    const group = groupOf(thread, inGroups);
    if (!group || !groups.has(group.id)) continue;
    const list = byGroup.get(group.id) ?? [];
    list.push(thread);
    byGroup.set(group.id, list);
  }
  const unitFor = (id: string): SectionUnit => {
    const group = groups.get(id) as MergedGroup;
    return { kind: "group", group, rows: [...(byGroup.get(id) ?? [])].sort(byJoin) };
  };
  if (section === "pinned") {
    const units: SectionUnit[] = [];
    const seen = new Set<string>();
    for (const thread of rows) {
      const group = groupOf(thread, inGroups);
      if (!group || !byGroup.has(group.id)) {
        units.push({ kind: "thread", thread });
      } else if (!seen.has(group.id)) {
        seen.add(group.id);
        units.push(unitFor(group.id));
      }
    }
    return units;
  }
  const newestJoin = (id: string) =>
    Math.max(...(byGroup.get(id) ?? []).map((thread) => joinedMs(thread)));
  const order = [...byGroup.keys()].sort(
    (left, right) => newestJoin(right) - newestJoin(left) || (left < right ? -1 : 1),
  );
  return [
    ...order.map(unitFor),
    ...rows
      .filter((thread) => {
        const group = groupOf(thread, inGroups);
        return !group || !byGroup.has(group.id);
      })
      .map((thread): SectionUnit => ({ kind: "thread", thread })),
  ];
}

/**
 * The rows a section's units show: a closed group shows none of its rows
 * except the thread on screen, which never hides (T3).
 */
export function shownUnitRows(
  units: readonly SectionUnit[],
  closed: ReadonlySet<string>,
  revealId: string | null,
): ThreadSummary[] {
  return units.flatMap((unit) => {
    if (unit.kind === "thread") return [unit.thread];
    if (!closed.has(unit.group.id)) return unit.rows;
    return unit.rows.filter((thread) => thread.thread_id === revealId);
  });
}

/** The rows a section's units list, in order. */
export function unitRows(units: readonly SectionUnit[]): ThreadSummary[] {
  return units.flatMap((unit) => (unit.kind === "thread" ? [unit.thread] : unit.rows));
}

/**
 * What a collapsed group shows in place of its count (T3 #55201): the most
 * urgent status among its rows. Needing the person comes first, then an
 * unread result (it takes priority over work in progress), then work.
 */
export type GroupUrgency = "needsYou" | "unread" | "working";

export function groupUrgency(rows: readonly ThreadSummary[], now: number): GroupUrgency | null {
  if (rows.some((thread) => needsAttention(thread, now))) return "needsYou";
  if (rows.some((thread) => isUnread(thread))) return "unread";
  if (rows.some((thread) => isWorking(thread) || thread.agent_state === "running_tool")) {
    return "working";
  }
  return null;
}

/**
 * The groups Add to group and Move to group offer: each with a thread that
 * is not settled, by name. A group whose threads are all settled or archived
 * hides until one of them is reopened (T3).
 */
export function listedGroups(groups: ReadonlyMap<string, MergedGroup>): MergedGroup[] {
  return [...groups.values()]
    .filter((group) => unarchivedMembers(group).some((thread) => !isSettled(thread)))
    .sort((left, right) => left.name.localeCompare(right.name) || (left.id < right.id ? -1 : 1));
}

/** A typed group name, cleaned the way the daemon checks it, or null when nothing is left. */
export function cleanGroupName(input: string): string | null {
  const name = [...input.replace(/[\p{Cc}\s]+/gu, " ").trim()].slice(0, GROUP_NAME_MAX).join("");
  const trimmed = name.trim();
  return trimmed === "" ? null : trimmed;
}

/**
 * What typing `name` in the group dialog does (T3): the name of a listed
 * group joins it; any other name, a settled group's included, creates a new
 * group.
 */
export function groupForName(name: string, listed: readonly MergedGroup[]): MergedGroup | null {
  const wanted = name.trim().toLocaleLowerCase();
  return listed.find((group) => group.name.toLocaleLowerCase() === wanted) ?? null;
}

/** A new group named `name`, with a random id so two groups of one name stay apart. */
export function newGroup(name: string, now: Date, random: () => string): ThreadGroup {
  return {
    id: `grp_${random()
      .replace(/[^A-Za-z0-9]/g, "")
      .slice(0, 40)}`,
    name,
    named_at: now.toISOString(),
  };
}

/**
 * The renames a computer missed while it was offline (ADR-145): for each
 * computer, each group whose members there carry an older name than the
 * newest any computer has. Sending it brings that computer up to date; the
 * daemon keeps a newer name it already has, so a repeat is harmless.
 */
export function staleGroupNames(
  threads: Iterable<{ machine: string; thread: ThreadSummary }>,
  groups: ReadonlyMap<string, MergedGroup>,
): Array<{ machine: string; group: ThreadGroup }> {
  const out = new Map<string, { machine: string; group: ThreadGroup }>();
  for (const { machine, thread } of threads) {
    const own = thread.group;
    if (!own) continue;
    const merged = groups.get(own.id);
    if (!merged) continue;
    const newest = { name: merged.name, named_at: merged.namedAt };
    if (!namedAfter(newest, own)) continue;
    out.set(`${machine}\u0000${own.id}`, { machine, group: asGroup(merged) });
  }
  return [...out.values()];
}
