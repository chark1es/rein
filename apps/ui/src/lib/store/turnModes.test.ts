import { afterEach, describe, expect, it } from "vitest";
import type { HarnessKind, RuntimeMode, ThreadSummary } from "@/gen";
import { scopedThreadId } from "./machines";
import type { ThreadLog } from "./projection";
import {
  heldTurnMode,
  loosestBeyond,
  noteTurnEdge,
  noteTurnGap,
  noteTurnMode,
  resetTurnModesForTests,
  turnModeUnknown,
  watchTurnModes,
} from "./turnModes";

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

  describe("where the daemon says it", () => {
    const says = (
      runtime_mode: RuntimeMode,
      turn_runtime_mode: RuntimeMode | undefined,
      turn: string | null = "turn_1",
    ) =>
      ({
        ...summary("codex", runtime_mode, turn),
        ...(turn_runtime_mode ? { turn_runtime_mode } : {}),
      }) as ThreadSummary;

    it("is the daemon's word, also for an app that never saw the change", () => {
      noteTurnMode("t", says("approval_required", "full_access"), working);
      expect(heldTurnMode("t")).toBe("full_access");
      // A stricter turn under a looser choice, which no guess would claim.
      noteTurnMode("t", says("full_access", "approval_required"), working);
      expect(heldTurnMode("t")).toBe("approval_required");
      // Taken up: the thread's choice alone did not change.
      noteTurnMode("t", says("full_access", "full_access"), working);
      expect(heldTurnMode("t")).toBeNull();
    });

    it("goes with its turn, and is not the next one's", () => {
      noteTurnMode("t", says("approval_required", "full_access"), working);
      noteTurnMode("t", says("approval_required", "approval_required", "turn_2"));
      expect(heldTurnMode("t")).toBeNull();
      noteTurnMode("t", says("approval_required", "full_access", "turn_3"));
      noteTurnMode("t", says("approval_required", undefined, null));
      expect(heldTurnMode("t")).toBeNull();
    });

    it("needs no guess after a gap, unless a daemon that says none answers", () => {
      noteTurnMode("t", says("approval_required", "approval_required"), working);
      noteTurnGap(null, { t: working });
      expect(turnModeUnknown("t")).toBe(false);
      noteTurnMode("t", says("approval_required", undefined), working);
      expect(turnModeUnknown("t")).toBe(true);
    });

    it("leaves the last one said when an older daemon takes over", () => {
      noteTurnMode("t", says("approval_required", "full_access"), working);
      noteTurnMode("t", says("approval_required", undefined), working);
      expect(heldTurnMode("t")).toBe("full_access");
    });
  });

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

  it("stays held when the computer in front gets its name", () => {
    const listeners = new Set<() => void>();
    let state = {
      focus: null as string | null,
      threads: {} as Record<string, ThreadSummary>,
      logs: {},
      elsewhere: {},
    };
    const stop = watchTurnModes({
      getState: () => state as never,
      subscribe: (listener) => {
        listeners.add(listener);
        return () => listeners.delete(listener);
      },
    });
    const become = (next: Partial<typeof state>) => {
      state = { ...state, ...next };
      for (const listener of listeners) listener();
    };
    become({ threads: { t: summary("codex", "full_access") } });
    become({ threads: { t: summary("codex", "approval_required") } });
    expect(heldTurnMode("t")).toBe("full_access");
    // Its list may be read again with it.
    become({ focus: "machine:a", threads: { t: summary("codex", "approval_required") } });
    expect(heldTurnMode(scopedThreadId("machine:a", "t"))).toBe("full_access");
    // Not for another computer's thread that has the same id.
    become({ focus: null });
    become({ threads: { t: summary("codex", "full_access") } });
    become({ focus: "machine:b", threads: { t: summary("codex", "approval_required", "turn_9") } });
    expect(heldTurnMode(scopedThreadId("machine:b", "t"))).toBeNull();
    stop();
  });

  it("is unknown after a gap in the turn, until the turn ends", () => {
    noteTurnMode("t", summary("codex", "approval_required"), working);
    expect(turnModeUnknown("t")).toBe(false);
    noteTurnGap(null, { t: working });
    // The snapshot says the same as before, whatever happened in between.
    noteTurnMode("t", summary("codex", "approval_required"), working);
    expect(turnModeUnknown("t")).toBe(true);
    noteTurnMode("t", summary("codex", "approval_required", "turn_2"), working);
    expect(turnModeUnknown("t")).toBe(false);
    expect(loosestBeyond("approval_required", ["plan", "full_access"])).toBe("full_access");
    expect(loosestBeyond("full_access", ["plan", "full_access"])).toBeNull();
  });

  it("is known after a gap where the harness takes the last mode up at once", () => {
    noteTurnMode("t", summary("claude_code", "approval_required"), working);
    noteTurnGap(null, { t: working });
    expect(turnModeUnknown("t")).toBe(false);
    // Not while the session may still have been starting, nor on another computer's word.
    noteTurnGap(null, { t: starting });
    expect(turnModeUnknown("t")).toBe(true);
    resetTurnModesForTests();
    noteTurnMode("t", summary("codex", "plan"), working);
    noteTurnGap("machine:b", {});
    expect(turnModeUnknown("t")).toBe(false);
  });

  it("begins anew with a turn that an older daemon does not name", () => {
    const unnamed = (mode: RuntimeMode) =>
      ({
        ...summary("codex", mode),
        active_turn_id: undefined,
        agent_state: "thinking",
      }) as unknown as ThreadSummary;
    noteTurnMode("t", unnamed("full_access"));
    noteTurnMode("t", unnamed("approval_required"));
    expect(heldTurnMode("t")).toBe("full_access");
    // The queued one starts at once: the summaries alone look like one long turn.
    noteTurnEdge("t");
    noteTurnMode("t", unnamed("approval_required"));
    expect(heldTurnMode("t")).toBeNull();
    // With names the summary tells turns apart, and a late event of one ends nothing.
    noteTurnMode("t", summary("codex", "full_access"));
    noteTurnMode("t", summary("codex", "approval_required"));
    noteTurnEdge("t");
    expect(heldTurnMode("t")).toBe("full_access");
  });
});
