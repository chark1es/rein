import { afterEach, describe, expect, it } from "vitest";
import type { HarnessKind, RuntimeMode, ThreadSummary } from "@/gen";
import { scopedThreadId } from "./machines";
import type { ThreadLog } from "./projection";
import { heldTurnMode, noteTurnMode, resetTurnModesForTests, watchTurnModes } from "./turnModes";

const summary = (
  harness: HarnessKind,
  runtime_mode: RuntimeMode,
  active_turn_id: string | null = "turn_1",
) => ({ thread_id: "t", harness, runtime_mode, active_turn_id }) as unknown as ThreadSummary;
/** The agent has done something in the turn, so its session runs. */
const working = {
  turns: [{ id: "turn_1", items: [{ kind: "tool" }] }],
} as unknown as ThreadLog;

/** Nothing of the turn yet but the person's own message. */
const starting = {
  turns: [{ id: "turn_1", items: [{ kind: "message", role: "user" }] }],
} as unknown as ThreadLog;

afterEach(resetTurnModesForTests);

/** What the turn may still have after the thread's mode went through `modes`. */
function heldAfter(
  harness: HarnessKind,
  modes: RuntimeMode[],
  log: ThreadLog | undefined = working,
) {
  resetTurnModesForTests();
  for (const mode of modes) noteTurnMode("t", summary(harness, mode), log);
  return heldTurnMode("t");
}

describe("the mode a running turn may still have", () => {
  it("is the loosest Codex may have been sent its prompt in", () => {
    expect(heldAfter("codex", ["full_access", "approval_required"])).toBe("full_access");
    expect(heldAfter("codex", ["full_access", "approval_required", "full_access"])).toBeNull();
    // The turn is announced before its prompt goes out. Full access picked in
    // between is that turn's own, so approval is not promised for it, not even
    // when the mode is taken back.
    expect(heldAfter("codex", ["approval_required", "full_access"], starting)).toBeNull();
    expect(heldAfter("codex", ["approval_required", "full_access"])).toBeNull();
    expect(heldAfter("codex", ["approval_required", "full_access", "approval_required"])).toBe(
      "full_access",
    );
    // Until that turn is over: the next one begins in the thread's own.
    heldAfter("codex", ["full_access", "approval_required"]);
    noteTurnMode("t", summary("codex", "approval_required", "turn_2"));
    expect(heldTurnMode("t")).toBeNull();
  });

  it("is the thread's own at once for Claude Code, but for Plan and a session still starting", () => {
    expect(heldAfter("claude_code", ["full_access", "approval_required"])).toBeNull();
    expect(heldAfter("claude_code", ["full_access", "plan"])).toBe("full_access");
    expect(heldAfter("claude_code", ["full_access", "approval_required"], starting)).toBe(
      "full_access",
    );
  });

  it.each<HarnessKind>(["opencode", "acp", "antigravity"])(
    "is the looser one for %s, of which nobody knows when it takes a mode up",
    (harness) => {
      expect(heldAfter(harness, ["full_access", "approval_required"])).toBe("full_access");
      // Never a protection that may be gone already.
      expect(heldAfter(harness, ["approval_required", "full_access"])).toBeNull();
      expect(heldAfter(harness, ["approval_required", "full_access", "approval_required"])).toBe(
        "full_access",
      );
    },
  );

  it("is noticed on every computer, also of a thread that is not open", () => {
    const listeners = new Set<() => void>();
    let state = {
      focus: "machine:a" as string | null,
      threads: { t: summary("codex", "full_access") } as Record<string, ThreadSummary>,
      logs: {},
      elsewhere: {
        "machine:b": { threads: { u: summary("codex", "full_access") }, logs: {} },
      } as Record<string, { threads: Record<string, ThreadSummary>; logs: object }>,
    };
    const stop = watchTurnModes({
      getState: () => state as never,
      subscribe: (listener) => {
        listeners.add(listener);
        return () => listeners.delete(listener);
      },
    });
    state = {
      ...state,
      threads: { t: summary("codex", "approval_required") },
      elsewhere: {
        "machine:b": { threads: { u: summary("codex", "approval_required") }, logs: {} },
      },
    };
    for (const listener of listeners) listener();
    const held = ["machine:a", "machine:b"].map((key, index) =>
      heldTurnMode(scopedThreadId(key, index === 0 ? "t" : "u")),
    );
    expect(held).toEqual(["full_access", "full_access"]);
    stop();
  });
});
