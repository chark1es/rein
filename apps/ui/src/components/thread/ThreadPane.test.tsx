// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { PANE_NAMESPACES } from "@/components/shell/lazyPanes";
import type { ComputerMove } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";

const mock = vi.hoisted(() => {
  const summary = {
    thread_id: "thread_ui",
    computer_move: undefined as ComputerMove | undefined,
    parent_thread_id: null,
    host: "host_ui",
    harness: "claude_code",
    title: "A thread",
    workspace_path: "~/code",
    model: "claude-sonnet-4-5",
    tab: "working",
    placed_by_user: false,
    pinned: false,
    snoozed_until: null,
    last_activity: "2026-01-01T00:00:00.000Z",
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
    ttft_ms: null,
    context_window: null,
    context_fill_percent: null,
    needs_attention: false,
    unread: false,
    // Unset: a daemon older than ADR-056, which sends no section.
    section: undefined as "active" | undefined,
    resume_at: null,
    rewind: "handoff",
    file_rewind: false,
    limit: null,
  };
  const state = {
    threads: { thread_ui: summary },
    queues: {},
    hosts: { host_ui: { online: true, name: "atlas" } },
    logs: {
      thread_ui: { turns: [], pending: [], loaded: true, loading: false, approvals: {} },
    },
    threadErrors: {},
    pendingActions: {},
    connection: { status: "online" },
    lastSyncAt: null,
    ui: {
      focusComposerNonce: 0,
      newThreadOpen: false,
      composerRestores: [],
      layout: { terminalOpen: false, view: "thread" as const },
    },
  };
  return {
    state,
    ensureThread: vi.fn(),
    interruptThread: vi.fn(),
    navigate: vi.fn(),
    requestComposerFocus: vi.fn(),
    retryThread: vi.fn(),
    setPanelTab: vi.fn(),
    toggleTerminal: vi.fn(),
    toggleView: vi.fn(),
    openNewThread: vi.fn(),
    openInIde: vi.fn(),
    openThread: vi.fn(),
    sendMessage: vi.fn(),
    visitThread: vi.fn(),
  };
});

const paneClient = vi.hoisted(() => ({
  localServers: false,
  devices: null,
  onDevicesChanged: () => () => undefined,
  onReady: () => () => undefined,
  request: () => new Promise(() => undefined),
}));

vi.mock("@/lib/store/appStore", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/store/appStore")>()),
  useApp: (selector: (state: unknown) => unknown) => selector(mock.state),
  getState: () => mock.state,
  PREVIEW_EVENT: "rein:preview",
  ensureThread: mock.ensureThread,
  interruptThread: mock.interruptThread,
  navigate: mock.navigate,
  requestComposerFocus: mock.requestComposerFocus,
  retryThread: mock.retryThread,
  setPanelTab: mock.setPanelTab,
  toggleTerminal: mock.toggleTerminal,
  toggleView: mock.toggleView,
  openNewThread: mock.openNewThread,
  openInIde: mock.openInIde,
  openThread: mock.openThread,
  sendMessage: mock.sendMessage,
  visitThread: mock.visitThread,
  rewindRefusal: () => null,
  filesRewindAvailable: () => false,
  // The phone sheet asks the computer for the thread's dev servers (ADR-158).
  onClientChange: () => () => undefined,
  restartContinueSupported: () => false,
  continueThread: vi.fn(async () => true),
  planRewind: vi.fn(async () => ({
    method: "handoff",
    files_enabled: false,
    files_available: false,
    left_alone: [],
  })),
  rewindThread: vi.fn(),
  consumeComposerRestore: vi.fn(),
  editQueuedMessage: async () => true,
  setUi: () => undefined,
  // The workspace is never read; the phone sheet only asks for the thread's
  // dev servers (ADR-158), which this client never answers.
  // One client, as the app keeps; without the device hub (ADR-153).
  getClient: () => paneClient,
}));

const layout = vi.hoisted(() => ({ phone: true }));

vi.mock("@/hooks/use-media-query", () => ({
  useIsPhone: () => layout.phone,
}));

vi.mock("@/features/attachments/use-attachments", () => ({
  useAttachmentDrafts: () => ({
    attachments: [],
    tasks: [],
    uploading: false,
    failed: false,
    blockedReason: null,
    inputRef: { current: null },
    addFiles: () => undefined,
    addPastedText: () => false,
    openPicker: () => undefined,
    onInputChange: () => undefined,
    remove: () => undefined,
    retry: () => undefined,
    clear: () => undefined,
    restore: () => undefined,
  }),
  useAttachShortcut: () => undefined,
}));

vi.mock("@/features/proxy/proxyStore", () => ({
  useProxyCatalog: () => undefined,
  useProxy: () => undefined,
  proxyOverrideFor: () => null,
  proxyModelsFor: () => [],
  useProxyModels: () => () => [],
}));

vi.mock("@/features/subagents/DelegateDialog", () => ({
  DelegateDialog: () => null,
}));

vi.mock("@/features/subagents/subagentStore", () => ({
  loadSubagents: vi.fn(async () => undefined),
  openDelegate: vi.fn(),
  useSubagentCount: () => ({ total: 0, waiting: 0 }),
  useSubagentViews: () => [],
  useSubagentRows: () => ({ rows: [], active: [], finished: [], waiting: 0, total: 0 }),
  useNow: () => Date.now(),
  focusSubagent: vi.fn(),
  clearSubagentFocus: vi.fn(),
  cancelSubagent: vi.fn(),
  stopNativeSubagent: vi.fn(),
  stopNestedSubagent: vi.fn(),
  useSubagentStore: (selector: (state: unknown) => unknown) =>
    selector({ byThread: {}, focus: null, focusTranscript: false, cancelling: null }),
  useApprovalAsker: () => undefined,
  approvalPromptText: (approval: { prompt: string }) => approval.prompt,
}));

vi.mock("@/components/panel/usePanelChanges", () => ({
  usePanelChanges: () => ({
    changes: { files: [] },
    turns: [],
    added: 0,
    removed: 0,
    error: null,
    loading: false,
    diffs: {},
    diffsLoading: false,
  }),
}));

// The header holds dialogs open in its own state; one switch stands for them.
vi.mock("./ThreadHeader", async () => {
  const { useState } = await import("react");
  return {
    ThreadHeader: () => {
      const [asking, setAsking] = useState(false);
      return (
        <button type="button" aria-pressed={asking} onClick={() => setAsking(true)}>
          header question
        </button>
      );
    },
  };
});
vi.mock("./ThreadStream", () => ({
  ThreadStream: () => null,
  ThreadStreamSkeleton: () => null,
}));
vi.mock("./ApprovalCard", () => ({ ApprovalCard: () => null }));
vi.mock("./PhoneApproval", () => ({
  PhoneApprovalSheet: ({ approval }: { approval: { approvalId: string } }) => (
    <p>sheet for {approval.approvalId}</p>
  ),
  PhoneApprovalSummary: () => null,
}));
vi.mock("./PhoneApprovalSummary", () => ({
  PhoneApprovalSummary: ({ onReview }: { onReview: () => void }) => (
    <button type="button" onClick={onReview}>
      Review
    </button>
  ),
}));
vi.mock("@/components/shell/lazyPanes", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/components/shell/lazyPanes")>()),
  TerminalPanel: ({ threadId, hidden }: { threadId: string; hidden?: boolean }) => (
    <div data-testid="terminal" data-thread={threadId} data-hidden={hidden ?? false} />
  ),
}));
vi.mock("@/features/usage/AutoResumeCard", () => ({ AutoResumeCards: () => null }));
vi.mock("@/features/usage/UsageFooter", () => ({
  UsageFooter: () => <div className="q-usage-foot" />,
}));
vi.mock("./ThreadContextBar", () => ({ ThreadContextBar: () => <div className="q-ctx-foot" /> }));

import { noteRepaired } from "@/features/threads/repaired";
import { ThreadPane } from "./ThreadPane";

// The screen's own production preload list, not a hand-written superset.
await ensureNamespaces(PANE_NAMESPACES.threadPane);

function composer(): HTMLTextAreaElement {
  return screen.getByRole("textbox") as HTMLTextAreaElement;
}

function typeInto(value: string): void {
  const input = composer();
  fireEvent.change(input, { target: { value } });
  input.setSelectionRange(value.length, value.length);
  fireEvent.select(input);
}

beforeEach(() => {
  window.localStorage.clear();
  mock.setPanelTab.mockReset();
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

describe("a conversation that was repaired (ADR-302)", () => {
  const line = () =>
    screen.queryByText(/takes messages again after the next start of rein on atlas/);
  const run = (daemonBootId: string | undefined) => Object.assign(mock.state, { daemonBootId });
  afterEach(() => {
    run(undefined);
  });

  it("says over the message box that it takes messages after the next start", () => {
    run("first");
    const { unmount } = render(<ThreadPane threadId="thread_ui" />);
    expect(line()).toBeNull();
    act(() => noteRepaired("first", "thread_ui"));
    expect(line()).not.toBeNull();
    // What is typed is kept there as ever.
    expect(composer()).toBeTruthy();
    unmount();
    // rein started again on that computer: it is a thread like any other.
    run("second");
    render(<ThreadPane threadId="thread_ui" />);
    expect(line()).toBeNull();
  });
});

describe("ThreadPane move ownership", () => {
  const original = mock.state.threads.thread_ui;
  afterEach(() => {
    mock.state.threads.thread_ui = original;
  });
  it("replaces the phone reply box with its reason only while the source is closed", () => {
    // The store replaces a summary that changed, never edits it in place; the
    // compiled pane (ADR-215) redraws for a new summary.
    const show = (computer_move: ComputerMove) => {
      mock.state.threads.thread_ui = { ...original, computer_move };
    };
    const move: ComputerMove = {
      id: "a",
      computer: "studio",
      name: "Studio",
      project_id: "api",
      phase: { state: "pending" },
    };
    show(move);
    const { rerender } = render(<ThreadPane threadId="thread_ui" />);
    expect(composer()).toBeTruthy();
    show({ ...move, phase: { state: "departing" } });
    rerender(<ThreadPane threadId="thread_ui" />);
    expect(screen.queryByRole("textbox")).toBeNull();
    expect(screen.getByText("Moving to Studio…")).toBeTruthy();
    show({ ...move, phase: { state: "failed", reason: "harness_missing" } });
    rerender(<ThreadPane threadId="thread_ui" />);
    expect(composer()).toBeTruthy();
    expect(screen.getByText(/Claude Code isn’t installed on Studio/)).toBeTruthy();
  });
});

describe("ThreadPane's terminal", () => {
  const original = mock.state;
  afterEach(() => {
    mock.state.threads = original.threads;
    mock.state.ui = { ...mock.state.ui, layout: { terminalOpen: false, view: "thread" } };
  });

  it("stays mounted for the thread it was opened on, and for no other", () => {
    const other = { ...mock.state.threads.thread_ui, thread_id: "thread_b" };
    Object.assign(mock.state.threads, { thread_b: other });
    Object.assign(mock.state.logs, { thread_b: mock.state.logs.thread_ui });
    const terminal = (open: boolean) => {
      mock.state.ui = { ...mock.state.ui, layout: { terminalOpen: open, view: "thread" } };
    };
    terminal(true);
    const { rerender } = render(<ThreadPane threadId="thread_ui" />);
    expect(screen.getByTestId("terminal").dataset.hidden).toBe("false");
    // Closed: kept, so its screen is still there when it opens again.
    terminal(false);
    rerender(<ThreadPane threadId="thread_ui" />);
    expect(screen.getByTestId("terminal").dataset.hidden).toBe("true");
    // Another thread, and back: nobody opened a terminal there.
    rerender(<ThreadPane threadId="thread_b" />);
    expect(screen.queryByTestId("terminal")).toBeNull();
    rerender(<ThreadPane threadId="thread_ui" />);
    expect(screen.queryByTestId("terminal")).toBeNull();
    terminal(true);
    rerender(<ThreadPane threadId="thread_b" />);
    expect(screen.getByTestId("terminal").dataset.thread).toBe("thread_b");
  });
});

describe("ThreadPane phone / commands", () => {
  it("opens the phone sheet on the Changes segment from the composer", async () => {
    render(<ThreadPane threadId="thread_ui" />);

    typeInto("/chan");
    await waitFor(() => expect(screen.getByRole("option", { name: /Open changes/ })).toBeTruthy());
    const input = composer();
    const focus = vi.spyOn(input, "focus");
    fireEvent.keyDown(input, { key: "Enter" });

    const dialog = // The sheet's code loads on first open.
      await screen.findByRole("dialog", { name: "Thread panel" }, { timeout: 10_000 });
    expect(dialog).toBeTruthy();
    // The sheet is modal: focus moves into it, so typing no longer edits the
    // draft behind it.
    await waitFor(() => expect(document.activeElement).toBe(dialog));
    await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
    // The sheet owns the interaction; the composer must not steal focus back.
    expect(focus).not.toHaveBeenCalled();
    await waitFor(() =>
      expect(screen.getByRole("tab", { name: /Changes/ }).getAttribute("aria-selected")).toBe(
        "true",
      ),
    );
    expect(mock.setPanelTab).not.toHaveBeenCalled();
  });

  it("switches the open sheet to the Subagents segment", async () => {
    render(<ThreadPane threadId="thread_ui" />);

    typeInto("/chan");
    await waitFor(() => expect(screen.getByRole("option", { name: /Open changes/ })).toBeTruthy());
    fireEvent.keyDown(composer(), { key: "Enter" });
    // The sheet's code loads on first open.
    await screen.findByRole("dialog", { name: "Thread panel" }, { timeout: 10_000 });

    typeInto("/sub");
    await waitFor(() =>
      expect(screen.getByRole("option", { name: /Open subagents/ })).toBeTruthy(),
    );
    fireEvent.keyDown(composer(), { key: "Enter" });

    await waitFor(() =>
      expect(screen.getByRole("tab", { name: /Subagents/ }).getAttribute("aria-selected")).toBe(
        "true",
      ),
    );
    expect(mock.setPanelTab).not.toHaveBeenCalled();
  });
});

describe("ThreadPane, when what was asked about is no longer in front", () => {
  const { thread_ui: loaded } = mock.state.logs;
  const { thread_ui: first } = mock.state.threads;
  afterEach(() => {
    mock.state.logs = { thread_ui: loaded };
    mock.state.threads = { thread_ui: first };
  });

  it("starts the next thread's header with nothing open from the last one", () => {
    const threads = mock.state.threads as Record<string, typeof first>;
    const logs = mock.state.logs as Record<string, typeof loaded>;
    threads.thread_two = { ...first, thread_id: "thread_two" };
    logs.thread_two = loaded;
    const header = () => screen.getByRole("button", { name: "header question" });
    const { rerender } = render(<ThreadPane threadId="thread_ui" />);
    fireEvent.click(header());
    expect(header().getAttribute("aria-pressed")).toBe("true");
    rerender(<ThreadPane threadId="thread_two" />);
    expect(header().getAttribute("aria-pressed")).toBe("false");
  });

  it("never turns the phone's approval sheet into the next approval", async () => {
    const approval = (approvalId: string) => ({
      kind: "approval",
      itemId: `approval:${approvalId}`,
      approvalId,
      approvalKind: "command",
      prompt: "rm -rf build",
      options: [],
    });
    const show = (approvals: Record<string, { status: string }>) => {
      mock.state.logs = {
        thread_ui: {
          ...loaded,
          turns: [{ id: "t1", status: "running", items: [approval("a1"), approval("a2")] }],
          approvals,
        },
      } as unknown as typeof mock.state.logs;
    };
    show({});
    const { rerender } = render(<ThreadPane threadId="thread_ui" />);
    fireEvent.click(await screen.findByRole("button", { name: "Review" }));
    expect(await screen.findByText("sheet for a1")).toBeTruthy();
    // Another device answers it while the finger is over Approve.
    show({ a1: { status: "resolved" } });
    rerender(<ThreadPane threadId="thread_ui" />);
    expect(screen.queryByText(/sheet for/)).toBeNull();
  });
});

describe("ThreadPane visits", () => {
  const spies: { mockRestore: () => void }[] = [];
  afterEach(() => {
    mock.state.threads.thread_ui.unread = false;
    mock.state.threads.thread_ui.section = undefined;
    mock.visitThread.mockReset();
    for (const spy of spies.splice(0)) spy.mockRestore();
  });

  it("records a visit while an unread thread is open, as T3 keeps it seen", () => {
    // Visits are ADR-056's: only a daemon that sends sections records them.
    mock.state.threads.thread_ui.section = "active";
    mock.state.threads.thread_ui.unread = true;
    render(<ThreadPane threadId="thread_ui" />);
    expect(mock.visitThread).toHaveBeenCalledWith("thread_ui");
  });

  it("sends nothing for a thread that is already read", () => {
    render(<ThreadPane threadId="thread_ui" />);
    expect(mock.visitThread).not.toHaveBeenCalled();
  });

  it("leaves a thread unread while its window is not focused, and visits it on focus", () => {
    let focused = false;
    spies.push(vi.spyOn(document, "hasFocus").mockImplementation(() => focused));
    mock.state.threads.thread_ui.section = "active";
    mock.state.threads.thread_ui.unread = true;
    render(<ThreadPane threadId="thread_ui" />);
    // A turn finished in a window behind another app: every device keeps it unread.
    expect(mock.visitThread).not.toHaveBeenCalled();

    focused = true;
    act(() => {
      window.dispatchEvent(new Event("focus"));
    });
    expect(mock.visitThread).toHaveBeenCalledTimes(1);
    expect(mock.visitThread).toHaveBeenCalledWith("thread_ui");
  });

  it("leaves a thread unread while its page is hidden, and visits it when shown", () => {
    let visibility: DocumentVisibilityState = "hidden";
    spies.push(vi.spyOn(document, "hasFocus").mockReturnValue(true));
    spies.push(vi.spyOn(document, "visibilityState", "get").mockImplementation(() => visibility));
    mock.state.threads.thread_ui.section = "active";
    mock.state.threads.thread_ui.unread = true;
    render(<ThreadPane threadId="thread_ui" />);
    expect(mock.visitThread).not.toHaveBeenCalled();

    visibility = "visible";
    act(() => {
      document.dispatchEvent(new Event("visibilitychange"));
    });
    expect(mock.visitThread).toHaveBeenCalledTimes(1);
  });
});

describe("ThreadPane before the thread is known", () => {
  it("draws the header as bars, not a Connecting sentence", () => {
    render(<ThreadPane threadId="th_not_yet_known" />);
    const main = screen.getByRole("main", { name: "Loading thread" });
    expect(main.getAttribute("aria-busy")).toBeNull();
    expect(main.textContent).not.toMatch(/Connecting/);
    expect(main.querySelector(".q-th-state.q-skel-wait [data-slot='skeleton']")).not.toBeNull();
  });
});

describe("ThreadPane footer under the composer", () => {
  afterEach(() => {
    layout.phone = true;
  });

  it("is one row on the desktop, the stats inside the where-it-runs row", () => {
    // The desktop dock used to add the usage stats as a second row under the
    // context bar; ThreadContextBar now carries both.
    layout.phone = false;
    const { container } = render(<ThreadPane threadId="thread_ui" />);
    expect(container.querySelectorAll(".q-dock .q-ctx-foot")).toHaveLength(1);
    expect(container.querySelector(".q-dock .q-usage-foot")).toBeNull();
  });

  it("is the one usage row on the phone", () => {
    const { container } = render(<ThreadPane threadId="thread_ui" />);
    expect(container.querySelectorAll(".q-dock .q-usage-foot")).toHaveLength(1);
    expect(container.querySelector(".q-dock .q-ctx-foot")).toBeNull();
  });
});

describe("ThreadPane when the thread could not be loaded", () => {
  const summary = mock.state.threads.thread_ui;
  const log = mock.state.logs.thread_ui;
  afterEach(() => {
    mock.state.threads.thread_ui = summary;
    mock.state.logs.thread_ui = log;
    mock.state.threadErrors = {};
    mock.interruptThread.mockReset();
  });

  it("offers Stop beside Retry while a turn still runs, since no composer is drawn", () => {
    mock.state.threads.thread_ui = {
      ...summary,
      agent_state: "thinking",
      active_turn_id: "turn_running",
    } as typeof summary;
    mock.state.logs.thread_ui = { ...log, loaded: false, loading: false };
    (mock.state.threadErrors as Record<string, unknown>) = {
      thread_ui: { code: "timeout", message: "The computer did not answer." },
    };
    render(<ThreadPane threadId="thread_ui" />);
    expect(screen.queryByRole("textbox")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Stop" }));
    expect(mock.interruptThread).toHaveBeenCalledWith("thread_ui");
  });

  it("offers no Stop when nothing runs", () => {
    mock.state.logs.thread_ui = { ...log, loaded: false, loading: false };
    (mock.state.threadErrors as Record<string, unknown>) = {
      thread_ui: { code: "timeout", message: "The computer did not answer." },
    };
    render(<ThreadPane threadId="thread_ui" />);
    expect(screen.getByRole("button", { name: "Retry" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Stop" })).toBeNull();
  });
});
