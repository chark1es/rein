import { useSyncExternalStore } from "react";
import type { FindTarget } from "@/lib/threadFind";

/**
 * The find-in-thread bar (ADR-110): open or closed, for which thread, and
 * what it looks for. `nonce` changes on every open, so asking to open the bar
 * again (Cmd+F while it is open) selects its text again.
 */
export type ThreadFindState = {
  open: boolean;
  threadId: string | null;
  query: string;
  nonce: number;
  /**
   * The tool call holding the current match: shown even when tool calls are
   * hidden, and opened even when folded, until the bar moves on or closes
   * (T3 shows hidden tool output only while find needs it).
   */
  revealedTool: string | null;
  /**
   * The rows the person closed over the match on show: a tool call, or the
   * group it is in. The next step to a match opens them again.
   */
  closedRows: ReadonlySet<string>;
  /**
   * The message a search result named (ADR-314), until Find stands on it.
   * `looking` reads older pages for it. `gone` says it is not in the thread any
   * more, and `there` that it is on screen without the words marked: no other
   * match is chosen in its place. A new query ends it.
   */
  jump: FindJump | null;
};

export type FindJump = { target: FindTarget; state: "looking" | "gone" | "there" };

const NONE_CLOSED: ReadonlySet<string> = new Set();

let state: ThreadFindState = {
  open: false,
  threadId: null,
  query: "",
  nonce: 0,
  revealedTool: null,
  closedRows: NONE_CLOSED,
  jump: null,
};
const listeners = new Set<() => void>();

function set(next: ThreadFindState): void {
  state = next;
  for (const listener of listeners) listener();
}

export function getThreadFind(): ThreadFindState {
  return state;
}

/**
 * Opens the bar on `threadId`, keeping the last query unless one is given.
 * With a `target` it goes to that message and no other.
 */
export function openThreadFind(threadId: string, query?: string, target?: FindTarget): void {
  const same = state.open && state.threadId === threadId && query === undefined;
  set({
    open: true,
    threadId,
    query: query ?? state.query,
    nonce: state.nonce + 1,
    revealedTool: state.threadId === threadId ? state.revealedTool : null,
    closedRows: state.threadId === threadId ? state.closedRows : NONE_CLOSED,
    jump: target ? { target, state: "looking" } : same ? state.jump : null,
  });
}

export function setThreadFindQuery(query: string): void {
  if (state.query !== query) set({ ...state, query, jump: null });
}

/** The query as `jump`'s message has it, where it breaks the words over lines. */
export function refineJump(jump: FindJump, query: string): void {
  if (state.jump === jump) set({ ...state, query });
}

/** Ends `jump`: Find stands on its message, or the person moved on. A later one stays. */
export function endJump(jump: FindJump): void {
  if (state.jump === jump) set({ ...state, jump: null });
}

/** Where `jump` ended without a match to stand on. */
export function settleJump(jump: FindJump, end: "gone" | "there"): void {
  if (state.jump === jump) set({ ...state, jump: { ...jump, state: end } });
}

/** Jumps their own thread took up. */
const begun = new WeakSet<FindTarget>();

export function beginJump(jump: FindJump): void {
  begun.add(jump.target);
}

/**
 * Another thread is on screen: `jump` is not taken up on the way back. One not
 * begun yet belongs to the thread that is about to open.
 */
export function leaveJump(jump: FindJump): void {
  if (begun.has(jump.target)) endJump(jump);
}

export function closeThreadFind(): void {
  if (state.open) {
    set({ ...state, open: false, revealedTool: null, closedRows: NONE_CLOSED, jump: null });
  }
}

/**
 * Shows one tool call for the match the person just moved to; `null` puts it
 * back. What they closed over an earlier match opens for this one.
 */
export function revealToolForFind(toolCallId: string | null): void {
  if (state.revealedTool === toolCallId && state.closedRows.size === 0) return;
  set({ ...state, revealedTool: toolCallId, closedRows: NONE_CLOSED });
}

/** The person closed a row find had opened. */
export function closeRevealedRow(key: string): void {
  if (state.revealedTool !== null) {
    set({ ...state, closedRows: new Set([...state.closedRows, key]) });
  }
}

const never = () => () => undefined;

/**
 * Whether find keeps the row `key` open: it has the match on show (`has`), and
 * the person did not close it since. Only such a row listens.
 */
export function useRevealed(key: string, has: boolean): boolean {
  const read = () => has && !state.closedRows.has(key);
  return useSyncExternalStore(has ? subscribe : never, read, read);
}

/** The tool call find is showing in `threadId`, if any. */
export function useRevealedTool(threadId: string): string | null {
  const find = useThreadFind();
  return find.open && find.threadId === threadId ? find.revealedTool : null;
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export function useThreadFind(): ThreadFindState {
  return useSyncExternalStore(
    subscribe,
    () => state,
    () => state,
  );
}
