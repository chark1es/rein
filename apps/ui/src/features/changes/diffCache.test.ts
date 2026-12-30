import { beforeEach, describe, expect, it } from "vitest";

import type { FsDiff, TurnId } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { forgetTurnDiffs, recallTurnDiff, rememberTurnDiff, turnDiffKey } from "./diffCache";
import type { ChangesThread } from "./store";

await ensureNamespaces(["thread"]);

const diff = (after: string): FsDiff => ({
  path: "a.ts",
  against: { kind: "head" },
  label: "Turn",
  before: null,
  after,
  binary: false,
  too_large: false,
  note: null,
});

beforeEach(forgetTurnDiffs);

describe("the diffs shown lately", () => {
  it("tells computers, turns and versions of a file apart", () => {
    const thread = { thread_id: "t", host: "h", workspace_path: "/w" } as ChangesThread;
    const file = { path: "a.ts", before_etag: "1", after_etag: "2" };
    const key = turnDiffKey("A", thread, "turn_1" as TurnId, file);
    rememberTurnDiff(key, diff("x"), false);
    expect(recallTurnDiff(key)?.diff.after).toBe("x");
    for (const other of [
      turnDiffKey("B", thread, "turn_1" as TurnId, file),
      turnDiffKey("A", thread, "turn_2" as TurnId, file),
      turnDiffKey("A", thread, "turn_1" as TurnId, { ...file, after_etag: "3" }),
    ]) {
      expect(recallTurnDiff(other)).toBeNull();
    }
  });

  it("forgets the one used longest ago when there are too many", () => {
    for (let index = 0; index < 60; index += 1) rememberTurnDiff(`k${index}`, diff("x"), false);
    recallTurnDiff("k0");
    rememberTurnDiff("k60", diff("x"), false);
    expect(recallTurnDiff("k0")).not.toBeNull();
    expect(recallTurnDiff("k1")).toBeNull();
  });

  it("holds a bounded amount of text, and no single huge file", () => {
    rememberTurnDiff("huge", diff("x".repeat(1_000_001)), false);
    expect(recallTurnDiff("huge")).toBeNull();
    for (let index = 0; index < 6; index += 1) {
      rememberTurnDiff(`k${index}`, diff("x".repeat(900_000)), false);
    }
    expect(recallTurnDiff("k0")).toBeNull();
    expect(recallTurnDiff("k5")).not.toBeNull();
  });

  it("keeps a diff read with nothing changing over one read while an agent worked", () => {
    rememberTurnDiff("k", diff("mid-turn"), true);
    expect(recallTurnDiff("k")).toMatchObject({ passing: true });
    rememberTurnDiff("k", diff("ended"), false);
    rememberTurnDiff("k", diff("mid-turn"), true);
    expect(recallTurnDiff("k")).toMatchObject({ passing: false, diff: { after: "ended" } });
  });
});
