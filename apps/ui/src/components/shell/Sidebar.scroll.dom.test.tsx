// @vitest-environment jsdom
/**
 * Where the lists stand: back where they were left, and moved to the open
 * thread's row only by an open that did not start on the list.
 */
import { act, cleanup, render } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import type { ThreadSummary } from "@/gen";

const fake = vi.hoisted(() => {
  const none = () => () => undefined;
  const request = vi.fn(async (_body: unknown): Promise<unknown> => ({ type: "ack" }));
  const client = {
    request,
    onStatus: none,
    onEvent: none,
    onReady: none,
    onHostUpdateAvailable: none,
    onHostLoad: none,
    onThreadGroupsChanged: none,
    onMachineAppearance: none,
    start: () => undefined,
    stop: () => undefined,
    seedCursor: () => undefined,
    followThreads: () => undefined,
    cursor: () => ({ journalId: null, seq: 0 }),
    clientMessageIds: true,
    goesOnFrom: () => true,
    threadTail: false,
  };
  return { client, request };
});

vi.mock("@/lib/client/config", () => ({
  MOCK_ALLOWED: false,
  createClientFromEnv: () => fake.client,
  readBootConfig: () => ({ remote: false }),
}));

import { PhoneInbox } from "@/components/inbox/PhoneInbox";
import { settleAndAdvance } from "@/features/threads/flow";
import { forgetKeptScroll } from "@/hooks/use-kept-scroll";
import { runCommand } from "@/hooks/use-keyboard-shortcuts";
import {
  getState,
  navigate,
  openLinkedThread,
  openThread,
  pinThread,
  startThread,
  store,
} from "@/lib/store/appStore";
import { installPopupStubs } from "@/test/popups";
import { Sidebar } from "./Sidebar";

const HOST = "host_local";

function thread(id: string, patch: Partial<ThreadSummary> = {}): ThreadSummary {
  return {
    thread_id: id,
    parent_thread_id: null,
    host: HOST,
    harness: "claude_code",
    title: `Thread ${id}`,
    model: "default",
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
    created_at: "2026-11-20T10:00:00Z",
    last_activity: "2026-11-20T10:00:00Z",
    agent_state: "idle",
    needs_attention: false,
    unread: false,
    queued_count: 0,
    pending_guest_requests: 0,
    workspace_path: "/home/me/project",
    ...patch,
  } as ThreadSummary;
}

const IDS = Array.from({ length: 20 }, (_, index) => `t${String(index).padStart(2, "0")}`);
/** The rows brought into view, by thread id. */
let revealed: Array<string | undefined> = [];
const initial = getState();

beforeAll(installPopupStubs);
beforeEach(() => {
  window.localStorage.clear();
  forgetKeptScroll();
  revealed = [];
  fake.request.mockReset();
  fake.request.mockImplementation(async () => ({ type: "ack" }));
  vi.spyOn(Element.prototype, "scrollIntoView").mockImplementation(function (this: Element) {
    revealed.push(this.querySelector<HTMLElement>("[data-thread-id]")?.dataset.threadId);
  });
  vi.spyOn(Element.prototype, "clientHeight", "get").mockReturnValue(400);
  store.setState({
    ...getState(),
    loadingThreads: false,
    threadLifecycle: 6,
    connection: { ...getState().connection, status: "online" },
    threads: Object.fromEntries(
      IDS.map((id, index) => [
        id,
        thread(id, { created_at: new Date(Date.UTC(2026, 10, 20, 10, 59 - index)).toISOString() }),
      ]),
    ),
    ui: {
      ...getState().ui,
      query: "",
      route: { kind: "thread", threadId: "t03" },
      selectedThreadId: "t03",
    },
  });
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  store.setState(initial);
  window.localStorage.clear();
});

const flush = () => act(async () => new Promise<void>((resolve) => setTimeout(resolve, 0)));

describe("a list left and come back to", () => {
  const list = (selector: string) => document.querySelector<HTMLElement>(selector) as HTMLElement;

  it("is where it was in the sidebar after Settings", () => {
    render(<Sidebar />);
    list(".q-side-list").scrollTop = 320;
    act(() => navigate({ kind: "placeholder", surface: "settings", path: "/settings/general" }));
    expect(document.querySelector("[data-thread-id]")).toBeNull();
    act(() => navigate({ kind: "inbox" }));
    expect(list(".q-side-list").scrollTop).toBe(320);
  });

  it("is where it was in the phone's inbox after a thread", () => {
    const inbox = render(<PhoneInbox />);
    list(".q-ph-body").scrollTop = 320;
    inbox.unmount();
    render(<PhoneInbox />);
    expect(list(".q-ph-body").scrollTop).toBe(320);
  });
});

describe("the open thread's row", () => {
  it("comes into view when the keyboard steps to it", () => {
    render(<Sidebar />);
    act(() => void runCommand("thread.next"));
    expect(revealed).toEqual(["t04"]);
  });

  it("comes into view for a thread opened from an alert", () => {
    render(<Sidebar />);
    act(() => openLinkedThread({ threadId: "t15", machineId: null }));
    expect(revealed).toEqual(["t15"]);
  });

  it("stays put for a click on a row", () => {
    render(<Sidebar />);
    act(() => openThread("t15"));
    expect(revealed).toEqual([]);
  });

  it("stays put when a draft becomes a thread as its first message goes out", async () => {
    render(<Sidebar />);
    fake.request.mockImplementation(async (body) => {
      const { type, start_id } = body as { type: string; start_id?: string };
      if (type !== "create_thread") return { type: "ack" };
      return {
        type: "thread_created",
        thread_id: "started",
        turn_id: "turn_1",
        summary: thread("started", { ...(start_id ? { start_id } : {}) }),
      };
    });
    await act(async () => {
      await startThread({
        host: HOST,
        harness: "claude_code",
        workspacePath: "/home/me/project",
        model: "default",
        prompt: "first message",
        chat: false,
      });
    });
    await flush();
    // The draft's own row became the thread's, and it is the open one.
    expect(getState().ui.route).toEqual({ kind: "thread", threadId: "started" });
    expect(document.querySelector('[data-thread-id="started"]')).not.toBeNull();
    expect(revealed).toEqual([]);
  });

  it("stays put for a pin, and for a settle that opens the next thread", async () => {
    render(<Sidebar />);
    await act(async () => {
      await pinThread("t03");
      await settleAndAdvance("t03");
    });
    expect(getState().ui.route).not.toEqual({ kind: "thread", threadId: "t03" });
    expect(revealed).toEqual([]);
  });
});
