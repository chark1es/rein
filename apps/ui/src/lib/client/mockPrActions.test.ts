import { describe, expect, it } from "vitest";

import type { ForgePrLifecycleAction, ForgePrSummary } from "@/gen";
import { MockPrActions } from "./mockPrActions";

const summary: ForgePrSummary = {
  repo: { forge: "github", base_url: "https://github.com", owner: "rein", repo: "api" },
  number: 1,
  title: "Fix",
  state: "open",
  author: "you",
  head_branch: "fix",
  base_branch: "main",
  head_sha: "a".repeat(40),
  updated_at: "2026-01-01T00:00:00Z",
  web_url: "https://github.com/rein/api/pull/1",
  checks: "passing",
  review: "approved",
  draft: false,
};

const LATER = "2026-01-02T00:00:00Z";

describe("the demo's pull request actions", () => {
  it("merges, then offers only the branch, once", () => {
    const demo = new MockPrActions();
    expect(demo.act(summary, { type: "merge", method: "squash" }, LATER)?.commit).toBeTruthy();
    expect(demo.apply(summary)).toMatchObject({ state: "merged", merged_at: LATER });
    expect(demo.lifecycle(summary).actions).toEqual(["delete_branch"]);
    demo.act(summary, { type: "delete_branch" }, LATER);
    expect(demo.lifecycle(summary).actions).toEqual([]);
  });

  it("walks a draft and a closed pull request back to open", () => {
    const demo = new MockPrActions();
    const steps: [ForgePrLifecycleAction, ForgePrSummary["state"]][] = [
      [{ type: "convert_to_draft" }, "draft"],
      [{ type: "mark_ready" }, "open"],
      [{ type: "close" }, "closed"],
      [{ type: "reopen" }, "open"],
    ];
    for (const [action, state] of steps) {
      expect(demo.act(summary, action, LATER)?.action).toBe(action.type);
      expect(demo.apply(summary).state).toBe(state);
    }
  });

  it("refuses what it does not offer", () => {
    const demo = new MockPrActions();
    const failing = { ...summary, checks: "failing" as const };
    expect(demo.act(failing, { type: "merge", method: "squash" }, LATER)).toBeNull();
    expect(demo.apply(failing)).toBe(failing);
    expect(demo.act(failing, { type: "enable_auto_merge", method: "squash" }, LATER)).toBeTruthy();
    expect(demo.lifecycle(failing).actions).toContain("disable_auto_merge");
  });
});
