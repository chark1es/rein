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
};

let state: ThreadFindState = { open: false, threadId: null, query: "", nonce: 0 };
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
  });
}

export function setThreadFindQuery(query: string): void {
  if (state.query !== query) set({ ...state, query });
}

export function closeThreadFind(): void {
  if (state.open) set({ ...state, open: false });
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
