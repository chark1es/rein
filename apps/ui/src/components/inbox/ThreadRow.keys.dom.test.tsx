// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";

import type { ThreadSummary } from "@/gen";
import { installPopupStubs } from "@/test/popups";
import { ThreadRow } from "./ThreadRow";

const thread = {
  thread_id: "thread_1",
  title: "Fix the parser",
  host: "host_1",
  harness: "claude_code",
  agent_state: "done",
  tab: "done",
  pinned: false,
  snoozed_until: null,
  last_activity: "2026-01-01T00:00:00Z",
  needs_attention: false,
  pending_guest_requests: 0,
  unread: false,
  queued_count: 0,
  usage: {
    input_tokens: 0,
    output_tokens: 0,
    cached_input_tokens: 0,
    cost_micros: 0,
    duration_ms: 0,
    generation_ms: 0,
    tps: 0,
  },
} as unknown as ThreadSummary;

function renderRow(onOpen: () => void) {
  render(
    <ThreadRow
      thread={thread}
      host={undefined}
      selected={false}
      now={Date.parse("2026-01-01T00:01:00Z")}
      onOpen={onOpen}
    />,
  );
  return screen.getByRole("option");
}

/** Window keydowns in the bubble phase, where the app's shortcuts run. */
const seen: KeyboardEvent[] = [];
const watch = (event: KeyboardEvent) => seen.push(event);

beforeAll(installPopupStubs);
beforeEach(() => window.addEventListener("keydown", watch));
afterEach(() => {
  window.removeEventListener("keydown", watch);
  seen.length = 0;
  cleanup();
});

describe("ThreadRow keys", () => {
  it("opens a focused row on Enter", () => {
    const onOpen = vi.fn();
    const row = renderRow(onOpen);
    fireEvent.keyDown(row, { key: "Enter" });
    expect(onOpen).toHaveBeenCalledTimes(1);
  });

  // Cmd/Ctrl+Enter is also `approval.approve`, which would answer the open
  // thread's approval, not the row's. On a focused row it opens the row and
  // goes no further (ADR-110).
  it.each([
    ["Cmd", { metaKey: true }],
    ["Ctrl", { ctrlKey: true }],
  ])("opens a focused row on %s+Enter, and the app's shortcuts never see it", (_, mods) => {
    const onOpen = vi.fn();
    const row = renderRow(onOpen);
    fireEvent.keyDown(row, { key: "Enter", ...mods });
    expect(onOpen).toHaveBeenCalledTimes(1);
    expect(seen).toHaveLength(0);
  });

  it("leaves other chords to the app", () => {
    const row = renderRow(vi.fn());
    fireEvent.keyDown(row, { key: "k", metaKey: true });
    expect(seen).toHaveLength(1);
  });
});
