import { threadKey } from "@/lib/store/pageOwner";

/**
 * The threads whose composer is on screen. Words handed to one that is not
 * (the IDE shows its thread without a composer) go to the stored draft instead
 * of waiting in memory for it (ADR-260).
 */
const shown = new Map<string, number>();

const keyOf = (host: string, threadId: string) => threadKey(threadId, host);

/** Marks a thread's composer as on screen; the result takes it off again. */
export function showComposer(host: string, threadId: string): () => void {
  const key = keyOf(host, threadId);
  shown.set(key, (shown.get(key) ?? 0) + 1);
  return () => {
    const left = (shown.get(key) ?? 1) - 1;
    if (left > 0) shown.set(key, left);
    else shown.delete(key);
  };
}

export function composerShown(host: string, threadId: string): boolean {
  return shown.has(keyOf(host, threadId));
}
