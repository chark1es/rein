import { describe, expect, it } from "vitest";

import { ensureNamespaces } from "@/lib/i18n";
import { describeGoal, goalCommandRow, parseGoalCommand, sendAsGoal } from "./goals";

await ensureNamespaces(["composer"]);

describe("parseGoalCommand (ADR-144)", () => {
  it("reads /goal like T3 Code", () => {
    expect(parseGoalCommand("/goal")).toEqual({ kind: "show" });
    expect(parseGoalCommand("  /goal edit ")).toEqual({ kind: "show" });
    expect(parseGoalCommand("/goal Clear")).toEqual({ kind: "clear" });
    expect(parseGoalCommand("/goal pause")).toEqual({ kind: "pause" });
    expect(parseGoalCommand("/goal resume")).toEqual({ kind: "resume" });
    expect(parseGoalCommand("/goal all tests\npass")).toEqual({
      kind: "set",
      objective: "all tests\npass",
    });
    expect(parseGoalCommand("/goals")).toBeNull();
    expect(parseGoalCommand("hi /goal x")).toBeNull();
  });

  it("names the menu row and describes a goal in the person's language", () => {
    expect(goalCommandRow()).toMatchObject({ invocation: "/goal", kind: "command" });
    expect(describeGoal(null)).toBe("This thread has no goal");
    expect(
      describeGoal({
        objective: "ship",
        status: "paused",
        driver: "rein",
        halt: "usage_limit",
        turns: 2,
        set_at: "2026-12-14T10:00:00.000Z",
        updated_at: "2026-12-14T10:00:00.000Z",
      }),
    ).toBe("Goal paused: ship Usage limit reached");
  });

  it("leaves other text and computers without goals to the ordinary send", async () => {
    const thread = { thread_id: "thr_1" } as Parameters<typeof sendAsGoal>[0];
    expect(await sendAsGoal(thread, "hello", async () => ({ driver: "rein", pause: true }))).toBe(
      "none",
    );
    expect(await sendAsGoal(thread, "/goal ship", async () => null)).toBe("none");
    expect(
      await sendAsGoal(thread, "/goal ship", async () => {
        throw new Error("offline");
      }),
    ).toBe("none");
  });
});
