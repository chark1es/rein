import { describe, expect, it } from "vitest";
import type { ThreadSummary } from "@/gen";
import { frontThreadId, scopedThreadId } from "@/lib/store/machines";
import { activeThread } from "./thread-selection";

function summary(id: string, working: boolean): ThreadSummary {
  return {
    thread_id: id,
    working,
    agent_state: working ? "thinking" : "idle",
    last_activity: "2026-01-01T00:00:00.000Z",
  } as unknown as ThreadSummary;
}

describe("the selected thread (ADR-134)", () => {
  const threads = { t_1: summary("t_1", false), t_busy: summary("t_busy", true) };

  it("is the front's own thread when the selection names one", () => {
    expect(activeThread(threads, "t_1")?.thread_id).toBe("t_1");
  });

  it("is none for another computer's row, with no other thread in its place", () => {
    // The laptop's own t_1 is not the front's t_1, nor its working thread.
    expect(activeThread(threads, scopedThreadId("machine:m_laptop", "t_1"))).toBeNull();
  });

  it("reads a merged-list id as the front's daemon names it", () => {
    expect(frontThreadId("t_1")).toBe("t_1");
    expect(frontThreadId(scopedThreadId("machine:m_laptop", "t_1"))).toBeNull();
    expect(frontThreadId(null)).toBeNull();
  });
});
