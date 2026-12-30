import { useCallback, useEffect, useRef } from "react";

import { useLatest } from "@/hooks/use-latest";
import type { IssuesMemory } from "./pageMemory";

/**
 * Hands out what every read of the issue kept under `key` goes through, so that a
 * refused one is remembered nowhere. When it was a pane before this one that asked,
 * `again` is called: what is on screen can be from the copy that went, and is read anew.
 */
export function useIssueReading(
  memory: IssuesMemory | undefined,
  key: string,
  isRefused: (cause: unknown) => boolean,
  again: () => void,
): <T>(read: Promise<T>) => Promise<T> {
  const onScreen = useRef(false);
  const latest = useLatest(again);
  useEffect(() => {
    onScreen.current = true;
    const hear = (gone: string) => {
      if (gone === key) latest.current();
    };
    memory?.onLateIssue.add(hear);
    return () => {
      onScreen.current = false;
      memory?.onLateIssue.delete(hear);
    };
  }, [memory, key]);
  return useCallback(
    <T>(read: Promise<T>) =>
      memory ? memory.reading(key, read, isRefused, () => !onScreen.current) : read,
    [memory, key, isRefused],
  );
}
