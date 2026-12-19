// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import type { ThreadSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { getState, store, useApp } from "@/lib/store/appStore";
import { createThreadLog, foldEvents } from "@/lib/store/projection";
import { longThreadEvents } from "@/test/longThread";
import { installPopupStubs } from "@/test/popups";
import { Composer } from "./Composer";
import { ThreadStream } from "./ThreadStream";

await ensureNamespaces(["composer", "ide"]);

/** Renders of the composer's pickers, of the stream's turns and its message bodies. */
const counts = vi.hoisted(() => ({ controls: 0, turns: 0, bodies: 0 }));
vi.mock("./ThreadControls", () => ({
  ThreadControls: () => {
    counts.controls += 1;
    return null;
  },
}));
vi.mock("@/features/threadFind/store", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/features/threadFind/store")>();
  return {
    ...actual,
    // Read once by each turn as it renders.
    useRevealedTool: (threadId: string) => {
      counts.turns += 1;
      return actual.useRevealedTool(threadId);
    },
  };
});
vi.mock("./Markdown", () => ({
  Markdown: ({ text }: { text: string }) => {
    counts.bodies += 1;
    return <div>{text}</div>;
  },
}));

function summary(threadId: string): ThreadSummary {
  return {
    thread_id: threadId,
    parent_thread_id: null,
    host: "host_local",
    harness: "claude_code",
    title: "Typing",
    model: "default",
    runtime_mode: "approval_required",
    reasoning_efforts: [],
    reasoning_efforts_reported: false,
    models: [],
    fast: false,
    tab: "inbox",
    working: false,
    placed_by_user: false,
    pinned: false,
    snoozed_until: null,
    last_activity: "2026-11-20T10:00:00Z",
    agent_state: "idle",
    needs_attention: false,
    unread: false,
    workspace_path: "/home/me/project",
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
}

/** Stable, as ThreadPane's `requestComposerFocus` is. */
const noop = () => {};

/** The thread view's two halves, each reading the store as ThreadPane does. */
function Pane({ threadId }: { threadId: string }) {
  const log = useApp((state) => state.logs[threadId]);
  const thread = useApp((state) => state.threads[threadId]);
  if (!log || !thread) return null;
  return (
    <>
      <ThreadStream
        threadId={threadId}
        summary={thread}
        turns={log.turns}
        pending={log.pending}
        onReply={noop}
      />
      <Composer summary={thread} />
    </>
  );
}

const initial = getState();
beforeAll(installPopupStubs);
afterEach(() => {
  cleanup();
  store.setState(initial);
  localStorage.clear();
});

/**
 * Render budget (ADR-215): a keystroke redraws the composer's own text and
 * nothing else. The React Compiler keeps the pickers' element when only the
 * text changed, and the stream never hears about the composer's state.
 */
describe("typing render budget", () => {
  it("types 20 characters without redrawing the pickers or the stream", () => {
    const history = foldEvents(
      createThreadLog(),
      longThreadEvents("a", { turns: 3, deltasPerTurn: 4, toolsPerTurn: 1 }),
    );
    store.setState({
      ...getState(),
      connection: { ...getState().connection, status: "online" },
      hosts: {
        host_local: { host_id: "host_local", name: "atlas", online: true },
      } as unknown as ReturnType<typeof getState>["hosts"],
      threads: { a: summary("a") },
      logs: { a: { ...history, loaded: true } },
      ui: { ...getState().ui, route: { kind: "thread", threadId: "a" } },
    });
    render(<Pane threadId="a" />);
    const box = screen.getByRole("textbox") as HTMLTextAreaElement;
    expect(counts.controls).toBeGreaterThan(0);
    expect(counts.turns).toBeGreaterThan(0);

    counts.controls = 0;
    counts.turns = 0;
    counts.bodies = 0;
    const typed = "Twenty characters ok";
    expect(typed).toHaveLength(20);
    for (let index = 1; index <= typed.length; index += 1) {
      act(() => {
        fireEvent.change(box, { target: { value: typed.slice(0, index) } });
      });
    }
    expect(box.value).toBe(typed);
    expect(counts.controls).toBe(0);
    expect(counts.turns).toBe(0);
    expect(counts.bodies).toBe(0);
  });
});
