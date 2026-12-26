import type { ThreadSummary } from "@/gen";
import { isArchived } from "@/lib/inbox";
import { type MachineKey, stableThreadId } from "@/lib/store/machines";
import { moveClosed } from "@/lib/threadMenu";

// Local navigation wins over delayed visit acknowledgements and clock differences
// between computers. Keep only IDs in memory; a reload uses the daemon's visits.
const visits: string[] = [];

export function rememberVisit(thread: string, machine: MachineKey | null) {
  const key = stableThreadId(thread, machine);
  const previous = visits.indexOf(key);
  if (previous >= 0) visits.splice(previous, 1);
  visits.unshift(key);
  if (visits.length > 32) visits.pop();
}

export function renameVisit(from: string, to: string, machine: MachineKey | null) {
  const index = visits.indexOf(stableThreadId(from, machine));
  if (index >= 0) visits[index] = stableThreadId(to, machine);
}

export function forgetVisits() {
  visits.length = 0;
}

type Candidate = { thread: ThreadSummary; rank: number; visited: number; active: number };

function before(a: Candidate, b: Candidate) {
  return (a.rank - b.rank || b.visited - a.visited || b.active - a.active) < 0;
}

/** The palette needs only two rows. The shortcut needs an actual visit. */
export function recentThreads(
  threads: Record<string, ThreadSummary>,
  current: string | null,
  focus: MachineKey | null,
) {
  const rank = new Map(visits.map((id, i) => [id, i]));
  let first: Candidate | undefined;
  let second: Candidate | undefined;
  for (const thread of Object.values(threads)) {
    if (
      thread.thread_id === current ||
      thread.parent_thread_id ||
      thread.side_chat_of ||
      isArchived(thread) ||
      moveClosed(thread)
    )
      continue;
    const candidate = {
      thread,
      rank: rank.get(stableThreadId(thread.thread_id, focus)) ?? visits.length,
      visited: Date.parse(thread.last_visited_at ?? "") || 0,
      active: Date.parse(thread.last_activity) || 0,
    };
    if (!first || before(candidate, first)) {
      second = first;
      first = candidate;
    } else if (!second || before(candidate, second)) {
      second = candidate;
    }
  }
  return {
    last: first && (first.rank < visits.length || first.visited) ? first.thread : undefined,
    rows: first ? (second ? [first.thread, second.thread] : [first.thread]) : [],
  };
}
