import { describe, expect, it } from "vitest";

import type { SecretRequest, Usage } from "@/gen";

import { createThreadLog, foldEvent, type SecretRequestItem, type ThreadLog } from "./projection";

const USAGE: Usage = {
  input_tokens: 0,
  output_tokens: 0,
  cached_input_tokens: 0,
  cost_micros: 0,
  duration_ms: 0,
  generation_ms: 0,
  tps: 0,
};

function request(id: string): SecretRequest {
  return {
    request_id: id,
    label: "Deploy token",
    reason: "The deploy script needs it.",
    fields: [{ name: "value", label: "Deploy token", secret: true }],
    delivery: "file",
    created_at: "2026-12-14T10:00:00.000Z",
    expires_at: "2026-12-14T10:10:00.000Z",
  };
}

function cards(log: ThreadLog): SecretRequestItem[] {
  return log.turns.flatMap((turn) =>
    turn.items.filter((item): item is SecretRequestItem => item.kind === "secret_request"),
  );
}

function opened(id: string, log = createThreadLog()): ThreadLog {
  return foldEvent(log, {
    type: "secret_requested",
    thread_id: "t1",
    turn_id: "turn_1",
    request: request(id),
  });
}

describe("secret cards in the transcript (ADR-151)", () => {
  it("shows a card where its turn asked and records only how it ended", () => {
    let log = opened("sr_1");
    // A replayed event does not add a second card.
    log = opened("sr_1", log);
    expect(cards(log)).toEqual([
      {
        kind: "secret_request",
        itemId: "secret:sr_1",
        request: request("sr_1"),
        status: "pending",
      },
    ]);
    const before = log;
    log = foldEvent(log, {
      type: "secret_request_resolved",
      thread_id: "t1",
      request_id: "sr_1",
      status: "saved",
    });
    expect(cards(log).map((card) => card.status)).toEqual(["saved"]);
    // The earlier log is untouched: the store compares by reference.
    expect(cards(before).map((card) => card.status)).toEqual(["pending"]);
  });

  it("closes a waiting card when its turn ends", () => {
    let log = opened("sr_1");
    log = opened("sr_2", log);
    log = foldEvent(log, {
      type: "secret_request_resolved",
      thread_id: "t1",
      request_id: "sr_1",
      status: "declined",
    });
    log = foldEvent(log, {
      type: "turn_completed",
      thread_id: "t1",
      turn_id: "turn_1",
      usage: USAGE,
      status: "interrupted",
    });
    expect(cards(log).map((card) => [card.request.request_id, card.status])).toEqual([
      ["sr_1", "declined"],
      ["sr_2", "cancelled"],
    ]);
  });

  it("ignores an outcome for a card it never saw", () => {
    const log = opened("sr_1");
    const next = foldEvent(log, {
      type: "secret_request_resolved",
      thread_id: "t1",
      request_id: "sr_other",
      status: "timed_out",
    });
    expect(cards(next).map((card) => card.status)).toEqual(["pending"]);
  });

  it("keeps a subagent's card shown on its parent open when the parent's turn ends", () => {
    let log = foldEvent(createThreadLog(), {
      type: "secret_requested",
      thread_id: "t_parent",
      turn_id: "turn_1",
      request: { ...request("sr_child"), asked_in: "t_child" },
    });
    log = opened("sr_own", log);
    log = foldEvent(log, {
      type: "turn_completed",
      thread_id: "t_parent",
      turn_id: "turn_1",
      usage: USAGE,
      status: "completed",
    });
    expect(cards(log).map((card) => [card.request.request_id, card.status])).toEqual([
      ["sr_child", "pending"],
      ["sr_own", "cancelled"],
    ]);
    // It ends with its own resolution.
    log = foldEvent(log, {
      type: "secret_request_resolved",
      thread_id: "t_parent",
      request_id: "sr_child",
      status: "saved",
    });
    expect(cards(log).map((card) => card.status)).toEqual(["saved", "cancelled"]);
  });
});
