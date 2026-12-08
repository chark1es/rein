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
};

let state: ThreadFindState = {
  open: false,
  threadId: null,
  query: "",
  nonce: 0,
  revealedTool: null,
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
  });
}

export function setThreadFindQuery(query: string): void {
  if (state.query !== query) set({ ...state, query });
}

export function closeThreadFind(): void {
  if (state.open) set({ ...state, open: false, revealedTool: null });
}

/** Shows one tool call for the current match; `null` puts it back. */
export function revealToolForFind(toolCallId: string | null): void {
  if (state.revealedTool !== toolCallId) set({ ...state, revealedTool: toolCallId });
}

/** The tool call find is showing in `threadId`, if any. */
export function useRevealedTool(threadId: string): string | null {
  const find = useThreadFind();
  return find.open && find.threadId === threadId ? find.revealedTool : null;
}

export function useThreadFind(): ThreadFindState {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => state,
    () => state,
  );
}
