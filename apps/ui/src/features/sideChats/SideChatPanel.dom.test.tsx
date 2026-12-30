// @vitest-environment jsdom

import { act, cleanup, createEvent, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ThreadSummary } from "@/gen";
import { setMultilineEnter } from "@/lib/chatSettings";
import { readThreadDraft, writeThreadDraft } from "@/lib/drafts";
import { ensureNamespaces } from "@/lib/i18n";
import { approvalDrafts, formDrafts } from "@/lib/sideDrafts";
import {
  focusMachine,
  getState,
  navigate,
  sendMessage,
  store,
  visitThread,
} from "@/lib/store/appStore";
import { createThreadLog, type StreamTurn, type TurnItem } from "@/lib/store/projection";
import { setThreadToolCallMode } from "@/lib/toolCallMode";

const extras = vi.hoisted(() => ({
  startSideChat: vi.fn(async () => "side_new" as string | null),
  useThreadExtras: vi.fn(() => true),
}));

vi.mock("@/features/threads/extras", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/features/threads/extras")>()),
  ...extras,
}));

const toasts = vi.hoisted(() => ({ pushToast: vi.fn() }));
vi.mock("@/lib/toast", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/toast")>()),
  ...toasts,
}));

vi.mock("@/lib/store/appStore", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/store/appStore")>()),
  ensureThread: vi.fn(),
  sendMessage: vi.fn(async () => "sent"),
  visitThread: vi.fn(),
  focusMachine: vi.fn(() => false),
}));

import { ThreadExtrasDialogs } from "@/features/threads/ThreadExtrasDialogs";
import { sendAsSideChat } from "./composerSideChat";
import { openThreadOrSideChat, visibleSideChat } from "./navigation";
import { SideChatPanel } from "./SideChatPanel";
import { openSideChatAsk, selectedSideChat, selectSideChat, useSideChatAsk } from "./sideChatStore";

await ensureNamespaces(["composer", "ide", "thread", "dialogs"]);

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

const initial = getState();
const parentTurns = [
  turn("cue:a", [say("u1", "deploy is flaky", "user")], { forkTurnId: "t1" }),
  turn("t1", [say("a1", "Looking into it.")]),
];

function seed(threads: ThreadSummary[], logs: Record<string, StreamTurn[]>) {
  const state = getState();
  store.setState({
    ...state,
    // A visit waits for the connection (ADR-297).
    connection: { ...state.connection, status: "online" },
    threads: Object.fromEntries(threads.map((thread) => [thread.thread_id, thread])),
    logs: Object.fromEntries(
      Object.entries(logs).map(([id, turns]) => [
        id,
        { ...createThreadLog(), turns, loaded: true },
      ]),
    ),
  });
}

beforeEach(() => {
  extras.startSideChat.mockClear();
  toasts.pushToast.mockClear();
  vi.mocked(visitThread).mockClear();
  extras.useThreadExtras.mockReturnValue(true);
});

afterEach(() => {
  cleanup();
  store.setState(initial);
  selectSideChat("parent", null);
  setThreadToolCallMode("side_1", null);
  writeThreadDraft("host_a", "parent", "");
});

describe("the Side chat tab", () => {
  it("shows only the side chat's own turns and quotes a reply into the thread's composer", () => {
    const parent = summary();
    const side = summary({
      thread_id: "side_1",
      title: "why is CI red?",
      side_chat_of: "parent",
      forked_from: { thread_id: "parent", turn_id: "t1" },
    });
    seed([parent, side], {
      parent: parentTurns,
      side_1: [
        ...parentTurns,
        turn("cue:q", [say("q1", "why is CI red?", "user")], { forkTurnId: "t9" }),
        turn("t9", [
          say("a8", "Checking the logs."),
          { kind: "system_notice", itemId: "n1", message: "A hook skipped this check." },
          say("a9", "The lint step fails."),
        ]),
      ],
    });
    selectSideChat("parent", "side_1");
    setThreadToolCallMode("side_1", "zen");
    render(<SideChatPanel thread={parent} />);

    expect(screen.queryByText("Looking into it.")).toBeNull();
    expect(screen.getByText("why is CI red?", { selector: ".q-side-q" })).toBeTruthy();
    // Zen keeps the notice alongside the final reply.
    expect(screen.queryByText("Checking the logs.")).toBeNull();
    expect(screen.getByText("A hook skipped this check.").closest('[role="status"]')).toBeTruthy();
    expect(screen.getByText("The lint step fails.")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Add to chat" }));
    // No composer shows the thread here, so the words are in its draft.
    expect(readThreadDraft("host_a", "parent")).toBe("> The lint step fails.\n\n");
    expect(getState().ui.composerRestores).toEqual([]);
  });

  it("follows the side chat's own tool-call mode, not a fixed Zen", () => {
    const parent = summary();
    const side = summary({
      thread_id: "side_1",
      side_chat_of: "parent",
      forked_from: { thread_id: "parent", turn_id: "t1" },
    });
    const read: TurnItem = {
      kind: "tool",
      itemId: "call_1",
      toolCall: {
        tool_call_id: "call_1",
        name: "Read",
        status: "completed",
        summary: "Read ci.yml",
        input: { path: "/work/rein/ci.yml" },
        output: "lint: biome",
        started_at: "2026-01-01T10:03:00Z",
        completed_at: "2026-01-01T10:03:00.200Z",
      },
    } as TurnItem;
    seed([parent, side], {
      parent: parentTurns,
      side_1: [
        ...parentTurns,
        turn("cue:q", [say("q1", "why is CI red?", "user")], { forkTurnId: "t9" }),
        turn("t9", [say("a8", "Checking the logs."), read, say("a9", "The lint step fails.")]),
      ],
    });
    selectSideChat("parent", "side_1");
    setThreadToolCallMode("side_1", "all");
    render(<SideChatPanel thread={parent} />);

    // Show all: the intermediate reply and the tool call are on screen too.
    expect(screen.getByText("Checking the logs.")).toBeTruthy();
    expect(screen.getByText(/Read ci\.yml/)).toBeTruthy();
    expect(screen.getByText("The lint step fails.")).toBeTruthy();
  });

  it("keeps /btw typed in the follow-up field instead of sending it as words", () => {
    const parent = summary();
    const side = summary({
      thread_id: "side_1",
      side_chat_of: "parent",
      forked_from: { thread_id: "parent", turn_id: "t1" },
    });
    seed([parent, side], { parent: parentTurns, side_1: parentTurns });
    selectSideChat("parent", "side_1");
    render(<SideChatPanel thread={parent} />);
    const field = screen.getByRole("textbox", {
      name: "Reply in the side chat",
    }) as HTMLTextAreaElement;
    fireEvent.change(field, { target: { value: "/btw deeper?" } });
    fireEvent.keyDown(field, { key: "Enter" });
    expect(field.value).toBe("/btw deeper?");
    expect(toasts.pushToast).toHaveBeenCalled();
  });

  describe("the words typed in it (ADR-260)", () => {
    const parent = summary();
    const side = (thread_id: string) =>
      summary({
        thread_id,
        title: thread_id,
        side_chat_of: "parent",
        forked_from: { thread_id: "parent", turn_id: "t1" },
      });
    const show = () => {
      seed([parent, side("side_1"), side("side_2")], { parent: parentTurns, side_1: parentTurns });
      act(() => selectSideChat("parent", "side_1"));
      return render(<SideChatPanel thread={parent} />);
    };
    const field = () =>
      screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Reply in the side chat" });

    afterEach(() => {
      for (const id of ["side_1", "side_2"]) formDrafts.write(["side-reply", "host_a", id], null);
      formDrafts.write(["side-question", "host_a", "parent"], null);
    });

    it("stay with their side chat, and with the thread's question", () => {
      const view = show();
      fireEvent.change(field(), { target: { value: "for the first" } });
      act(() => selectSideChat("parent", "side_2"));
      expect(field().value).toBe("");
      fireEvent.change(field(), { target: { value: "for the second" } });
      act(() => selectSideChat("parent", "side_1"));
      expect(field().value).toBe("for the first");

      act(() => selectSideChat("parent", null));
      const question = () => screen.getByRole<HTMLTextAreaElement>("textbox");
      fireEvent.change(question(), { target: { value: "why though?" } });
      // Another thread, then back.
      view.rerender(<SideChatPanel thread={summary({ thread_id: "elsewhere" })} />);
      expect(question().value).toBe("");
      view.rerender(<SideChatPanel thread={parent} />);
      expect(question().value).toBe("why though?");
    });

    it("come back in front of newer ones when the send fails in another side chat", async () => {
      let fail: (result: "failed") => void = () => undefined;
      vi.mocked(sendMessage).mockReturnValueOnce(
        new Promise((resolve) => {
          fail = resolve;
        }),
      );
      show();
      fireEvent.change(field(), { target: { value: "first words" } });
      fireEvent.click(screen.getByRole("button", { name: "Send" }));
      expect(field().value).toBe("");
      fireEvent.change(field(), { target: { value: "typed since" } });
      act(() => selectSideChat("parent", "side_2"));
      await act(async () => fail("failed"));
      expect(field().value).toBe("");
      act(() => selectSideChat("parent", "side_1"));
      expect(field().value).toBe("first words\n\ntyped since");
    });

    it("typed for a question that ended unanswered come back to the reply field", () => {
      const key = ["host_a", "side_1", "q1"];
      approvalDrafts.write(key, { answers: [{ picked: [], text: "dark green" }], feedback: "" });
      show();
      expect(field().value).toBe("");
      fireEvent.change(field(), { target: { value: "half a reply" } });
      const state = getState();
      const log = state.logs.side_1;
      if (!log) throw new Error("seeded log");
      act(() =>
        store.setState({
          ...state,
          logs: {
            ...state.logs,
            side_1: { ...log, approvals: { q1: { status: "resolved", withdrawn: true } } },
          },
        }),
      );
      expect(field().value).toBe("half a reply\ndark green");
      expect(approvalDrafts.read(key)).toBeNull();
    });
  });

  it("sends on Enter only from a hardware keyboard, never on an IME's or on-screen Enter", () => {
    const parent = summary();
    const side = summary({
      thread_id: "side_1",
      side_chat_of: "parent",
      forked_from: { thread_id: "parent", turn_id: "t1" },
    });
    seed([parent, side], { parent: parentTurns, side_1: parentTurns });
    selectSideChat("parent", "side_1");
    render(<SideChatPanel thread={parent} />);
    const field = screen.getByRole("textbox", { name: "Reply in the side chat" });
    // `/btw` here is refused with a notice, which shows that a send ran.
    fireEvent.change(field, { target: { value: "/btw deeper?" } });
    fireEvent.keyDown(field, { key: "Enter", code: "Enter", keyCode: 229 });
    act(() => setMultilineEnter(true));
    try {
      fireEvent.keyDown(field, { key: "Enter", code: "Enter" });
    } finally {
      act(() => setMultilineEnter(false));
    }
    vi.stubGlobal("matchMedia", (query: string) => ({ matches: query === "(pointer: coarse)" }));
    try {
      fireEvent.keyDown(field, { key: "Enter", code: "" });
    } finally {
      vi.unstubAllGlobals();
    }
    expect(toasts.pushToast).not.toHaveBeenCalled();
    fireEvent.keyDown(field, { key: "Enter", code: "Enter" });
    expect(toasts.pushToast).toHaveBeenCalled();
  });

  it("sends nothing on AltGr+Enter, which Windows reports as Ctrl+Alt+Enter", () => {
    const parent = summary();
    const side = summary({
      thread_id: "side_1",
      side_chat_of: "parent",
      forked_from: { thread_id: "parent", turn_id: "t1" },
    });
    seed([parent, side], { parent: parentTurns, side_1: parentTurns });
    selectSideChat("parent", "side_1");
    render(<SideChatPanel thread={parent} />);
    const field = screen.getByRole("textbox", { name: "Reply in the side chat" });
    fireEvent.change(field, { target: { value: "/btw deeper?" } });
    for (const held of [{ ctrlKey: true, altKey: true }, {}]) {
      const press = createEvent.keyDown(field, { key: "Enter", code: "Enter", ...held });
      Object.defineProperty(press, "getModifierState", {
        value: (key: string) => key === "AltGraph",
      });
      fireEvent(field, press);
      expect(press.defaultPrevented).toBe(false);
    }
    expect(toasts.pushToast).not.toHaveBeenCalled();
  });

  it("sends on an on-screen keyboard's Ctrl+Enter, so the page's approve chord never sees it", () => {
    const parent = summary();
    const side = summary({
      thread_id: "side_1",
      side_chat_of: "parent",
      forked_from: { thread_id: "parent", turn_id: "t1" },
    });
    seed([parent, side], { parent: parentTurns, side_1: parentTurns });
    selectSideChat("parent", "side_1");
    render(<SideChatPanel thread={parent} />);
    const field = screen.getByRole("textbox", { name: "Reply in the side chat" });
    fireEvent.change(field, { target: { value: "/btw deeper?" } });
    vi.stubGlobal("matchMedia", (query: string) => ({ matches: query === "(pointer: coarse)" }));
    let sent: boolean;
    try {
      sent = !fireEvent.keyDown(field, { key: "Enter", code: "", ctrlKey: true });
    } finally {
      vi.unstubAllGlobals();
    }
    // Handled here (default prevented), not left for a window shortcut.
    expect(sent).toBe(true);
    expect(toasts.pushToast).toHaveBeenCalled();
  });

  it("records an answer that lands while it shows as seen", () => {
    const parent = summary();
    const side = summary({
      thread_id: "side_1",
      title: "why is CI red?",
      side_chat_of: "parent",
      forked_from: { thread_id: "parent", turn_id: "t1" },
      section: "active",
      unread: true,
    });
    seed([parent, side], { parent: parentTurns, side_1: parentTurns });
    selectSideChat("parent", "side_1");
    render(<SideChatPanel thread={parent} />);
    expect(visitThread).toHaveBeenCalledWith("side_1");
  });

  it("leaves an answer unread while the window is hidden, and records it when shown", () => {
    let visibility: DocumentVisibilityState = "hidden";
    const hidden = vi
      .spyOn(document, "visibilityState", "get")
      .mockImplementation(() => visibility);
    try {
      const parent = summary();
      const side = summary({
        thread_id: "side_1",
        title: "why is CI red?",
        side_chat_of: "parent",
        forked_from: { thread_id: "parent", turn_id: "t1" },
        section: "active",
        unread: true,
      });
      seed([parent, side], { parent: parentTurns, side_1: parentTurns });
      selectSideChat("parent", "side_1");
      render(<SideChatPanel thread={parent} />);
      expect(visitThread).not.toHaveBeenCalled();

      visibility = "visible";
      act(() => {
        document.dispatchEvent(new Event("visibilitychange"));
      });
      expect(visitThread).toHaveBeenCalledTimes(1);
      expect(visitThread).toHaveBeenCalledWith("side_1");
    } finally {
      hidden.mockRestore();
    }
  });

  it("asks a new side question from the parent's latest finished turn", async () => {
    const parent = summary();
    seed([parent], { parent: parentTurns });
    render(<SideChatPanel thread={parent} />);

    fireEvent.change(screen.getByRole("textbox", { name: "Ask" }), {
      target: { value: "what does the retry flag do?" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Ask" }));
    await vi.waitFor(() =>
      expect(extras.startSideChat).toHaveBeenCalledWith(
        "parent",
        "t1",
        "what does the retry flag do?",
      ),
    );
  });

  it("asks on Ctrl+Enter, never on an IME's confirming Ctrl+Enter", async () => {
    const parent = summary();
    seed([parent], { parent: parentTurns });
    render(<SideChatPanel thread={parent} />);
    const field = screen.getByRole("textbox", { name: "Ask" });
    fireEvent.change(field, { target: { value: "what does the retry flag do?" } });
    fireEvent.keyDown(field, { key: "Enter", code: "Enter", ctrlKey: true, isComposing: true });
    fireEvent.keyDown(field, { key: "Enter", code: "Enter", ctrlKey: true, keyCode: 229 });
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
    expect(extras.startSideChat).not.toHaveBeenCalled();
    fireEvent.keyDown(field, { key: "Enter", code: "Enter", ctrlKey: true });
    await vi.waitFor(() => expect(extras.startSideChat).toHaveBeenCalled());
  });

  it("asks before the thread's transcript has loaded, letting the daemon pick the turn", async () => {
    const parent = summary();
    seed([parent], {});
    render(<SideChatPanel thread={parent} />);

    const ask = screen.getByRole("button", { name: "Ask" }) as HTMLButtonElement;
    expect(screen.queryByText(/starts from a finished turn/)).toBeNull();
    fireEvent.change(screen.getByRole("textbox", { name: "Ask" }), {
      target: { value: "what changed?" },
    });
    expect(ask.disabled).toBe(false);
    fireEvent.click(ask);
    await vi.waitFor(() =>
      expect(extras.startSideChat).toHaveBeenCalledWith("parent", null, "what changed?"),
    );
  });

  it("asks nothing of a daemon that predates side chats", () => {
    extras.useThreadExtras.mockReturnValue(false);
    const parent = summary();
    seed([parent], { parent: parentTurns });
    render(<SideChatPanel thread={parent} />);
    expect(screen.getByText(/Update rein on this thread's computer/)).toBeTruthy();
    expect((screen.getByRole("button", { name: "Ask" }) as HTMLButtonElement).disabled).toBe(true);
  });

  it("explains why it cannot ask before a turn has finished", () => {
    const parent = summary();
    seed([parent], {
      parent: [
        turn("cue:a", [say("u1", "go", "user")], { forkTurnId: "t1" }),
        turn("t1", [], { status: "running" }),
      ],
    });
    render(<SideChatPanel thread={parent} />);
    expect(screen.getByText(/starts from a finished turn/)).toBeTruthy();
    expect((screen.getByRole("button", { name: "Ask" }) as HTMLButtonElement).disabled).toBe(true);
  });
});

describe("a side chat's scrolling", () => {
  const parent = summary();
  const side = summary({
    thread_id: "side_1",
    side_chat_of: "parent",
    forked_from: { thread_id: "parent", turn_id: "t1" },
  });
  /** Every ResizeObserver made, to report size changes by hand. */
  const observers: { callback: ResizeObserverCallback; targets: Element[] }[] = [];
  /** Animation frames waiting to run. */
  let frames: FrameRequestCallback[] = [];

  beforeEach(() => {
    observers.length = 0;
    frames = [];
    vi.stubGlobal(
      "ResizeObserver",
      class {
        private readonly entry: { callback: ResizeObserverCallback; targets: Element[] };
        constructor(callback: ResizeObserverCallback) {
          this.entry = { callback, targets: [] };
          observers.push(this.entry);
        }
        observe(target: Element) {
          this.entry.targets.push(target);
        }
        unobserve() {}
        disconnect() {
          this.entry.targets = [];
        }
      },
    );
    vi.stubGlobal("requestAnimationFrame", (callback: FrameRequestCallback) => {
      frames.push(callback);
      return frames.length;
    });
    vi.stubGlobal("cancelAnimationFrame", (id: number) => {
      frames[id - 1] = () => undefined;
    });
  });

  afterEach(() => {
    cleanup();
    vi.unstubAllGlobals();
    formDrafts.write(["side-reply", "host_a", "side_1"], null);
  });

  function runFrames() {
    act(() => {
      const due = frames;
      frames = [];
      for (const frame of due) frame(0);
    });
  }

  /** Reports that `target` changed size, as the browser does, and draws a frame. */
  function resized(target: Element) {
    act(() => {
      for (const observer of observers) {
        if (observer.targets.includes(target)) observer.callback([], {} as ResizeObserver);
      }
    });
    runFrames();
  }

  function seedAnswer(text: string, more: StreamTurn[] = []) {
    const answer = { ...say("a9", text), streaming: true } as TurnItem;
    seed([parent, side], {
      parent: parentTurns,
      side_1: [...parentTurns, turn("t9", [answer], { status: "running" }), ...more],
    });
  }

  /** The side chat laid out 5,000 px tall in a 500 px scroller, resting at its end. */
  function mount() {
    seedAnswer("The lint");
    selectSideChat("parent", "side_1");
    const view = render(<SideChatPanel thread={parent} />);
    const scroller = view.container.querySelector(".q-side-chat") as HTMLElement;
    const content = scroller.firstElementChild as HTMLElement;
    // jsdom lays nothing out; `scrollTop` stops at the end like a browser's.
    const size = { height: 5_000, client: 500 };
    let top = 0;
    const clamp = (value: number) => Math.max(0, Math.min(size.height - size.client, value));
    Object.defineProperty(scroller, "scrollHeight", { get: () => size.height });
    Object.defineProperty(scroller, "clientHeight", { get: () => size.client });
    Object.defineProperty(scroller, "scrollTop", {
      get: () => {
        top = clamp(top);
        return top;
      },
      set: (value: number) => {
        top = clamp(value);
      },
    });
    resized(content);
    fireEvent.scroll(scroller);
    return { ...view, scroller, content, size };
  }

  it("rests at the end once its content is laid out", () => {
    expect(mount().scroller.scrollTop).toBe(4_500);
  });

  it("follows an answer growing in the same turn, and a scroller that gets shorter", () => {
    const { scroller, content, size } = mount();
    size.height = 5_200;
    act(() => seedAnswer("The lint step fails."));
    runFrames();
    expect(scroller.scrollTop).toBe(4_700);
    // A code block highlighted: no new words, only a new size.
    size.height = 5_300;
    resized(content);
    expect(scroller.scrollTop).toBe(4_800);
    // The keyboard, or a taller reply field.
    size.client = 300;
    resized(scroller);
    expect(scroller.scrollTop).toBe(5_000);
  });

  it("leaves a reader who scrolled up alone, new turns included, until they are back", () => {
    const { scroller, content, size } = mount();
    fireEvent.wheel(scroller, { deltaY: -40 });
    scroller.scrollTop = 4_460;
    fireEvent.scroll(scroller);
    size.height = 5_400;
    act(() => seedAnswer("The lint step fails.", [turn("t10", [say("a10", "And more.")])]));
    resized(content);
    expect(scroller.scrollTop).toBe(4_460);

    scroller.scrollTop = 4_900;
    fireEvent.scroll(scroller);
    size.height = 5_600;
    resized(content);
    expect(scroller.scrollTop).toBe(5_100);
  });

  it("keeps following when the reader scrolls inside a long answer field", () => {
    const { scroller, content, size } = mount();
    const field = document.createElement("textarea");
    field.style.overflowY = "auto";
    Object.defineProperty(field, "scrollHeight", { value: 450 });
    Object.defineProperty(field, "clientHeight", { value: 120 });
    content.append(field);
    field.scrollTop = 90;
    fireEvent.wheel(field, { deltaY: -20 });
    size.height = 5_200;
    resized(content);
    expect(scroller.scrollTop).toBe(4_700);
  });

  it("lets a scrollbar drag leave the end right after a pin", () => {
    const { scroller, content, size } = mount();
    scroller.scrollTop = 3_000;
    fireEvent.scroll(scroller);
    size.height = 5_200;
    resized(content);
    expect(scroller.scrollTop).toBe(3_000);
  });

  it("keeps following when content shrinks and grows again before its scroll is reported", () => {
    const { scroller, content, size } = mount();
    size.height = 4_000;
    expect(scroller.scrollTop).toBe(3_500);
    size.height = 4_100;
    fireEvent.scroll(scroller);
    resized(content);
    expect(scroller.scrollTop).toBe(3_600);
  });

  it("goes back to the end when the reader sends a reply", async () => {
    const { scroller } = mount();
    fireEvent.wheel(scroller, { deltaY: -400 });
    scroller.scrollTop = 2_000;
    fireEvent.scroll(scroller);
    fireEvent.change(screen.getByRole("textbox", { name: "Reply in the side chat" }), {
      target: { value: "and the fix?" },
    });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Send" }));
    });
    expect(scroller.scrollTop).toBe(4_500);
  });

  it("stops watching when it closes", () => {
    const { content, scroller, unmount } = mount();
    const watched = () => observers.flatMap((observer) => observer.targets);
    expect(watched()).toEqual(expect.arrayContaining([scroller, content]));
    unmount();
    expect(watched()).not.toContain(scroller);
    expect(watched()).not.toContain(content);
  });
});

function AskProbe({ seen }: { seen: Array<string | null> }) {
  seen.push(useSideChatAsk());
  return null;
}

describe("/btw in a thread's composer", () => {
  it("sends anything else as a normal message", async () => {
    seed([summary()], { parent: parentTurns });
    expect(await sendAsSideChat(summary(), "fix it", true)).toBe("none");
    expect(extras.startSideChat).not.toHaveBeenCalled();
  });

  it("starts a side chat with the question", async () => {
    seed([summary()], { parent: parentTurns });
    expect(await sendAsSideChat(summary(), "/btw why is CI red?", true)).toBe("asked");
    expect(extras.startSideChat).toHaveBeenCalledWith("parent", "t1", "why is CI red?");
  });

  it("leaves the person where they went when the side chat starts late", async () => {
    seed([summary(), summary({ thread_id: "other", title: "Another thread" })], {
      parent: parentTurns,
    });
    navigate({ kind: "thread", threadId: "parent" });
    let release: (id: string) => void = () => undefined;
    extras.startSideChat.mockImplementationOnce(
      () =>
        new Promise<string | null>((resolve) => {
          release = resolve;
        }),
    );
    const asking = sendAsSideChat(summary(), "/btw why is CI red?", true);
    // The person opens another thread while the side chat starts.
    navigate({ kind: "thread", threadId: "other" });
    release("side_new");
    expect(await asking).toBe("asked");

    expect(getState().ui.route).toEqual({ kind: "thread", threadId: "other" });
    const shown = toasts.pushToast.mock.calls.at(-1)?.[0] as {
      title: string;
      action?: { onClick: () => void };
    };
    expect(shown.title).toBe("Side chat ready");
    act(() => shown.action?.onClick());
    expect(selectedSideChat("parent")).toBe("side_new");
  });

  it("brings the thread's computer back to the front when Open is pressed after a switch", async () => {
    seed([summary()], { parent: parentTurns });
    store.setState({ ...getState(), focus: "machine_a" });
    navigate({ kind: "thread", threadId: "parent" });
    let release: (id: string) => void = () => undefined;
    extras.startSideChat.mockImplementationOnce(
      () =>
        new Promise<string | null>((resolve) => {
          release = resolve;
        }),
    );
    const asking = sendAsSideChat(summary(), "/btw why is CI red?", true);
    // Another computer comes to the front while the side chat starts.
    store.setState({ ...getState(), focus: "machine_b" });
    release("side_new");
    expect(await asking).toBe("asked");

    vi.mocked(focusMachine).mockImplementationOnce((key) => {
      store.setState({ ...getState(), focus: key });
      return true;
    });
    const shown = toasts.pushToast.mock.calls.at(-1)?.[0] as {
      action?: { onClick: () => void };
    };
    act(() => shown.action?.onClick());
    expect(focusMachine).toHaveBeenCalledWith("machine_a");
    expect(getState().focus).toBe("machine_a");
    expect(selectedSideChat("parent")).toBe("side_new");
    expect(getState().ui.layout.panelTab).toBe("side-chat");
  });

  it("opens the ask dialog for a bare /side", async () => {
    const seen: Array<string | null> = [];
    render(<AskProbe seen={seen} />);
    seed([summary()], { parent: parentTurns });
    expect(await sendAsSideChat(summary(), "/side", true)).toBe("asked");
    await vi.waitFor(() => expect(seen.at(-1)).toBe("parent"));
  });

  it("asks before the transcript loads, leaving the turn to the daemon", async () => {
    seed([summary()], {});
    expect(await sendAsSideChat(summary(), "/btw why is CI red?", true)).toBe("asked");
    expect(extras.startSideChat).toHaveBeenCalledWith("parent", null, "why is CI red?");
  });

  it("keeps the text when the loaded transcript has no finished turn", async () => {
    seed([summary()], {
      parent: [
        turn("cue:a", [say("u1", "go", "user")], { forkTurnId: "t1" }),
        turn("t1", [], { status: "running" }),
      ],
    });
    expect(await sendAsSideChat(summary(), "/btw why?", true)).toBe("kept");
    expect(extras.startSideChat).not.toHaveBeenCalled();
  });

  it("keeps the text and says why inside a side chat, never sending the command", async () => {
    const side = summary({ thread_id: "side_1", side_chat_of: "parent" });
    seed([summary(), side], { parent: parentTurns, side_1: parentTurns });
    expect(await sendAsSideChat(side, "/btw deeper?", true)).toBe("kept");
    expect(extras.startSideChat).not.toHaveBeenCalled();
    expect(toasts.pushToast).toHaveBeenLastCalledWith(
      expect.objectContaining({ title: expect.stringContaining("can't start another") }),
    );
  });

  it("keeps the text and says why on a daemon without side chats", async () => {
    seed([summary()], { parent: parentTurns });
    expect(await sendAsSideChat(summary(), "/btw why?", false)).toBe("kept");
    expect(extras.startSideChat).not.toHaveBeenCalled();
    expect(toasts.pushToast).toHaveBeenLastCalledWith(
      expect.objectContaining({ title: expect.stringContaining("Update rein") }),
    );
  });

  it("keeps the text when the daemon refuses", async () => {
    extras.startSideChat.mockResolvedValueOnce(null);
    seed([summary()], { parent: parentTurns });
    expect(await sendAsSideChat(summary(), "/btw why?", true)).toBe("kept");
  });
});

describe("Ask a side question from another thread's menu", () => {
  it("opens the parent thread with its Side chat tab on the new side chat", async () => {
    const parent = summary();
    const other = summary({ thread_id: "other", title: "Another thread" });
    seed([parent, other], { parent: parentTurns, other: [] });
    // The person is reading `other` and right-clicks `parent` in the sidebar.
    const state = getState();
    store.setState({
      ...state,
      ui: {
        ...state.ui,
        route: { kind: "thread", threadId: "other" },
        selectedThreadId: "other",
        layout: { ...state.ui.layout, panelOpen: false },
      },
    });
    render(<ThreadExtrasDialogs />);
    openSideChatAsk("parent");

    fireEvent.change(await screen.findByRole("textbox", { name: "Ask" }), {
      target: { value: "why is CI red?" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Ask" }));

    await vi.waitFor(() =>
      expect(getState().ui.route).toEqual({ kind: "thread", threadId: "parent" }),
    );
    expect(getState().ui.selectedThreadId).toBe("parent");
    expect(getState().ui.layout.panelOpen).toBe(true);
    expect(getState().ui.layout.panelTab).toBe("side-chat");
    expect(selectedSideChat("parent")).toBe("side_new");
  });
  it("brings the thread's computer back to the front when Open is pressed after a switch", async () => {
    seed([summary()], { parent: parentTurns });
    store.setState({ ...getState(), focus: "machine_a" });
    navigate({ kind: "thread", threadId: "parent" });
    let release: (id: string) => void = () => undefined;
    extras.startSideChat.mockImplementationOnce(
      () =>
        new Promise<string | null>((resolve) => {
          release = resolve;
        }),
    );
    render(<ThreadExtrasDialogs />);
    openSideChatAsk("parent");
    fireEvent.change(await screen.findByRole("textbox", { name: "Ask" }), {
      target: { value: "why is CI red?" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Ask" }));
    await vi.waitFor(() => expect(extras.startSideChat).toHaveBeenCalled());
    // Another computer comes to the front while the side chat starts.
    store.setState({ ...getState(), focus: "machine_b" });
    await act(async () => release("side_new"));

    vi.mocked(focusMachine).mockImplementationOnce((key) => {
      store.setState({ ...getState(), focus: key });
      return true;
    });
    const shown = toasts.pushToast.mock.calls.at(-1)?.[0] as {
      action?: { onClick: () => void };
    };
    act(() => shown.action?.onClick());
    expect(focusMachine).toHaveBeenCalledWith("machine_a");
    expect(getState().focus).toBe("machine_a");
    expect(selectedSideChat("parent")).toBe("side_new");
    expect(getState().ui.layout.panelTab).toBe("side-chat");
  });
});

describe("a side chat that needs the person", () => {
  const approval: TurnItem = {
    kind: "approval",
    itemId: "ap1",
    approvalId: "approval_1",
    approvalKind: "command",
    prompt: "bun test",
    options: [],
  } as TurnItem;

  function seedWaiting() {
    const parent = summary();
    const older = summary({
      thread_id: "side_0",
      title: "older question",
      side_chat_of: "parent",
      forked_from: { thread_id: "parent", turn_id: "t1" },
      agent_state: "awaiting_approval",
      created_at: "2026-01-01T10:01:00.000Z",
    } as Partial<ThreadSummary>);
    const newer = summary({
      thread_id: "side_1",
      title: "newer question",
      side_chat_of: "parent",
      forked_from: { thread_id: "parent", turn_id: "t1" },
      created_at: "2026-01-01T10:02:00.000Z",
    } as Partial<ThreadSummary>);
    seed([parent, older, newer], {
      parent: parentTurns,
      side_0: [
        ...parentTurns,
        turn("cue:q", [say("q1", "older question", "user")], { forkTurnId: "t9" }),
        turn("t9", [approval, { kind: "limit", itemId: "l1", resetAt: null, autoResume: false }], {
          status: "running",
        }),
      ],
      side_1: parentTurns,
    });
    return parent;
  }

  it("shows its approval card, without the open thread's chords, and its limit notice", () => {
    const parent = seedWaiting();
    selectSideChat("parent", "side_0");
    render(<SideChatPanel thread={parent} />);
    const card = screen.getByRole("region", { name: "Approval request" });
    expect(card.textContent).toContain("bun test");
    expect(screen.getByRole("button", { name: /^Approve/ })).toBeTruthy();
    expect(card.querySelector("kbd")).toBeNull();
    expect(screen.getByText("Usage limit hit.")).toBeTruthy();
  });

  it("opens from a notification in its parent's Side chat tab, and counts as on screen there", () => {
    seedWaiting();
    openThreadOrSideChat("side_0");
    expect(getState().ui.route).toEqual({ kind: "thread", threadId: "parent" });
    expect(getState().ui.layout.panelTab).toBe("side-chat");
    expect(visibleSideChat()).toBe("side_0");

    const state = getState();
    store.setState({
      ...state,
      ui: { ...state.ui, layout: { ...state.ui.layout, panelTab: "changes" } },
    });
    expect(visibleSideChat()).toBeNull();

    openThreadOrSideChat("parent");
    expect(getState().ui.route).toEqual({ kind: "thread", threadId: "parent" });
  });

  describe("in a desktop window too narrow for the panel", () => {
    const wide = window.innerWidth;
    function resize(width: number) {
      Object.defineProperty(window, "innerWidth", { configurable: true, value: width });
    }
    afterEach(() => resize(wide));

    it("does not count as on screen while the shell has no room to render the panel", () => {
      seedWaiting();
      openThreadOrSideChat("side_0");
      expect(visibleSideChat()).toBe("side_0");
      // 800 px: even with the sidebar closed, a 400 px panel leaves main under 560 px.
      resize(800);
      expect(getState().ui.layout.panelOpen).toBe(true);
      expect(getState().ui.layout.panelTab).toBe("side-chat");
      expect(visibleSideChat()).toBeNull();
    });

    it("opens the side chat as its own thread", () => {
      seedWaiting();
      resize(800);
      openThreadOrSideChat("side_0");
      expect(getState().ui.route).toEqual({ kind: "thread", threadId: "side_0" });
      expect(visibleSideChat()).toBeNull();
    });
  });
});
