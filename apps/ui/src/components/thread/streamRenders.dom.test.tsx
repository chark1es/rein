// @vitest-environment jsdom

import { act, cleanup, render } from "@testing-library/react";
import { Profiler } from "react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { Sidebar } from "@/components/shell/Sidebar";
import type { Event, ThreadSummary } from "@/gen";
import { ReinClient } from "@/lib/client/client";
import type { TransportHandlers } from "@/lib/client/types";
import { ensureNamespaces } from "@/lib/i18n";
import { applyEvent, getState, store, useApp } from "@/lib/store/appStore";
import { createThreadLog, foldEvents } from "@/lib/store/projection";
import { longThreadEvents } from "@/test/longThread";
import { installPopupStubs } from "@/test/popups";
import { ThreadStream } from "./ThreadStream";

await ensureNamespaces(["composer", "ide"]);

/** Every message body the stream draws, by its text at the time. */
const drawn: string[] = [];
vi.mock("./Markdown", () => ({
  Markdown: ({ text }: { text: string }) => {
    drawn.push(text);
    return <div>{text}</div>;
  },
}));

function summary(threadId: string, title: string): ThreadSummary {
  return {
    thread_id: threadId,
    parent_thread_id: null,
    host: "host_local",
    harness: "claude_code",
    title,
    model: "default",
    runtime_mode: "approval_required",
    reasoning_efforts: [],
    reasoning_efforts_reported: false,
    models: [],
    fast: false,
    tab: "working",
    working: true,
    placed_by_user: false,
    pinned: false,
    snoozed_until: null,
    last_activity: "2026-11-20T10:00:00Z",
    agent_state: "thinking",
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

function Stream({ threadId }: { threadId: string }) {
  const log = useApp((state) => state.logs[threadId]);
  const thread = useApp((state) => state.threads[threadId]);
  if (!log || !thread) return null;
  return (
    <ThreadStream
      threadId={threadId}
      summary={thread}
      turns={log.turns}
      pending={log.pending}
      onReply={noop}
    />
  );
}

let seq = 1_000;
function deliver(event: Event): void {
  seq += 1;
  store.setState(applyEvent(getState(), { seq, event, replayed: false }));
}

function delta(threadId: string, turnId: string, text: string): Event {
  return { type: "message_delta", thread_id: threadId, turn_id: turnId, item_id: "live", text };
}

const initial = getState();
beforeAll(installPopupStubs);
afterEach(() => {
  cleanup();
  store.setState(initial);
});

/**
 * Render budget (ADR-114): a streamed token redraws the turn it lands in and
 * nothing else. Not the sidebar, not the other turns, not for another thread.
 */
describe("streaming render budget", () => {
  it("ignores an error-only connection update while online", () => {
    const connection = { ...initial.connection, status: "online" as const };
    store.setState({ ...initial, connection });
    let commits = 0;
    render(
      <Profiler id="sidebar" onRender={() => (commits += 1)}>
        <Sidebar />
      </Profiler>,
    );
    commits = 0;
    act(() =>
      store.setState({
        ...getState(),
        connection: { ...connection, error: { code: "internal", message: "detail", hint: null } },
      }),
    );
    expect(commits).toBe(0);
  });

  it("redraws only the streaming turn, and never the sidebar", () => {
    const history = foldEvents(
      createThreadLog(),
      longThreadEvents("a", { turns: 3, deltasPerTurn: 4, toolsPerTurn: 0 }),
    );
    store.setState({
      ...getState(),
      threads: { a: summary("a", "Streaming thread"), b: summary("b", "Other thread") },
      logs: {
        a: { ...history, loaded: true },
        b: { ...createThreadLog(), loaded: true },
      },
      ui: { ...getState().ui, route: { kind: "thread", threadId: "a" } },
    });

    // Use the transport callbacks too. A status publication bypasses the
    // store's batched fold and used to redraw the sidebar on every frame.
    let socket: TransportHandlers;
    const client = new ReinClient({
      transportFactory: () => ({
        kind: "mock",
        connect(handlers) {
          socket = handlers;
        },
        send() {},
        close() {},
      }),
    });
    client.start();
    client.onStatus((connection) => store.setState({ ...getState(), connection }));
    client.onEvent(({ event }) => deliver(event));
    let sidebarCommits = 0;
    render(
      <>
        <Profiler id="sidebar" onRender={() => (sidebarCommits += 1)}>
          <Sidebar />
        </Profiler>
        <Stream threadId="a" />
      </>,
    );
    act(() => {
      deliver({
        type: "turn_started",
        thread_id: "a",
        turn_id: "turn_live",
        started_at: "2026-11-20T10:00:00Z",
      });
      deliver(delta("a", "turn_live", "Hello"));
    });

    sidebarCommits = 0;
    drawn.length = 0;
    for (let index = 0; index < 20; index += 1) {
      act(() => {
        socket.onMessage(
          JSON.stringify({
            kind: "event",
            seq: index + 1,
            event: delta("a", "turn_live", ` ${index}`),
          }),
        );
        deliver(delta("b", "turn_b", ` ${index}`));
      });
    }

    for (let index = 0; index < 100; index++) {
      act(() => socket.onBinary?.(new ArrayBuffer(8)));
    }
    cleanup();
    client.stop();
    expect(sidebarCommits).toBe(0);
    // One redraw per token, of the live reply only (its paced reveal may show
    // a prefix): no earlier reply's body ("word0 word1 …") was drawn again.
    expect(drawn).toHaveLength(20);
    const live = getState().logs.a?.turns.at(-1)?.items.at(-1);
    const liveText = live?.kind === "message" ? live.text : "";
    expect(liveText.startsWith("Hello 0 1")).toBe(true);
    expect(drawn.filter((text) => !liveText.startsWith(text))).toEqual([]);
  });

  it("leaves the thread map alone for a token, and changes it when the row would", () => {
    store.setState({
      ...getState(),
      threads: { a: summary("a", "Streaming thread") },
      logs: { a: { ...createThreadLog(), loaded: true } },
    });
    const before = getState().threads;
    deliver(delta("a", "turn_live", "token"));
    expect(getState().threads).toBe(before);
    deliver({ type: "agent_state_changed", thread_id: "a", state: "awaiting_approval" } as Event);
    expect(getState().threads).not.toBe(before);
    expect(getState().threads.a?.agent_state).toBe("awaiting_approval");
  });
});
