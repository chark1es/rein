import { describe, expect, it } from "vitest";

import type { ThreadSummary } from "@/gen";
import { partitionThreads } from "@/lib/inbox";
import type { StreamTurn, TurnItem } from "@/lib/store/projection";
import {
  isSideChat,
  lastReplyText,
  latestFinishedTurn,
  parseSideChatCommand,
  shownSideChat,
  sideChatsOf,
  sideChatTurns,
} from "./sideChats";

function summary(overrides: Partial<ThreadSummary> = {}): ThreadSummary {
  return {
    thread_id: "parent",
    parent_thread_id: null,
    host: "host_a",
    harness: "claude_code",
    title: "Fix the flaky deploy check",
    workspace_path: "/work/rein",
    model: "opus",
    runtime_mode: "approval_required",
    reasoning_efforts: [],
    reasoning_efforts_reported: false,
    models: [],
    fast: false,
    tab: "done",
    section: "active",
    working: false,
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
    steer: false,
    ...overrides,
  } as ThreadSummary;
}

function say(itemId: string, text: string, role: "user" | "assistant" = "assistant"): TurnItem {
  return { kind: "message", itemId, role, text, attachments: [], streaming: false };
}

function turn(id: string, items: TurnItem[], extra: Partial<StreamTurn> = {}): StreamTurn {
  return {
    id,
    startedAt: "2026-01-01T10:00:00.000Z",
    status: "completed",
    items,
    usage: null,
    changes: null,
    ...extra,
  } as StreamTurn;
}

describe("the /btw and /side commands", () => {
  it("take the rest of the message as the question", () => {
    expect(parseSideChatCommand("/btw why is CI red?")).toBe("why is CI red?");
    expect(parseSideChatCommand("  /side what does this flag do\nand why")).toBe(
      "what does this flag do\nand why",
    );
    expect(parseSideChatCommand("/BTW Loud")).toBe("Loud");
    expect(parseSideChatCommand("/btw\n    if (a) {\n    }\n")).toBe("    if (a) {\n    }");
  });

  it("open the ask form when the question is missing", () => {
    expect(parseSideChatCommand("/btw")).toBe("");
    expect(parseSideChatCommand("/side   ")).toBe("");
  });

  it("leave every other message alone", () => {
    expect(parseSideChatCommand("btw, also fix the docs")).toBeNull();
    expect(parseSideChatCommand("/btwx no")).toBeNull();
    expect(parseSideChatCommand("/review the diff")).toBeNull();
  });
});

describe("side chats are nested under their thread", () => {
  const parent = summary();
  const older = summary({
    thread_id: "side_1",
    side_chat_of: "parent",
    created_at: "2026-01-01T10:05:00.000Z",
  });
  const newer = summary({
    thread_id: "side_2",
    side_chat_of: "parent",
    created_at: "2026-01-01T10:09:00.000Z",
  });
  const other = summary({ thread_id: "other_side", side_chat_of: "someone_else" });

  it("lists a thread's side chats newest first", () => {
    const threads = { parent, side_1: older, side_2: newer, other_side: other };
    expect(sideChatsOf(threads, "parent").map((thread) => thread.thread_id)).toEqual([
      "side_2",
      "side_1",
    ]);
  });

  it("shows the one waiting for the person until they pick, else the newest", () => {
    const waiting = { ...older, agent_state: "awaiting_approval" as const };
    expect(shownSideChat({ parent, side_1: waiting, side_2: newer }, "parent", undefined)).toBe(
      waiting,
    );
    expect(shownSideChat({ parent, side_1: older, side_2: newer }, "parent", undefined)).toBe(
      newer,
    );
    expect(shownSideChat({ parent, side_1: waiting, side_2: newer }, "parent", "side_2")).toBe(
      newer,
    );
    expect(shownSideChat({ parent, side_1: waiting }, "parent", null)).toBeNull();
    expect(shownSideChat({ parent }, "parent", "gone")).toBeNull();
  });

  it("never shows a side chat as a sidebar row", () => {
    const parts = partitionThreads([parent, older, newer], {
      now: Date.parse("2026-01-01T12:00:00.000Z"),
      workingSection: true,
    });
    const rows = [...parts.pinned, ...parts.active, ...parts.working, ...parts.settled];
    expect(rows.map((thread) => thread.thread_id)).toEqual(["parent"]);
    expect(isSideChat(older)).toBe(true);
    expect(isSideChat(parent)).toBe(false);
  });
});

describe("where a side chat starts and what it shows", () => {
  it("starts from the newest finished turn while a later one still runs", () => {
    const turns = [
      turn("cue:a", [say("u1", "first", "user")], { forkTurnId: "t1" }),
      turn("t1", [say("a1", "done")]),
      turn("cue:b", [say("u2", "second", "user")], { forkTurnId: "t2" }),
      turn("t2", [say("a2", "working…")], { status: "running" }),
    ];
    expect(latestFinishedTurn(turns)).toBe("t1");
  });

  it("starts from the turn before a move or provider-switch divider", () => {
    const turns = [
      turn("cue:a", [say("u1", "first", "user")], { forkTurnId: "t1" }),
      turn("t1", [say("a1", "done")]),
      turn(
        "moved:/work/api:2026-01-01T10:01:00.000Z",
        [{ kind: "thread_moved", itemId: "m", from: "/work/rein", to: "/work/api" }],
        { divider: true },
      ),
    ];
    expect(latestFinishedTurn(turns)).toBe("t1");
    const switched = [
      ...turns,
      turn(
        "switch:claude_code:codex:2026-01-01T10:02:00.000Z",
        [{ kind: "harness_switch", itemId: "s", from: "claude_code", to: "codex" }],
        { divider: true },
      ),
    ];
    expect(latestFinishedTurn(switched)).toBe("t1");
  });

  it("has no start before any turn finished", () => {
    const turns = [
      turn("cue:a", [say("u1", "first", "user")], { forkTurnId: "t1" }),
      turn("t1", [], { status: "running" }),
    ];
    expect(latestFinishedTurn(turns)).toBeNull();
  });

  it("shows only its own turns, not the history it copied", () => {
    const turns = [
      turn("cue:a", [say("u1", "first", "user")], { forkTurnId: "t1" }),
      turn("t1", [say("a1", "copied reply")]),
      turn("cue:q", [say("q1", "why is CI red?", "user")], { forkTurnId: "t9" }),
      turn("t9", [say("a9", "The lint step fails.")]),
    ];
    expect(sideChatTurns(turns, "t1").map((row) => row.id)).toEqual(["cue:q", "t9"]);
    expect(sideChatTurns(turns, null)).toHaveLength(4);
  });

  it("brings back the turn's final reply", () => {
    expect(
      lastReplyText(turn("t9", [say("a1", "Looking."), say("a2", "The lint step fails.")])),
    ).toBe("The lint step fails.");
    expect(lastReplyText(turn("t9", [say("u", "hi", "user")]))).toBeNull();
  });
});
