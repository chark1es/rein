import { describe, expect, it, vi } from "vitest";

import type { UsagePrices, UsageReport } from "@/gen";

import { createMockTransport, effectiveModelMerges, planModelMerges } from "./mock";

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
