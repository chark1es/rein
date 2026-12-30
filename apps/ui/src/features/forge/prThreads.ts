import { useState } from "react";

import type { ThreadSummary } from "@/gen";
import { useApp } from "@/lib/store/appStore";

/** What the page needs of a thread, to list it and to hand it a pull request. */
const FIELDS = [
  "thread_id",
  "title",
  "branch",
  "workspace_path",
  "project_path",
  "parent_thread_id",
  "host",
  "harness",
  "model",
] as const satisfies readonly (keyof ThreadSummary)[];

/** `last_activity` is from when one of the other fields changed last. */
export type PrThread = Pick<ThreadSummary, (typeof FIELDS)[number] | "last_activity">;

/** Keeps the list it gave until a thread came, went or changed in one of `FIELDS`. */
export function threadList() {
  let from: Readonly<Record<string, ThreadSummary>> | null = null;
  let list: PrThread[] = [];
  return (threads: Readonly<Record<string, ThreadSummary>>): PrThread[] => {
    if (threads === from) return list;
    from = threads;
    const next = Object.values(threads);
    const same =
      next.length === list.length &&
      next.every((thread, index) =>
        FIELDS.every((field) => thread[field] === list[index]?.[field]),
      );
    if (!same) list = next;
    return list;
  };
}

/**
 * The threads, without redrawing the page for each step an agent takes. Their
 * order by activity is therefore as of the last such change, which also keeps
 * lists that start with the latest one from reordering under the pointer.
 */
export function usePrThreads(): PrThread[] {
  const [select] = useState(threadList);
  return useApp((state) => select(state.threads));
}
