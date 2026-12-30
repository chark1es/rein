import { useSyncExternalStore } from "react";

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
};

const NONE_CLOSED: ReadonlySet<string> = new Set();

let state: ThreadFindState = {
  open: false,
  threadId: null,
  query: "",
  nonce: 0,
  revealedTool: null,
  closedRows: NONE_CLOSED,
};
const listeners = new Set<() => void>();

function set(next: ThreadFindState): void {
  state = next;
  for (const listener of listeners) listener();
}

export function getThreadFind(): ThreadFindState {
  return state;
}

/** Opens the bar on `threadId`, keeping the last query unless one is given. */
export function openThreadFind(threadId: string, query?: string): void {
  set({
    open: true,
    threadId,
    query: query ?? state.query,
    nonce: state.nonce + 1,
    revealedTool: state.threadId === threadId ? state.revealedTool : null,
    closedRows: state.threadId === threadId ? state.closedRows : NONE_CLOSED,
  });
}

export function setThreadFindQuery(query: string): void {
  if (state.query !== query) set({ ...state, query });
}

export function closeThreadFind(): void {
  if (state.open) set({ ...state, open: false, revealedTool: null, closedRows: NONE_CLOSED });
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
