// @vitest-environment jsdom
import { act, cleanup, render } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ThreadSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import type { StreamTurn } from "@/lib/store/projection";
import { TurnBlock, turnSummaryProps } from "./TurnBlock";

await ensureNamespaces(["composer", "ide", "thread"]);

const request = vi.hoisted(() =>
  vi.fn(async () => ({ type: "error", code: "internal", message: "none", hint: null })),
);
vi.mock("@/lib/store/appStore", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/store/appStore")>();
  return { ...actual, getClient: () => ({ request }) };
});

afterEach(() => {
  cleanup();
  request.mockClear();
});

const summary = {
  thread_id: "thread_1",
  host: "host_1",
  title: "Changes",
  workspace_path: "/work",
  agent_state: "done",
} as ThreadSummary;

const turn: StreamTurn = {
  id: "turn_1",
  startedAt: "2026-01-01T00:00:00Z",
  status: "completed",
  items: [
    {
      kind: "message",
      itemId: "reply",
      role: "assistant",
      text: "Edited the file.",
      attachments: [],
      streaming: false,
    },
  ],
  usage: null,
  changes: {
    thread_id: "thread_1",
    turn_id: "turn_1",
    files: [{ path: "src/main.rs", added: 2, removed: 1 }],
    complete: true,
    note: null,
  } as StreamTurn["changes"],
};

describe("TurnBlock and its thread's summary", () => {
  it("fetches a finished turn's first diff once, however often the summary changes", async () => {
    const view = (next: ThreadSummary) => (
      <TurnBlock
        turn={turn}
        turns={[turn]}
        threadId="thread_1"
        {...turnSummaryProps(next, turn)}
        onReply={() => {}}
      />
    );
    const { rerender } = render(view(summary));
    await act(async () => {});
    for (const state of ["thinking", "reading", "editing"] as const) {
      rerender(view({ ...summary, agent_state: state, last_activity: state }));
      await act(async () => {});
    }
    expect(request).toHaveBeenCalledTimes(1);
  });
});
