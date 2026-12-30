// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import type { Event, ThreadSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { applyEvent, getState, store, useApp } from "@/lib/store/appStore";
import { createThreadLog, foldEvents } from "@/lib/store/projection";
import { longThreadEvents } from "@/test/longThread";
import { installPopupStubs } from "@/test/popups";
import { Composer } from "./Composer";
import { ThreadPane } from "./ThreadPane";
import { ThreadStream } from "./ThreadStream";

await ensureNamespaces(["composer", "ide", "thread"]);

/** Renders of the composer, its pickers, the stream's turns and its message bodies. */
const counts = vi.hoisted(() => ({ composer: 0, controls: 0, turns: 0, bodies: 0 }));
vi.mock("@/lib/chatSettings", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/chatSettings")>();
  return {
    ...actual,
    // Read once by the composer as it renders.
    useFollowUpBehavior: () => {
      counts.composer += 1;
      return actual.useFollowUpBehavior();
    },
  };
});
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

/** Thread "a" on an online computer, with `history` loaded and on screen. */
function seed(history: ReturnType<typeof createThreadLog>) {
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
  // The budgets below assume the shipped, compiled code. The plugin compiles
  // only for the client consumer, which jsdom tests are (ADR-215).
  it("runs the compiled Composer", () => {
    expect(String(Composer)).toContain("react.memo_cache_sentinel");
  });

  it("types 20 characters without redrawing the pickers or the stream", () => {
    const history = foldEvents(
      createThreadLog(),
      longThreadEvents("a", { turns: 3, deltasPerTurn: 4, toolsPerTurn: 1 }),
    );
    seed(history);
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

  it("streams 20 tokens without redrawing the composer", () => {
    const history = foldEvents(
      createThreadLog(),
      longThreadEvents("a", { turns: 2, deltasPerTurn: 2, toolsPerTurn: 0 }),
    );
    seed(history);
    render(<ThreadPane threadId="a" />);
    let seq = 1_000;
    const deliver = (event: Event) => {
      seq += 1;
      store.setState(applyEvent(getState(), { seq, event, replayed: false }));
    };
    act(() => {
      deliver({
        type: "turn_started",
        thread_id: "a",
        turn_id: "turn_live",
        started_at: "2026-11-20T10:00:00Z",
      });
      deliver(delta("turn_live", "Hello"));
    });
    expect(counts.controls).toBeGreaterThan(0);

    counts.composer = 0;
    counts.controls = 0;
    counts.bodies = 0;
    for (let index = 0; index < 20; index += 1) {
      act(() => deliver(delta("turn_live", ` ${index}`)));
    }
    // The stream drew each token. The pane redraws for each (its log changed)
    // but passes the composer the same summary, so the compiled pane keeps
    // the composer's element and the composer is not drawn again.
    expect(counts.bodies).toBeGreaterThanOrEqual(20);
    expect(counts.composer).toBe(0);
    expect(counts.controls).toBe(0);
  });
});

function delta(turnId: string, text: string): Event {
  return { type: "message_delta", thread_id: "a", turn_id: turnId, item_id: "live", text };
}
