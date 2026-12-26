import { describe, expect, it } from "vitest";

import type { ForgePrLifecycle, ForgePrLifecycleAction } from "@/gen";
import { protoError, ReinRequestError } from "@/lib/client/errors";
import { asksFirst, defaultMethod, hasNoActions, PANEL_ACTIONS, prActionPlan } from "./plan";

function lifecycle(change: Partial<ForgePrLifecycle>): ForgePrLifecycle {
  return {
    repo: { forge: "github", base_url: "https://github.com", owner: "acme", repo: "widget" },
    number: 7,
    head_sha: "9f2c1d0e8a7b6c5d4e3f2a1b0c9d8e7f6a5b4c3d",
    actions: [],
    merge_methods: ["merge", "squash"],
    default_merge_method: "squash",
    merge_blocked: null,
    update_methods: [],
    auto_merge: null,
    merge_queue: null,
    held_workflows: [],
    ...change,
  };
}

const ids = (plan: ReturnType<typeof prActionPlan>) =>
  plan.menu.map((group) => group.map((item) => item.id));

describe("prActionPlan", () => {
  it("draws nothing for an account that can do nothing", () => {
    expect(prActionPlan(lifecycle({}))).toEqual({ primary: null, menu: [] });
  });

  it("puts the merge in the button and the rest in the menu, each once", () => {
    const plan = prActionPlan(
      lifecycle({ actions: ["merge", "enable_auto_merge", "convert_to_draft", "close"] }),
    );
    expect(plan.primary).toEqual({ kind: "merge", methods: ["merge", "squash"] });
    expect(ids(plan)).toEqual([["enable_auto_merge"], ["convert_to_draft"], ["close"]]);
  });

  it("offers one row per way to update the branch", () => {
    const plan = prActionPlan(
      lifecycle({
        actions: ["update_branch"],
        update_methods: ["merge", "rebase"],
        merge_blocked: "behind",
      }),
    );
    expect(plan.primary).toEqual({ kind: "blocked", reason: "behind" });
    expect(ids(plan)).toEqual([["update_branch_merge", "update_branch_rebase"]]);
  });

  it("leaves the queue from the menu", () => {
    const plan = prActionPlan(
      lifecycle({
        actions: ["leave_merge_queue", "close"],
        merge_methods: [],
        merge_queue: { queued: true, position: 2 },
      }),
    );
    expect(plan.primary).toBeNull();
    expect(ids(plan)).toEqual([["leave_merge_queue"], ["close"]]);
  });

  it("makes the way forward the button when a merge is not possible", () => {
    const primary = (change: Partial<ForgePrLifecycle>) =>
      prActionPlan(lifecycle(change)).primary?.kind;
    expect(primary({ actions: ["enable_auto_merge"], merge_blocked: "checks" })).toBe(
      "enable_auto_merge",
    );
    expect(primary({ actions: ["mark_ready"], merge_blocked: "draft" })).toBe("mark_ready");
    expect(primary({ actions: ["disable_auto_merge"], merge_blocked: "checks" })).toBe(
      "disable_auto_merge",
    );
  });

  it("leaves out what the side column does, and why its merge is blocked", () => {
    const plan = prActionPlan(
      lifecycle({ actions: ["merge", "enable_auto_merge", "convert_to_draft", "close"] }),
      PANEL_ACTIONS,
    );
    expect(plan.primary?.kind).toBe("enable_auto_merge");
    expect(ids(plan)).toEqual([["convert_to_draft"]]);
    expect(prActionPlan(lifecycle({ merge_blocked: "reviews" }), PANEL_ACTIONS)).toEqual({
      primary: null,
      menu: [],
    });
  });
});

describe("merge choices", () => {
  it("starts with the forge's default, else the first allowed method", () => {
    expect(defaultMethod(lifecycle({}))).toBe("squash");
    expect(defaultMethod(lifecycle({ default_merge_method: null }))).toBe("merge");
    expect(defaultMethod(lifecycle({ default_merge_method: null, merge_methods: [] }))).toBeNull();
  });

  it("asks before what publishes, deletes or rewrites, and not before the rest", () => {
    const asks: ForgePrLifecycleAction[] = [
      { type: "merge", method: "squash" },
      { type: "enable_auto_merge", method: null },
      { type: "join_merge_queue" },
      { type: "update_branch", method: "rebase" },
      { type: "delete_branch" },
      { type: "revert" },
      { type: "approve_workflows" },
    ];
    const goes: ForgePrLifecycleAction[] = [
      { type: "update_branch", method: "merge" },
      { type: "close" },
      { type: "reopen" },
      { type: "mark_ready" },
      { type: "convert_to_draft" },
      { type: "disable_auto_merge" },
      { type: "leave_merge_queue" },
    ];
    expect(asks.filter((action) => !asksFirst(action))).toEqual([]);
    expect(goes.filter(asksFirst)).toEqual([]);
  });
});

describe("hasNoActions", () => {
  it("is quiet for a forge or a daemon without actions, and only for those", () => {
    const failed = (code: Parameters<typeof protoError>[0]) =>
      new ReinRequestError(protoError(code, "no"));
    expect(hasNoActions(failed("unsupported"))).toBe(true);
    expect(hasNoActions(failed("not_implemented"))).toBe(true);
    expect(hasNoActions(failed("internal"))).toBe(false);
    expect(hasNoActions(new Error("socket closed"))).toBe(false);
  });
});
