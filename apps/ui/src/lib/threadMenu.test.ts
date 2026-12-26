import { describe, expect, it } from "vitest";

import type { ThreadSummary } from "@/gen";
import { threadMenuModel } from "./threadMenu";

const NOW = Date.parse("2026-01-01T12:00:00.000Z");

function thread(overrides: Partial<ThreadSummary> = {}): ThreadSummary {
  return {
    thread_id: "t1",
    parent_thread_id: null,
    host: "host_a",
    harness: "claude_code",
    title: "Refactor the daemon",
    workspace_path: "/work/rein",
    model: "opus",
    runtime_mode: "approval_required",
    reasoning_efforts: [],
    reasoning_efforts_reported: false,
    models: [],
    fast: false,
    tab: "done",
    placed_by_user: false,
    pinned: false,
    snoozed_until: null,
    last_activity: "2026-01-01T10:00:00.000Z",
    agent_state: "idle",
    usage: {
      input_tokens: 0,
      output_tokens: 0,
      cached_input_tokens: 0,
      cost_micros: 0,
      duration_ms: 0,
      generation_ms: 0,
      tps: 0,
    },
    needs_attention: false,
    pending_guest_requests: 0,
    unread: false,
    resume_at: null,
    rewind: "handoff",
    file_rewind: false,
    limit: null,
    ttft_ms: null,
    context_window: null,
    context_fill_percent: null,
    queued_count: 0,
    queue_revision: 0,
    steer: true,
    section: "active",
    working: false,
    ...overrides,
  };
}

const model = (patch: Partial<ThreadSummary>, lifecycle = true) =>
  threadMenuModel(thread(patch), { now: NOW, lifecycle });

describe("threadMenuModel", () => {
  it("offers Pin, Settle, Snooze and Follow settings on an active thread", () => {
    expect(model({})).toEqual({
      pin: "pin",
      settle: "settle",
      archive: "archive",
      snooze: "snooze",
      snoozeDisabled: false,
      autoSettle: "follow",
      share: true,
      rowAction: "settle",
    });
  });

  it("offers Restore on an archived thread and never archives a child or side chat", () => {
    const archived = model({ archived_at: "2026-01-01T11:00:00.000Z" });
    expect(archived.archive).toBe("unarchive");
    expect(archived.snoozeDisabled).toBe(true);
    expect(model({ settled_override: "settled", section: "settled" }).archive).toBe("archive");
    expect(model({ parent_thread_id: "p" }).archive).toBeNull();
    expect(model({ side_chat_of: "p" }).archive).toBeNull();
  });

  it("offers Unpin on a pinned thread", () => {
    expect(model({ pinned: true, section: "pinned" }).pin).toBe("unpin");
  });

  it("offers Un-settle, hides sharing and un-settles on hover for a settled thread", () => {
    const settled = model({ settled_override: "settled", section: "settled" });
    expect(settled.settle).toBe("unsettle");
    expect(settled.share).toBe(false);
    expect(settled.rowAction).toBe("unsettle");
  });

  it("offers Wake instead of Snooze on a snoozed thread", () => {
    const snoozed = model({ snoozed_until: "2026-01-01T13:00:00.000Z", section: "snoozed" });
    expect(snoozed.snooze).toBe("wake");
    expect(snoozed.rowAction).toBe("wake");
    expect(snoozed.snoozeDisabled).toBe(false);
  });

  it("keeps Settle in a working thread's menu but drops the hover Settle the daemon would refuse", () => {
    const working = model({ working: true, section: "working", agent_state: "thinking" });
    expect(working.settle).toBe("settle");
    expect(working.rowAction).toBeNull();
    // Waiting on an approval or a question, or queued: refused too.
    expect(model({ agent_state: "awaiting_approval" }).rowAction).toBeNull();
    expect(model({ agent_state: "queued" }).rowAction).toBeNull();
    expect(
      model({ active_turn_id: "turn_1" as NonNullable<ThreadSummary["active_turn_id"]> }).rowAction,
    ).toBeNull();
  });

  it("offers the hover Settle on a usage-limit pause whose turn already ended", () => {
    const paused = model({
      agent_state: "rate_limited",
      resume_at: "2026-01-01T13:00:00.000Z",
    });
    expect(paused.rowAction).toBe("settle");
  });

  it("drops the hover Settle while a limit pause holds a parked prompt", () => {
    // The parked prompt keeps its turn active through the pause.
    const parked = model({
      agent_state: "rate_limited",
      resume_at: "2026-01-01T13:00:00.000Z",
      active_turn_id: "turn_1" as NonNullable<ThreadSummary["active_turn_id"]>,
    });
    expect(parked.settle).toBe("settle");
    expect(parked.rowAction).toBeNull();
  });

  it("drops the hover Settle while a typed message waits to be sent", () => {
    const queued = model({ queued_count: 1 });
    expect(queued.settle).toBe("settle");
    expect(queued.rowAction).toBeNull();
  });

  it("offers the hover Settle on an older daemon, which moves tabs and refuses none", () => {
    const {
      section: _section,
      working: _working,
      ...legacy
    } = thread({
      tab: "working",
      agent_state: "thinking",
    });
    expect(threadMenuModel(legacy, { now: NOW, lifecycle: false }).rowAction).toBe("settle");
  });

  it("disables Snooze while a guest message waits or a turn is queued", () => {
    expect(model({ pending_guest_requests: 1 }).snoozeDisabled).toBe(true);
    expect(model({ agent_state: "queued" }).snoozeDisabled).toBe(true);
  });

  it("disables Snooze while a message typed during a turn waits in the queue", () => {
    const queuedBehindTurn = {
      working: true,
      agent_state: "thinking" as const,
      queued_count: 1,
      last_turn_requested_at: "2026-01-01T11:58:00.000Z",
      last_user_message_at: "2026-01-01T11:59:30.000Z",
    };
    expect(model(queuedBehindTurn).snoozeDisabled).toBe(true);
    // The daemon's two-minute bound: an older waiting message no longer blocks it.
    expect(
      model({ ...queuedBehindTurn, last_user_message_at: "2026-01-01T11:57:59.000Z" }),
    ).toMatchObject({ snoozeDisabled: false });
  });

  it("checks Never when the thread opted out of auto-settle", () => {
    expect(model({ auto_settle_disabled_at: "2026-01-01T09:00:00.000Z" }).autoSettle).toBe("never");
  });

  it("hides auto-settle on an older daemon but keeps pin, settle and snooze", () => {
    // An older daemon sends no section, working or stored settlement.
    const { section: _section, working: _working, ...legacy } = thread({ tab: "settled" });
    const old = threadMenuModel(legacy, { now: NOW, lifecycle: false });
    expect(old.autoSettle).toBeNull();
    expect(old.settle).toBe("unsettle");
    expect(old.pin).toBe("pin");
    expect(old.snooze).toBe("snooze");
  });

  it("disables Snooze on the daemon's clock, not this device's", () => {
    // The thread's daemon runs 5 minutes behind this device: a message it
    // stamped 6 minutes ago by this device's clock arrived one minute ago on
    // its own, and it refuses a snooze until its turn starts.
    const sent = thread({ last_user_message_at: new Date(NOW - 6 * 60_000).toISOString() });
    expect(threadMenuModel(sent, { now: NOW, lifecycle: true }).snoozeDisabled).toBe(false);
    expect(
      threadMenuModel(sent, { now: NOW, lifecycle: true, daemonNow: NOW - 5 * 60_000 })
        .snoozeDisabled,
    ).toBe(true);
  });
});
