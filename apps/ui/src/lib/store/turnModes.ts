/**
 * The permission mode a running turn may still have (ADR-322).
 *
 * A thread's `runtime_mode` is what a person chose. A turn that runs already can
 * keep the mode it began in, and the summary does not say so. This remembers it
 * from the summaries as they come, for every thread this app hears of, so that a
 * stricter mode is never shown as in force while an agent still works in the
 * looser one. Of a turn whose mode changed before the app first heard of it
 * nothing is known: that needs the daemon.
 */
import type { HarnessKind, RuntimeMode, ThreadSummary } from "@/gen";
import { isTurnRunning } from "@/lib/agent";
import { type MachineKey, scopedThreadId, splitThreadId } from "./machines";
import type { ThreadLog } from "./projection";

/** From the least an agent may do without asking to the most. */
const AUTONOMY: Record<RuntimeMode, number> = {
  plan: 0,
  approval_required: 1,
  auto_accept_edits: 2,
  full_access: 3,
};
const looser = (a: RuntimeMode, b: RuntimeMode) => (AUTONOMY[a] >= AUTONOMY[b] ? a : b);

/**
 * When a running turn takes up a mode it is given, as each harness has it
 * (`set_runtime_mode` in `crates/rein-harness`):
 *
 * - Codex carries the mode with each turn it starts: the next one.
 * - Claude Code confirms the change on the running session, at once. Plan mode
 *   waits for a fresh session where this one remembers permissions, which the
 *   summary does not say.
 * - OpenCode's rules are written to the session at once, but nothing says that
 *   a turn already running reads them again.
 * - An ACP agent takes it at once, or only when it is started again: that
 *   depends on the agent.
 */
export function modeStarts(harness: HarnessKind, mode: RuntimeMode): "now" | "next" | "unclear" {
  if (harness === "codex") return "next";
  if (harness === "claude_code" && mode !== "plan") return "now";
  return "unclear";
}

/** A running turn: the mode the thread has, and the one the turn may still have. */
type Turn = { readonly id: string; readonly mode: RuntimeMode; readonly may: RuntimeMode };

const turns = new Map<string, Turn>();
const listeners = new Set<() => void>();

/** Whether the agent did anything in the turn: before that its session may still be starting. */
function sessionRuns(log: ThreadLog | undefined, turnId: string): boolean {
  const turn = log?.turns.find((candidate) => candidate.id === turnId);
  return turn?.items.some((item) => item.kind !== "message" || item.role !== "user") ?? false;
}

/** Takes up what a thread's summary says now; `id` is its merged-list id. */
export function noteTurnMode(id: string, summary: ThreadSummary, log?: ThreadLog): void {
  const known = turns.get(id);
  let next: Turn | undefined;
  if (isTurnRunning(summary)) {
    const mode = summary.runtime_mode ?? "approval_required";
    const turnId = summary.active_turn_id ?? "";
    if (known?.id !== turnId) next = { id: turnId, mode, may: mode };
    else if (known.mode === mode) return;
    else {
      const starts = modeStarts(summary.harness, mode);
      // A session that is still starting has the settings it was started with.
      const now = starts === "now" && sessionRuns(log, turnId);
      const may = now ? mode : starts === "next" ? known.may : looser(known.may, mode);
      next = { id: turnId, mode, may };
    }
  }
  if (!known && !next) return;
  if (next) turns.set(id, next);
  else turns.delete(id);
  for (const listener of [...listeners]) listener();
}

/** The mode the running turn of a thread may still have, or null when it is the thread's own. */
export function heldTurnMode(id: string): RuntimeMode | null {
  const turn = turns.get(id);
  return turn && turn.may !== turn.mode ? turn.may : null;
}

export function onTurnModes(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

type Slice = { threads: Record<string, ThreadSummary>; logs: Record<string, ThreadLog> };
type Threads = Slice & { focus: MachineKey | null; elsewhere: Record<MachineKey, Slice> };

/** Follows every computer's threads. Takes up only the summaries that changed. */
export function watchTurnModes(store: {
  getState(): Threads;
  subscribe(listener: () => void): () => void;
}): () => void {
  let maps = new Map<string, Record<string, ThreadSummary>>();
  const read = () => {
    const state = store.getState();
    const slices: [MachineKey, Slice][] = [
      [state.focus ?? "", state],
      ...Object.entries(state.elsewhere),
    ];
    if (
      slices.length === maps.size &&
      slices.every(([key, { threads }]) => maps.get(key) === threads)
    )
      return;
    const before = maps;
    maps = new Map(slices.map(([key, { threads }]) => [key, threads]));
    for (const [key, { threads, logs }] of slices) {
      const old = before.get(key);
      if (old === threads) continue;
      for (const [threadId, summary] of Object.entries(threads)) {
        if (old?.[threadId] === summary) continue;
        noteTurnMode(key ? scopedThreadId(key, threadId) : threadId, summary, logs[threadId]);
      }
    }
    for (const id of turns.keys()) {
      const { machine, threadId } = splitThreadId(id);
      if (!maps.get(machine ?? "")?.[threadId]) turns.delete(id);
    }
  };
  read();
  return store.subscribe(read);
}

export function resetTurnModesForTests(): void {
  turns.clear();
}
