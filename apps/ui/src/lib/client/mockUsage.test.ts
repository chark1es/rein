import { describe, expect, it, vi } from "vitest";

import type { UsagePrices, UsageReport } from "@/gen";
import { trimModelId } from "@/lib/model-id";

import {
  checkPlanMovesOnlyNamed,
  checkSeenRows,
  createMockTransport,
  effectiveModelMerges,
  planModelMerges,
} from "./mock";

/** Sends one request to the demo daemon and returns its `Ok` body. */
function harness() {
  const replies = new Map<number, unknown>();
  const transport = createMockTransport("default");
  transport.connect({
    onOpen: () => {},
    onMessage: (data) => {
      const frame = JSON.parse(data) as { kind: string; id?: number; result?: { Ok?: unknown } };
      if (frame.kind === "response" && frame.id !== undefined) {
        replies.set(frame.id, frame.result?.Ok);
      }
    },
    onClose: () => {},
    onError: () => {},
  });
  let next = 1;
  const request = async (body: Record<string, unknown>) => {
    const id = next++;
    transport.send(JSON.stringify({ id, body }));
    await vi.waitFor(() => expect(replies.has(id)).toBe(true));
    return replies.get(id);
  };
  return { request, close: () => transport.close() };
}

describe("merging models in the demo daemon", () => {
  it("follows the daemon's rules", () => {
    const none = new Map<string, string>();
    expect(planModelMerges(none, { a: "Row" }, new Set())).toEqual(new Map());
    expect(planModelMerges(none, { b: "a" }, new Set(["a", "b"]))).toEqual(
      new Map([
        ["a", "a"],
        ["b", "a"],
      ]),
    );
    const current = new Map([
      ["a", "Row"],
      ["b", "Row"],
    ]);
    expect(typeof planModelMerges(current, { c: "a", d: "a" }, new Set())).toBe("string");
    expect(typeof planModelMerges(current, { unknown: "Row" }, new Set())).toBe("string");
    expect(planModelMerges(current, { b: null }, new Set())).toEqual(new Map());
  });

  it("keeps ids and names to the daemon's 256 code points", () => {
    const none = new Map<string, string>();
    // 256 code points, some of them outside the basic plane, is allowed.
    const longest = `${"a".repeat(254)}😀😀`;
    expect(planModelMerges(none, { a: longest, b: longest }, new Set())).toEqual(
      new Map([
        ["a", longest],
        ["b", longest],
      ]),
    );
    const tooLong = `${longest}a`;
    expect(planModelMerges(none, { a: tooLong, b: tooLong }, new Set())).toBe(
      "a model id can be at most 256 characters",
    );
    expect(planModelMerges(none, { [tooLong]: "Row" }, new Set())).toBe(
      "a model id can be at most 256 characters",
    );
  });

  it("counts a model that ran under a row's name as a member", () => {
    const saved = new Map([
      ["a", "opus"],
      ["b", "opus"],
    ]);
    expect(effectiveModelMerges(saved, new Set(["opus"])).get("opus")).toBe("opus");
    expect(effectiveModelMerges(saved, new Set()).has("opus")).toBe(false);
  });

  it("refuses a change built from rows that changed, like the daemon", () => {
    const plan = (current: Map<string, string>, changes: Record<string, string | null>) => {
      const next = planModelMerges(current, changes, new Set(["X"]));
      if (typeof next === "string") throw new Error(next);
      return next;
    };
    // A merged a and b into X; B then added c. A's Undo saw X as [a, b].
    const now = new Map([
      ["a", "X"],
      ["b", "X"],
      ["c", "X"],
    ]);
    expect(checkSeenRows(now, ["a", "b"], { X: ["a", "b"] })).toMatch(/changed since it was shown/);
    // Built from what is there, the change goes through.
    expect(checkSeenRows(now, ["a", "b", "c"], { X: ["a", "b", "c"], Y: [] })).toBeNull();
    // A model seen on its own that is in a row now is refused, before any
    // rule: b is a row's name elsewhere, but the stale view comes first.
    const elsewhere = new Map([
      ["b", "b"],
      ["c", "b"],
    ]);
    expect(checkSeenRows(elsewhere, ["a", "b"], { X: [] })).toMatch(/changed since it was shown/);
    // An Undo whose plan would pull in a namesake that started running is
    // refused; one that only moves what it names goes through.
    const none = new Map<string, string>();
    const undo = { a: "X", b: "X" };
    expect(checkPlanMovesOnlyNamed(none, plan(none, undo), Object.keys(undo))).toMatch(
      /changed since it was shown/,
    );
    const named = { a: "X", b: "X", X: "X" };
    expect(checkPlanMovesOnlyNamed(none, plan(none, named), Object.keys(named))).toBeNull();
  });

  it("compares a seen row entry by entry, like the daemon", () => {
    const now = new Map([
      ["a", "X"],
      ["b\nc", "X"],
    ]);
    expect(checkSeenRows(now, [], { X: ["a\nb", "c"] })).toMatch(/changed since it was shown/);
    expect(checkSeenRows(now, [], { X: ["a", "b\nc"] })).toBeNull();
  });

  it("marks only models with turns as ran", async () => {
    const { request, close } = harness();
    await request({ type: "set_hidden_usage_models", changes: { "never-ran": true } });
    const answer = (await request({ type: "get_usage_prices" })) as { prices: UsagePrices };
    const flags = new Map(answer.prices.models.map((entry) => [entry.model, entry.ran === true]));
    expect(flags.get("never-ran")).toBe(false);
    expect([...flags.values()]).toContain(true);
    close();
  });

  it("trims ids exactly as the daemon does", () => {
    // U+FEFF is part of an id to the daemon; U+0085 is white space to it.
    expect(trimModelId("\uFEFFa")).toBe("\uFEFFa");
    expect(trimModelId("\u0085a\u3000")).toBe("a");
    expect(planModelMerges(new Map(), { "\uFEFFa": "R", a: "R" }, new Set())).toEqual(
      new Map([
        ["\uFEFFa", "R"],
        ["a", "R"],
      ]),
    );
  });

  it("lists a model named __proto__ in what a change did", async () => {
    const { request, close } = harness();
    const answer = (await request({
      type: "set_usage_model_merges",
      changes: { ["__proto__"]: "Row", other: "Row" },
    })) as { changed: Record<string, unknown> };
    expect(Object.hasOwn(answer.changed, "__proto__")).toBe(true);
    close();
  });

  it("names the models a hide actually hid", async () => {
    const { request, close } = harness();
    await request({ type: "set_hidden_usage_models", changes: { a: true } });
    const answer = (await request({
      type: "set_hidden_usage_models",
      changes: { a: true, b: true },
    })) as { changed?: string[] };
    expect(answer.changed).toEqual(["b"]);
    close();
  });

  it("undoes a hide only while that hide is the last word on its models", async () => {
    const { request, close } = harness();
    const hidden = async () =>
      ((await request({ type: "get_usage_prices" })) as { prices: UsagePrices }).prices.hidden;
    const first = (await request({
      type: "set_hidden_usage_models",
      changes: { a: true, b: true },
    })) as { mark?: string };
    expect(first.mark).toBeDefined();
    // Another device hides `a` again: the first hide's Undo is refused whole.
    const again = (await request({ type: "set_hidden_usage_models", changes: { a: true } })) as {
      mark?: string;
    };
    const refused = await request({
      type: "set_hidden_usage_models",
      changes: { a: false, b: false },
      hidden_by: first.mark,
    });
    // A refusal has no Ok answer.
    expect(refused).toBeUndefined();
    expect(await hidden()).toEqual(["a", "b"]);
    await request({
      type: "set_hidden_usage_models",
      changes: { a: false },
      hidden_by: again.mark,
    });
    expect(await hidden()).toEqual(["b"]);
    close();
  });

  it("hides a merged row only while it holds what was seen", async () => {
    const { request, close } = harness();
    const prices = (await request({ type: "get_usage_prices" })) as { prices: UsagePrices };
    const ran = prices.prices.models.filter((entry) => entry.ran).map((entry) => entry.model);
    const [first, second, third] = ran;
    if (!first || !second || !third) throw new Error("the demo has fewer than three models");
    await request({
      type: "set_usage_model_merges",
      changes: { [first]: "Row", [second]: "Row", [third]: "Row" },
    });
    const stale = await request({
      type: "set_hidden_usage_models",
      changes: { [first]: true, [second]: true },
      seen_rows: { Row: [first, second].sort() },
    });
    expect(stale).toBeUndefined();
    const fresh = (await request({
      type: "set_hidden_usage_models",
      changes: { [first]: true, [second]: true, [third]: true },
      seen_rows: { Row: [first, second, third].sort() },
    })) as { changed?: string[] };
    expect(fresh.changed).toHaveLength(3);
    close();
  });

  it("merges the report only when asked, and keeps the totals", async () => {
    const { request, close } = harness();
    const prices = (await request({ type: "get_usage_prices" })) as {
      prices: UsagePrices;
    };
    const models = prices.prices.models.map((entry) => entry.model);
    const [first, second] = models;
    if (!first || !second) throw new Error("the demo has fewer than two models");
    const saved = (await request({
      type: "set_usage_model_merges",
      changes: { [first]: "Merged", [second]: "Merged" },
    })) as {
      type: string;
      prices: UsagePrices;
      changed: Record<string, { before: string | null; after: string | null }>;
    };
    expect(saved.type).toBe("usage_model_merges");
    expect(saved.prices.merged).toEqual({ [first]: "Merged", [second]: "Merged" });
    expect(saved.changed).toEqual({
      [first]: { before: null, after: "Merged" },
      [second]: { before: null, after: "Merged" },
    });

    const query = {
      type: "get_usage",
      scope: "global",
      scope_id: null,
      range: { since: null, until: null },
      group_by: "model",
      bucket: "day",
      series_group_by: "model",
      include_children: false,
    };
    const plain = ((await request(query)) as { report: UsageReport }).report;
    const merged = (
      (await request({ ...query, merge_models: true })) as {
        report: UsageReport;
      }
    ).report;
    const keys = (report: UsageReport) => report.groups.map((group) => group.key);
    expect(keys(merged)).toContain("Merged");
    expect(keys(merged)).not.toContain(first);
    expect(keys(plain)).not.toContain("Merged");
    expect(merged.merged).toEqual({ [first]: "Merged", [second]: "Merged" });
    expect(plain.merged).toBeUndefined();
    expect(merged.totals.input_tokens).toBe(plain.totals.input_tokens);
    close();
  });
});
