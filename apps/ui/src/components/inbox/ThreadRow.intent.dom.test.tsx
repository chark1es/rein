// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";

import type { ThreadSummary } from "@/gen";
import { installPopupStubs } from "@/test/popups";
import { HOVER_INTENT_MS, PRESS_INTENT_MS, ThreadRow } from "./ThreadRow";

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

function renderRow(onIntent: () => void) {
  render(
    <ThreadRow
      thread={thread}
      host={undefined}
      selected={false}
      now={Date.parse("2026-01-01T00:01:00Z")}
      onOpen={() => undefined}
      onIntent={onIntent}
    />,
  );
  return screen.getByRole("option");
}

beforeAll(installPopupStubs);
afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

describe("ThreadRow intent", () => {
  it("says so on a touch press held a moment, before the tap opens it", () => {
    vi.useFakeTimers();
    const onIntent = vi.fn();
    const row = renderRow(onIntent);
    fireEvent.pointerDown(row, { pointerType: "touch", button: 0 });
    act(() => vi.advanceTimersByTime(PRESS_INTENT_MS));
    expect(onIntent).toHaveBeenCalledTimes(1);
  });

  it("reads nothing when a scroll takes the touch over", () => {
    vi.useFakeTimers();
    const onIntent = vi.fn();
    const row = renderRow(onIntent);
    fireEvent.pointerDown(row, { pointerType: "touch", button: 0 });
    fireEvent.pointerCancel(row, { pointerType: "touch" });
    act(() => vi.advanceTimersByTime(PRESS_INTENT_MS * 4));
    expect(onIntent).not.toHaveBeenCalled();
  });

  it("takes neither a mouse press (a drag may start there) nor another button for an open", () => {
    vi.useFakeTimers();
    const onIntent = vi.fn();
    const row = renderRow(onIntent);
    fireEvent.pointerDown(row, { pointerType: "mouse", button: 0 });
    fireEvent.pointerDown(row, { pointerType: "pen", button: 2 });
    act(() => vi.advanceTimersByTime(PRESS_INTENT_MS * 4));
    expect(onIntent).not.toHaveBeenCalled();
  });

  it("says so on keyboard focus", () => {
    const onIntent = vi.fn();
    const row = renderRow(onIntent);
    fireEvent.focus(row);
    expect(onIntent).toHaveBeenCalledTimes(1);
  });

  it("waits for a mouse to rest on the row, so a sweep across the list reads nothing", () => {
    vi.useFakeTimers();
    const onIntent = vi.fn();
    const row = renderRow(onIntent);
    fireEvent.pointerEnter(row, { pointerType: "mouse" });
    act(() => vi.advanceTimersByTime(HOVER_INTENT_MS - 1));
    fireEvent.pointerLeave(row, { pointerType: "mouse" });
    act(() => vi.advanceTimersByTime(HOVER_INTENT_MS));
    expect(onIntent).not.toHaveBeenCalled();

    fireEvent.pointerEnter(row, { pointerType: "mouse" });
    act(() => vi.advanceTimersByTime(HOVER_INTENT_MS));
    expect(onIntent).toHaveBeenCalledTimes(1);
  });

  it("does not take a touch's pointer-enter for a hover", () => {
    vi.useFakeTimers();
    const onIntent = vi.fn();
    const row = renderRow(onIntent);
    fireEvent.pointerEnter(row, { pointerType: "touch" });
    act(() => vi.advanceTimersByTime(HOVER_INTENT_MS * 2));
    expect(onIntent).not.toHaveBeenCalled();
  });
});
