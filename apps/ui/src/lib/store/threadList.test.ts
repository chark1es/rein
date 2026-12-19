import { describe, expect, it } from "vitest";
import type { ThreadSummary } from "@/gen";
import { mergeThreadList, sameJson } from "./threadList";

function row(threadId: string, extra: Partial<ThreadSummary> = {}): ThreadSummary {
  return {
    thread_id: threadId,
    title: threadId,
    agent_state: "idle",
    limit: null,
    ...extra,
  } as ThreadSummary;
}

describe("sameJson", () => {
  it("compares nested objects and arrays by value", () => {
    expect(sameJson({ a: [1, { b: 2 }] }, { a: [1, { b: 2 }] })).toBe(true);
    expect(sameJson({ a: [1, { b: 2 }] }, { a: [1, { b: 3 }] })).toBe(false);
    expect(sameJson({ a: [1] }, { a: [1, 2] })).toBe(false);
    expect(sameJson({ a: 1 }, { a: 1, b: 2 })).toBe(false);
    expect(sameJson({ a: null }, { a: undefined })).toBe(false);
    expect(sameJson([], {})).toBe(false);
  });

  it("treats a field left out like one set to undefined", () => {
    expect(sameJson({ a: 1, b: undefined }, { a: 1 })).toBe(true);
    expect(sameJson({ a: 1 }, { a: 1, b: undefined })).toBe(true);
  });
});

describe("mergeThreadList (ADR-204)", () => {
  it("keeps rows from events above the head, listed or not", () => {
    const live = row("a", { agent_state: "thinking" });
    const fresh = row("b");
    const current = { a: live, b: fresh, c: row("c") };
    const seqs = { a: 12, b: 11, c: 4 };
    const merged = mergeThreadList(current, seqs, [row("a"), row("d")], 10);
    expect(merged.a).toBe(live);
    expect(merged.b).toBe(fresh);
    expect(merged.c).toBeUndefined();
    expect(merged.d).toBeDefined();
  });

  it("takes the list's row at or below the head", () => {
    const current = { a: row("a", { title: "old" }) };
    const merged = mergeThreadList(current, { a: 10 }, [row("a", { title: "new" })], 10);
    expect(merged.a?.title).toBe("new");
  });

  it("returns the same map when nothing changed, and the same objects for equal rows", () => {
    const current = {
      a: row("a"),
      b: row("b", { limit: { harness: null, reset_at: null, message: "x" } }),
    };
    const listed = JSON.parse(JSON.stringify(Object.values(current))) as ThreadSummary[];
    expect(mergeThreadList(current, {}, listed, 3)).toBe(current);
    expect(mergeThreadList(current, {}, listed, undefined)).toBe(current);
    const changed = [
      listed[0] as ThreadSummary,
      row("b", { limit: { harness: null, reset_at: null, message: "y" } }),
    ];
    const merged = mergeThreadList(current, {}, changed, 3);
    expect(merged).not.toBe(current);
    expect(merged.a).toBe(current.a);
    expect(merged.b).not.toBe(current.b);
  });

  it("keeps optimistic rows named in keep", () => {
    const temp = row("temp_1");
    const merged = mergeThreadList({ temp_1: temp }, {}, [row("a")], 5, ["temp_1"]);
    expect(merged.temp_1).toBe(temp);
    expect(merged.a).toBeDefined();
  });

  it("without a head takes the list as it is", () => {
    const current = { a: row("a", { title: "live" }), b: row("b") };
    const merged = mergeThreadList(current, { a: 99, b: 99 }, [row("a")], undefined);
    expect(merged.a?.title).toBe("a");
    expect(merged.b).toBeUndefined();
  });
});
