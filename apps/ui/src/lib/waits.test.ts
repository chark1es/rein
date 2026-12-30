import { describe, expect, it } from "vitest";

import type { ThreadSummary, ThreadWait } from "@/gen";
import { glyphForThread } from "./agentGlyph";
import {
  canStopWaiting,
  clipLabel,
  isWaiting,
  threadWaits,
  WAIT_LABEL_MAX,
  waitsDetail,
  waitsPhrase,
} from "./waits";

function summary(overrides: Partial<ThreadSummary>): ThreadSummary {
  return {
    thread_id: "th_one",
    parent_thread_id: null,
    host: "host_ui",
    harness: "claude_code",
    title: "A thread",
    workspace_path: "~/code",
    model: "claude-test",
    runtime_mode: "approval_required",
    reasoning_efforts: [],
    reasoning_efforts_reported: false,
    models: [],
    fast: false,
    tab: "working",
    placed_by_user: false,
    pinned: false,
    snoozed_until: null,
    section: "working",
    working: true,
    last_activity: "2026-01-01T00:00:00.000Z",
    agent_state: "done",
    usage: {
      input_tokens: 0,
      output_tokens: 0,
      cached_input_tokens: 0,
      cost_micros: 0,
      duration_ms: 0,
      generation_ms: 0,
      tps: 0,
    },
    ttft_ms: null,
    context_window: null,
    context_fill_percent: null,
    needs_attention: false,
    pending_guest_requests: 0,
    unread: true,
    resume_at: null,
    limit: null,
    rewind: "handoff",
    file_rewind: false,
    queued_count: 0,
    queue_revision: 0,
    steer: false,
    ...overrides,
  };
}

const pr: ThreadWait = { kind: "pull_request", repository: "o/r", number: 42 };

describe("isWaiting", () => {
  it("is a finished turn the daemon still holds for a wait", () => {
    expect(isWaiting(summary({ waits: [pr] }))).toBe(true);
  });

  it("is not a running turn, a released thread, a settled one or an older daemon's", () => {
    expect(isWaiting(summary({ waits: [pr], active_turn_id: "turn_1" }))).toBe(false);
    expect(isWaiting(summary({ waits: [pr], working: false }))).toBe(false);
    expect(isWaiting(summary({ waits: [pr], settled_override: "settled" }))).toBe(false);
    expect(isWaiting(summary({}))).toBe(false);
    expect(threadWaits(summary({}))).toEqual([]);
  });
});

describe("waitsPhrase", () => {
  it("names the first wait and counts the rest", () => {
    expect(waitsPhrase([pr])).toBe("#42");
    expect(waitsPhrase([pr, { kind: "subagents", count: 2 }])).toBe("#42 +1");
    expect(waitsDetail([pr, { kind: "subagents", count: 2 }])).toBe("#42, 2 subagents");
  });

  it("prefers a task's label and falls back to its kind", () => {
    expect(
      waitsPhrase([
        { kind: "task", task_id: "b1", task: "command", label: "npm test", until: null },
      ]),
    ).toBe("npm test");
    expect(
      waitsPhrase([{ kind: "task", task_id: "a1", task: "agent", label: null, until: null }]),
    ).toBe("background agent");
  });

  it("says when a wake-up fires", () => {
    const now = Date.parse("2026-12-05T10:00:00");
    const at = new Date("2026-12-05T14:05:00").toISOString();
    expect(waitsPhrase([{ kind: "wakeup", at, scheduled_task_id: null }], now)).toMatch(
      /^wakes 14:05$/,
    );
  });
});

describe("glyphForThread while waiting", () => {
  it("is the quiet waiting glyph, never the done check or the unread dot", () => {
    const glyph = glyphForThread(summary({ waits: [pr] }), true);
    expect(glyph.kind).toBe("waiting");
    expect(glyph.label).toBe("Waiting");
  });

  it("is done again once nothing is pending", () => {
    const glyph = glyphForThread(summary({ waits: [], working: false, unread: false }), true);
    expect(glyph.kind).toBe("check");
  });
});

describe("long wait labels", () => {
  it("are cut with an ellipsis so the row keeps its shape", () => {
    const long = "npm run test:e2e -- --project=chromium --shard=3/8 --reporter=line";
    const phrase = waitsPhrase([
      { kind: "task", task_id: "b1", task: "command", label: long, until: null },
    ]);
    expect(Array.from(phrase).length).toBeLessThanOrEqual(WAIT_LABEL_MAX);
    expect(phrase.endsWith("\u2026")).toBe(true);
    expect(clipLabel("short")).toBe("short");
  });
});

describe("canStopWaiting", () => {
  it("is a wait Stop can end: a watch, a task, the harness's own wake-up", () => {
    expect(canStopWaiting(summary({ waits: [pr] }))).toBe(true);
    expect(
      canStopWaiting(
        summary({
          waits: [{ kind: "wakeup", at: "2026-12-05T14:05:00Z", scheduled_task_id: null }],
        }),
      ),
    ).toBe(true);
  });

  it("is not a scheduled wake-up or subagents, which Stop leaves alone", () => {
    expect(
      canStopWaiting(
        summary({
          waits: [
            { kind: "wakeup", at: "2026-12-05T14:05:00Z", scheduled_task_id: "task_1" },
            { kind: "subagents", count: 1 },
          ],
        }),
      ),
    ).toBe(false);
    expect(canStopWaiting(summary({ waits: [pr], active_turn_id: "turn_1" }))).toBe(false);
  });
});

describe("a waiting thread on a host that went away", () => {
  it("shows the host is unreachable, not Waiting", () => {
    expect(glyphForThread(summary({ waits: [pr] }), false).kind).toBe("offline");
  });
});
