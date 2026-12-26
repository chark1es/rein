import { afterEach, describe, expect, it } from "vitest";
import type { ThreadSummary } from "@/gen";
import { forgetVisits, recentThreads, rememberVisit, renameVisit } from "./recentThreads";
import { scopedThreadId } from "./store/machines";

function row(id: string, extra: Partial<ThreadSummary> = {}) {
  return { thread_id: id, last_activity: "2026-01-01T00:00:00Z", ...extra } as ThreadSummary;
}

describe("recent threads", () => {
  afterEach(forgetVisits);

  it("keeps visits distinct when computers with matching thread ids swap places", () => {
    rememberVisit("temp", "local");
    rememberVisit("a", "machine:b");
    renameVisit("temp", "a", "local");
    const local = scopedThreadId("local", "a");
    expect(recentThreads({ a: row("a"), [local]: row(local) }, "a", "machine:b").rows).toEqual([
      row(local),
    ]);
    rememberVisit("a", "local");
    const remote = scopedThreadId("machine:b", "a");
    expect(recentThreads({ a: row("a"), [remote]: row(remote) }, "a", "local").rows).toEqual([
      row(remote),
    ]);
  });

  it("uses daemon visits before activity, skipping archived, moved and nested threads", () => {
    const threads = {
      archived: row("archived", { archived_at: "2026-01-06T00:00:00Z" }),
      nested: row("nested", { parent_thread_id: "a" }),
      side: row("side", { side_chat_of: "a" }),
      moved: row("moved", {
        computer_move: {
          id: "attempt",
          computer: "atlas",
          name: "Atlas",
          project_id: "api",
          phase: { state: "departed", thread_id: "remote" },
        },
      }),
      busy: row("busy", { last_activity: "2026-01-10T00:00:00Z" }),
      read: row("read", { last_visited_at: "2026-01-03T00:00:00Z" }),
      older: row("older", { last_visited_at: "2026-01-02T00:00:00Z" }),
    };
    expect(recentThreads({ busy: threads.busy }, null, "local").last).toBeUndefined();
    expect(recentThreads(threads, null, "local").last).toBe(threads.read);
    for (const id of ["archived", "nested", "side", "moved"]) rememberVisit(id, "local");
    expect(recentThreads(threads, null, "local").rows).toEqual([threads.read, threads.older]);
    expect(recentThreads(threads, "read", "local").rows).toEqual([threads.older, threads.busy]);
  });
});
