/**
 * The permission mode of a running turn (ADR-322, ADR-325).
 *
 * A thread's `runtime_mode` is what a person chose. A turn that runs already can
 * have another one, and a daemon that reports `turn_runtime_mode` says which: that
 * is shown as it is, on every device and after a reload. With an older daemon this
 * remembers the mode from the summaries as they come, for every thread this app
 * hears of, so that a stricter mode is never shown as in force while an agent still
 * works in the looser one. Of a turn whose mode changed before the app first heard
 * of it nothing is known then.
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

/** The loosest of `modes` that lets an agent do more than `mode`; null when none does. */
export function loosestBeyond(
  mode: RuntimeMode,
  modes: readonly RuntimeMode[],
): RuntimeMode | null {
  const loosest = modes.reduce(looser, mode);
  return AUTONOMY[loosest] > AUTONOMY[mode] ? loosest : null;
}

/**
 * Whether a session that runs takes a mode up at once, as far as anybody can
 * say (`set_runtime_mode` in `crates/rein-harness`). Only Claude Code confirms
 * the change on the running session, and Plan mode waits for a fresh one where
 * this one remembers permissions, which the summary does not say. The others:
 *
 * - Codex carries the mode with each prompt it is sent. A turn is announced
 *   before its prompt goes out, which can take a while (a checkpoint, another
 *   computer's grant), so a change in between is in force for that very turn,
 *   and nothing says whether it came in time.
 * - OpenCode's rules are written to the session at once, but nothing says that
 *   a turn already running reads them again.
 * - An ACP agent takes it at once, or only when it is started again: that
 *   depends on the agent.
 */
export function takenAtOnce(harness: HarnessKind, mode: RuntimeMode): boolean {
  return harness === "claude_code" && mode !== "plan";
}

/** A running turn: the mode the thread has, and the one the turn may still have. */
type Turn = {
  /** Empty with a daemon that does not name its turns. */
  readonly id: string;
  readonly harness: HarnessKind;
  readonly mode: RuntimeMode;
  readonly may: RuntimeMode;
  /** `may` is the daemon's own word, not a guess. */
  readonly said?: true;
  /**
   * What the thread said was missed for a while during this turn: any mode may
   * have been set and taken back. With it, whether the agent was at work by then.
   */
  readonly gap?: { readonly worked: boolean };
};

const turns = new Map<string, Turn>();
const listeners = new Set<() => void>();

/** Whether the agent did anything in the turn: before that its session may still be starting. */
function sessionRuns(log: ThreadLog | undefined, turnId: string): boolean {
  const turn = log?.turns.find((candidate) => candidate.id === turnId);
  return turn?.items.some((item) => item.kind !== "message" || item.role !== "user") ?? false;
}

/**
 * Takes up what a thread's summary says; `id` is its merged-list id, and `log`
 * its transcript as it was then. Every summary counts, also one that the next
 * replaces before anything is drawn: the turn may have taken up its mode.
 */
export function noteTurnMode(id: string, summary: ThreadSummary, log?: ThreadLog): void {
  const known = turns.get(id);
  let next: Turn | undefined;
  if (isTurnRunning(summary)) {
    const mode = summary.runtime_mode ?? "approval_required";
    const turnId = summary.active_turn_id ?? "";
    const { harness, turn_runtime_mode: said } = summary;
    if (said !== undefined) {
      if (known?.id === turnId && known.said && known.mode === mode && known.may === said) return;
      next = { id: turnId, harness, mode, may: said, said: true };
    } else if (known?.id !== turnId) next = { id: turnId, harness, mode, may: mode };
    else if (known.mode === mode && !known.said) return;
    else {
      // A session that is still starting has the settings it was started with. A
      // daemon that stopped saying the turn's mode (an older one took its place)
      // leaves the last one it said as what the turn may have.
      const taken = !known.said && takenAtOnce(harness, mode) && sessionRuns(log, turnId);
      // Otherwise the looser one, for as long as this turn runs (ADR-322).
      const may = taken ? mode : looser(known.may, mode);
      next = { id: turnId, harness, mode, may, ...(known.gap && !taken ? { gap: known.gap } : {}) };
    }
  }
  if (!known && !next) return;
  if (next) turns.set(id, next);
  else turns.delete(id);
  changed();
}

function changed(): void {
  for (const listener of [...listeners]) listener();
}

/**
 * A turn of `id` began or ended. A daemon that names its turns says so in the
 * summary as well; with an older one, a queued turn that starts at once is told
 * from the one before by this alone, and has nothing of its mode.
 */
export function noteTurnEdge(id: string): void {
  if (turns.get(id)?.id !== "") return;
  turns.delete(id);
  changed();
}

/**
 * What `key`'s threads said since the connection dropped is lost: the daemon has
 * too much to replay and sends a snapshot. For the turns that were running nobody
 * can say which modes they went through meanwhile. Where the daemon says a turn's
 * mode, the list that is on its way does, so nothing is claimed in between that
 * would be taken back a moment later; should it say none, the gap counts again.
 */
export function noteTurnGap(
  key: MachineKey | null,
  logs: Readonly<Record<string, ThreadLog>>,
): void {
  let any = false;
  for (const [id, turn] of turns) {
    const { machine, threadId } = splitThreadId(id);
    if (machine !== key) continue;
    turns.set(id, { ...turn, gap: { worked: sessionRuns(logs[threadId], turn.id) } });
    any = true;
  }
  if (any) changed();
}

/**
 * Whether a running turn may have any mode at all, because a part of what
 * happened to it was missed. A mode its harness takes up at once is the turn's
 * own again, whatever came before.
 */
export function turnModeUnknown(id: string): boolean {
  const turn = turns.get(id);
  if (turn?.said) return false;
  return turn?.gap !== undefined && !(turn.gap.worked && takenAtOnce(turn.harness, turn.mode));
}

/** The mode the running turn of a thread has, or may have; null when it is the thread's own. */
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

/**
 * The computer in front can get its key only once it is known, and its threads' ids
 * then change with it. What was held for a running turn goes along, or the stricter
 * mode would be claimed for it. Another computer's turn has another name.
 */
function nameFront(unnamed: Slice["threads"] | undefined, { focus, threads }: Threads): void {
  if (!focus || !unnamed) return;
  for (const [id, turn] of [...turns]) {
    const now = splitThreadId(id).machine === null ? threads[id] : undefined;
    if (!now || !(turn.id ? now.active_turn_id === turn.id : now === unnamed[id])) continue;
    const named = scopedThreadId(focus, id);
    if (!turns.has(named)) turns.set(named, turn);
  }
}

type Slice = { threads: Record<string, ThreadSummary>; logs: Record<string, ThreadLog> };
type Threads = Slice & { focus: MachineKey | null; elsewhere: Record<MachineKey, Slice> };

/**
 * Follows every computer's threads as they are in the store. The summaries that
 * come one by one are noted as they are folded in (`flushEvents`); this takes up
 * the lists that are read whole.
 */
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
    nameFront(before.get(""), state);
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
