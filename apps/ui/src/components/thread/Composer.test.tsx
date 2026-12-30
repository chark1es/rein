// @vitest-environment jsdom

import {
  act,
  cleanup,
  createEvent,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { StrictMode, useLayoutEffect } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { RECONNECT_GRACE_MS, resetPendingSends } from "@/features/attachments/pendingSends";
import { threadTrayKey } from "@/features/attachments/persistence";
import type { Attachment, MessageRole, ThreadSummary } from "@/gen";
import type { StreamTurn, ThreadLog, TurnItem } from "@/lib/store/projection";
import { noteRefusedSend, resetRefusedSendsForTests } from "@/lib/store/refusedSends";

const mock = vi.hoisted(() => {
  const restoredAttachments: {
    id: string;
    name: string;
    mime: string;
    size: number;
    local_path: string;
  }[] = [];
  const restoreAttachments = vi.fn((attachments: typeof restoredAttachments) => {
    restoredAttachments.push(...attachments);
  });
  const clearTray = vi.fn(() => undefined);
  const addFiles = vi.fn();
  const refuseFiles = vi.fn();
  /** Each tray `discard` records the tray it was bound to and the item ids. */
  const discarded: { threadId: string; keys: readonly string[] }[] = [];
  /**
   * What `prepareSubmit` answers: the tray's items, or null for a gone file.
   * `hold`, when set, keeps the check out until the test resolves it.
   */
  const prepare = {
    gone: false,
    calls: [] as string[],
    hold: null as Promise<void> | null,
  };
  /**
   * Files still in the tray but not done: uploading or failed tasks, and the
   * reason the tray then gives for blocking a send.
   */
  const tray = {
    pending: [] as { key: string; phase: "uploading" | "failed"; name: string }[],
    blockedReason: null as string | null,
  };
  const state: {
    connection: { status: string; downSince?: number };
    hosts: Record<string, { online: boolean; name: string }>;
    logs: Record<string, unknown>;
    queues: Record<string, { queued: unknown[]; total: number; revision: number }>;
    /** The model picker reads other threads' reported models. */
    threads: Record<string, unknown>;
    ui: {
      focusComposerNonce: number;
      newThreadOpen: boolean;
      phone: boolean;
      layout: { terminalOpen: boolean; view: "thread" | "ide" };
      composerRestores: {
        threadId: string;
        token: number;
        prompt: string;
        attachments: unknown[];
      }[];
    };
  } = {
    connection: { status: "online" },
    hosts: { host_ui: { online: true, name: "atlas" } },
    logs: {},
    queues: {},
    threads: {},
    ui: {
      focusComposerNonce: 0,
      newThreadOpen: false,
      phone: false,
      layout: { terminalOpen: false, view: "thread" },
      composerRestores: [],
    },
  };
  return {
    state,
    /** Told when `state` changes, as the store's subscribers are. */
    storeListeners: new Set<() => void>(),
    /** The computer in front. */
    front: { key: null as string | null },
    restoredAttachments,
    clearTray,
    sendMessage:
      vi.fn<
        (
          threadId: string,
          text: string,
          attachments: unknown[],
          options?: { steer?: boolean; inBox?: () => boolean; queuedAs?: (id: string) => void },
        ) => Promise<"sent" | "queued" | "unclear" | "failed" | "kept">
      >(),
    editQueuedMessage: vi.fn(async (): Promise<unknown> => true),
    interruptThread: vi.fn(),
    forceStopTurn: vi.fn(),
    toggleTerminal: vi.fn(),
    toggleView: vi.fn(),
    setPanelTab: vi.fn(),
    openNewThread: vi.fn(),
    consumeComposerRestore: vi.fn(),
    toastAddedToDraft: vi.fn(),
    pushToast: vi.fn(),
    openThread: vi.fn(),
    restoreAttachments,
    addFiles,
    refuseFiles,
    discarded,
    prepare,
    tray,
    loadEarlierUntil: vi.fn(async (_threadId: string) => undefined),
    /** What the daemon answers a request other than a file listing. */
    request: vi.fn(async (_request: { type: string }): Promise<unknown> => {
      throw new Error("Tests inject a workspace file lister.");
    }),
    attachments: (
      threadId: string,
      options?: { accepts?: boolean; enabled: boolean; disabledReason: string | null },
    ) => ({
      attachments: restoredAttachments,
      tasks: restoredAttachments
        .map((attachment, index) => ({
          key: `restored-${index}`,
          file: { name: attachment.name, size: attachment.size },
          snapshot: {
            phase: "done",
            totalBytes: attachment.size,
            sentBytes: attachment.size,
            blob: { ...attachment, created_at: "", has_thumbnail: false },
          },
          failure: null,
          invalid: null,
          previewUrl: null,
          restored: attachment,
        }))
        .concat(
          tray.pending.map((task) => ({
            key: task.key,
            file: { name: task.name, size: 400_000 },
            snapshot: {
              phase: task.phase === "uploading" ? "uploading" : "failed",
              totalBytes: 400_000,
              sentBytes: task.phase === "uploading" ? 100_000 : 0,
              blob: null,
            },
            failure: task.phase === "failed" ? "The file is empty." : null,
            invalid: null,
            previewUrl: null,
            restored: null,
          })) as never[],
        ),
      uploading: tray.pending.some((task) => task.phase === "uploading"),
      failed: tray.pending.some((task) => task.phase === "failed"),
      blockedReason: tray.blockedReason,
      sendBlockedReason:
        tray.blockedReason ??
        (options && !options.enabled && restoredAttachments.length + tray.pending.length > 0
          ? options.disabledReason
          : null),
      checking: false,
      accepts: options?.accepts ?? true,
      refuseFiles,
      inputRef: { current: null },
      addFiles,
      addPastedText: () => false,
      openPicker: () => undefined,
      onInputChange: () => undefined,
      remove: () => undefined,
      retry: () => undefined,
      clear: clearTray,
      prepareSubmit: async ({ signal }: { signal?: AbortSignal } = {}) => {
        prepare.calls.push(threadId);
        const items = [...restoredAttachments];
        const aborted = new Promise<void>((resolve) =>
          signal?.addEventListener("abort", () => resolve()),
        );
        if (prepare.hold) await Promise.race([prepare.hold, aborted]);
        return prepare.gone || signal?.aborted
          ? null
          : { keys: items.map((_, index) => `restored-${index}`), attachments: items };
      },
      discard: (keys: readonly string[]) => {
        discarded.push({ threadId, keys });
      },
      restore: restoreAttachments,
    }),
  };
});

vi.mock("@/lib/store/appStore", () => ({
  useApp: (selector: (state: unknown) => unknown) => selector(mock.state),
  getState: () => mock.state,
  onClientChange: () => () => undefined,
  sendMessage: mock.sendMessage,
  editQueuedMessage: mock.editQueuedMessage,
  loadEarlierUntil: mock.loadEarlierUntil,
  setUi: () => undefined,
  interruptThread: mock.interruptThread,
  forceStopTurn: mock.forceStopTurn,
  toggleTerminal: mock.toggleTerminal,
  toggleView: mock.toggleView,
  setPanelTab: mock.setPanelTab,
  openNewThread: mock.openNewThread,
  consumeComposerRestore: mock.consumeComposerRestore,
  toastAddedToDraft: mock.toastAddedToDraft,
  pushToast: mock.pushToast,
  openThread: mock.openThread,
  getClient: () => ({
    request: mock.request,
    onStatus: () => () => undefined,
    getSnapshot: () => ({ status: "online" }),
  }),
  threadTarget: (threadId: string) => ({
    key: mock.front.key,
    threadId,
    client: {
      request: mock.request,
      onStatus: () => () => undefined,
      getSnapshot: () => ({ status: "online" }),
    },
  }),
  sliceFor: () => mock.state,
  clientItemId: (id: string) => `item_client_${id}`,
  store: {
    subscribe: (listener: () => void) => {
      mock.storeListeners.add(listener);
      return () => mock.storeListeners.delete(listener);
    },
  },
}));

vi.mock("@/features/attachments/use-attachments", () => ({
  useAttachmentDrafts: (...args: Parameters<typeof mock.attachments>) => mock.attachments(...args),
  readTray: () => {
    const files = mock.restoredAttachments;
    return { keys: files.map((_, index) => `restored-${index}`), attachments: [...files] };
  },
  takeFiles: (_tray: string, keys: string[]) => {
    if (keys.length > 0) mock.clearTray();
    return { unpack: () => undefined, safe: () => undefined };
  },
  restoreAttachments: (_tray: string, files: never[]) => mock.restoreAttachments(files),
  isTrayStored: () => true,
  useAttachShortcut: () => undefined,
}));

vi.mock("@/features/proxy/proxyStore", () => ({
  useProxyCatalog: () => undefined,
  useProxy: () => undefined,
  proxyOverrideFor: () => null,
  proxyModelsFor: () => [],
  useProxyModels: () => () => [],
}));

/** Send and go to next: the planned move, and whether the thread is still open. */
const flow = vi.hoisted(() => ({
  advance: vi.fn(),
  planSendAndNext: vi.fn(),
  open: true,
}));

vi.mock("@/features/threads/flow", () => ({
  planSendAndNext: flow.planSendAndNext,
  isOpenThread: () => flow.open,
}));

vi.mock("@/hooks/use-media-query", () => ({
  useIsPhone: () => mock.state.ui.phone,
}));

/** `/btw` side chats: the real handling unless a test holds the start. */
const sideChat = vi.hoisted(() => ({ hold: null as Promise<"asked" | "kept"> | null, calls: 0 }));

vi.mock("@/features/sideChats/composerSideChat", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/features/sideChats/composerSideChat")>();
  return {
    ...actual,
    sendAsSideChat: (...args: Parameters<typeof actual.sendAsSideChat>) => {
      if (sideChat.hold && args[1].startsWith("/btw")) {
        sideChat.calls += 1;
        return sideChat.hold;
      }
      return actual.sendAsSideChat(...args);
    },
  };
});

// Dictation stands in as a button that adds spoken words after the box's text,
// the way a finished transcript lands through the button's onChange.
vi.mock("@/features/voice/DictationButton", () => ({
  DictationButton: ({
    target,
    draft,
    onChange,
    onElsewhere,
  }: {
    target: { current: HTMLTextAreaElement | null };
    draft: string | null;
    onChange: (value: string) => void;
    onElsewhere: (words: string) => void;
  }) => (
    <span>
      <button
        type="button"
        aria-label="Test dictation"
        data-draft={draft ?? ""}
        onClick={() => onChange(`${target.current?.value ?? ""} spoken words`)}
      />
      <button
        type="button"
        aria-label="Test late dictation"
        onClick={() => onElsewhere("late words")}
      />
    </span>
  ),
}));

import { PANE_NAMESPACES } from "@/components/shell/lazyPanes";
import { quoteBlock } from "@/features/composer/cite";
import { forgetDraftEdits } from "@/features/composer/draftUndo";
import { resetMenuSourceCaches } from "@/features/composer/menuSources";
import {
  clearWorkspaceFilesCache,
  type WorkspaceFileLister,
  WorkspaceFilesContext,
} from "@/features/composer/workspaceFiles";
import { resetDismissedSuggestions } from "@/features/suggestions/promptSuggestion";
import type { FileEntry, FsListing } from "@/gen";
import { setFollowUpBehavior, setMultilineEnter } from "@/lib/chatSettings";
import {
  readReferences,
  referencesKey,
  resetReferenceMemory,
  writeReferences,
} from "@/lib/composerReferences";
import {
  draftStorageKey,
  flushDrafts,
  readThreadDraft,
  writeDraftFromOutside,
  writeThreadDraft,
} from "@/lib/drafts";
import { ensureNamespaces, setLocalePreference } from "@/lib/i18n";
import { resetKeptHostsForTests, setKeptHosts } from "@/lib/keptHost";
import { pushStash, readStashes, resetStashMemory, stashKey } from "@/lib/promptStash";
import { approvalDrafts, queuedEdits } from "@/lib/sideDrafts";
import { Composer } from "./Composer";
import { resetEditSaves } from "./queuedEditSave";

// The thread loader's own production list, not a hand-written superset.
await ensureNamespaces(PANE_NAMESPACES.threadPane);

const HOST = "host_ui";
const THREAD = "thread_ui";

const summary: ThreadSummary = {
  thread_id: THREAD,
  parent_thread_id: null,
  host: HOST,
  harness: "claude_code",
  title: "A thread",
  workspace_path: "~/code",
  model: "claude-sonnet-4-5",
  runtime_mode: "approval_required",
  reasoning_efforts: [],
  reasoning_efforts_reported: false,
  models: [],
  fast: false,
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
  pending_guest_requests: 0,
  unread: false,
  resume_at: null,
  rewind: "handoff",
  file_rewind: false,
  limit: null,
  queued_count: 0,
  queue_revision: 0,
  steer: true,
};

function message(role: MessageRole, text: string): TurnItem {
  return {
    kind: "message",
    itemId: `${role}:${text}`,
    role,
    text,
    attachments: [],
    streaming: false,
  };
}

function log(prompts: string[]): ThreadLog {
  const turns: StreamTurn[] = prompts.map((text, index) => ({
    id: `turn-${index}`,
    startedAt: "2026-01-01T12:00:00.000Z",
    status: "completed",
    items: [message("user", text)],
    usage: null,
    changes: null,
  }));
  return {
    turns,
    nextSeq: 0,
    loaded: true,
    loading: false,
    approvals: {},
    pending: [],
    guestRequests: [],
    cutTurns: [],
  };
}

let rafQueue: FrameRequestCallback[] = [];

function runAnimationFrames(): void {
  act(() => {
    const queued = rafQueue;
    rafQueue = [];
    for (const callback of queued) callback(0);
  });
}

function renderComposer(overrides: Partial<ThreadSummary> = {}) {
  return render(
    <WorkspaceFilesContext.Provider value={fileLister}>
      <Composer summary={{ ...summary, ...overrides }} />
    </WorkspaceFilesContext.Provider>,
  );
}

function textarea(): HTMLTextAreaElement {
  return screen.getByRole("textbox") as HTMLTextAreaElement;
}

const WORKSPACE_FILES = [
  "README.md",
  "apps/ui/src/components/Composer.tsx",
  "apps/ui/src/lib/composerMenu.ts",
  "docs/ux.md",
  "src/with space.ts",
];

function fileEntry(path: string): FileEntry {
  return {
    name: path.split("/").pop() ?? path,
    path,
    kind: "file",
    size_bytes: 10,
    modified_at: null,
    git_status: null,
  };
}

function workspaceListing(path: string, files: string[], truncated = false): FsListing {
  return {
    workspace: "/work/repo",
    path,
    entries: path === "" ? files.map(fileEntry) : [],
    truncated,
  };
}

/** jsdom has no layout: build the box a browser would report. */
function domRect(left: number, top: number, width: number, height: number): DOMRect {
  return {
    left,
    top,
    width,
    height,
    right: left + width,
    bottom: top + height,
    x: left,
    y: top,
    toJSON: () => ({}),
  } as DOMRect;
}

/** The lister every test composer reads its workspace through. */
let fileLister: WorkspaceFileLister = async () => {
  throw new Error("No workspace file lister was stubbed.");
};

function stubWorkspaceFiles(files: string[] = WORKSPACE_FILES, truncated = false): void {
  fileLister = async ({ path }) => workspaceListing(path, files, truncated);
}

/** Type, then put the caret at the end the way a browser would. */
function typeInto(input: HTMLTextAreaElement, value: string, caret = value.length): void {
  fireEvent.change(input, { target: { value } });
  input.setSelectionRange(caret, caret);
  fireEvent.select(input);
}

function option(pattern: RegExp): HTMLElement | null {
  return screen.queryByRole("option", { name: pattern });
}

type TextareaHandlers = {
  onChange: (event: { target: HTMLTextAreaElement }) => void;
  onKeyDown: (event: {
    key: string;
    shiftKey: boolean;
    nativeEvent: { isComposing: boolean };
    currentTarget: HTMLTextAreaElement;
    preventDefault: () => void;
  }) => void;
};

/** The handlers React last rendered the textarea with. */
function textareaHandlers(element: HTMLTextAreaElement): TextareaHandlers {
  const key = Object.keys(element).find((name) => name.startsWith("__reactProps$"));
  if (!key) throw new Error("The textarea has no React props");
  return (element as unknown as Record<string, TextareaHandlers>)[key] as TextareaHandlers;
}

/**
 * Type and press a key in one batch: the key is handled before React
 * re-renders the rows for the new text. RTL's per-event `act` flush would
 * otherwise hide the stale-row race the composer has to survive in a browser.
 */
function typeAndPressInOneBatch(input: HTMLTextAreaElement, value: string, key: string): void {
  const handlers = textareaHandlers(input);
  input.value = value;
  input.setSelectionRange(value.length, value.length);
  handlers.onChange({ target: input });
  handlers.onKeyDown({
    key,
    shiftKey: false,
    nativeEvent: { isComposing: false },
    currentTarget: input,
    preventDefault: () => undefined,
  });
}

beforeEach(() => {
  flushDrafts();
  window.localStorage.clear();
  rafQueue = [];
  vi.stubGlobal("requestAnimationFrame", (callback: FrameRequestCallback) => {
    rafQueue.push(callback);
    return rafQueue.length;
  });
  mock.state.logs = {};
  mock.state.queues = {};
  mock.restoredAttachments.length = 0;
  mock.discarded.length = 0;
  mock.prepare.gone = false;
  mock.prepare.hold = null;
  mock.prepare.calls.length = 0;
  mock.tray.pending.length = 0;
  mock.tray.blockedReason = null;
  mock.state.connection = { status: "online" };
  mock.state.ui.phone = false;
  mock.state.ui.layout = { terminalOpen: false, view: "thread" };
  mock.sendMessage.mockReset();
  mock.editQueuedMessage.mockReset();
  mock.editQueuedMessage.mockResolvedValue(true);
  setFollowUpBehavior("queue");
  setMultilineEnter(false);
  mock.interruptThread.mockReset();
  mock.forceStopTurn.mockReset();
  mock.toggleTerminal.mockReset();
  mock.toggleView.mockReset();
  mock.setPanelTab.mockReset();
  mock.openNewThread.mockReset();
  mock.request.mockReset();
  mock.request.mockImplementation(async () => {
    throw new Error("Tests inject a workspace file lister.");
  });
  mock.state.threads = {};
  resetMenuSourceCaches();
  resetPendingSends();
  resetEditSaves();
  forgetDraftEdits();
  mock.loadEarlierUntil.mockReset();
  mock.loadEarlierUntil.mockResolvedValue(undefined);
  mock.front.key = null;
  resetRefusedSendsForTests();
  resetReferenceMemory();
  resetStashMemory();
  for (const { parts } of queuedEdits.all()) queuedEdits.write(parts, null);
  mock.addFiles.mockReset();
  mock.refuseFiles.mockReset();
  mock.pushToast.mockReset();
  mock.toastAddedToDraft.mockReset();
  flow.advance.mockReset();
  flow.planSendAndNext.mockReset();
  flow.planSendAndNext.mockImplementation(() => flow.advance);
  flow.open = true;
  clearWorkspaceFilesCache();
  stubWorkspaceFiles();
});

afterEach(() => {
  cleanup();
  clearWorkspaceFilesCache();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  delete (Element.prototype as unknown as Record<string, unknown>).scrollIntoView;
});

describe("a send whose files still upload", () => {
  let release: () => void;

  beforeEach(() => {
    mock.tray.pending.push({ key: "up", phase: "uploading", name: "photo.jpg" });
    mock.prepare.hold = new Promise<void>((resolve) => {
      release = resolve;
    });
    mock.sendMessage.mockResolvedValue("sent");
  });

  const composer = (overrides: Partial<ThreadSummary>) => (
    <WorkspaceFilesContext.Provider value={fileLister}>
      <Composer summary={{ ...summary, ...overrides }} />
    </WorkspaceFilesContext.Provider>
  );

  it("goes once they are up, from one press", async () => {
    renderComposer();
    typeInto(textarea(), "Look at this");
    fireEvent.keyDown(textarea(), { key: "Enter" });
    expect(screen.getByText("Sending when uploads finish")).toBeTruthy();
    // A second press is not a second send.
    fireEvent.keyDown(textarea(), { key: "Enter" });
    await settleSends();
    expect(mock.sendMessage).not.toHaveBeenCalled();

    release();
    await waitFor(() => expect(mock.sendMessage).toHaveBeenCalledTimes(1));
    expect(mock.sendMessage.mock.calls[0]?.[1]).toBe("Look at this");
    await waitFor(() => expect(textarea().value).toBe(""));
    expect(screen.queryByText("Sending when uploads finish")).toBeNull();
    expect(mock.prepare.calls).toEqual([threadTrayKey(HOST, THREAD)]);
  });

  /** The computer in the store's state goes out of reach, or comes back. */
  const connection = (status: "online" | "offline") => {
    mock.state.connection.status = status;
    act(() => {
      for (const listener of [...mock.storeListeners]) listener();
    });
  };

  /** The one notice raised, checked to name the thread. */
  const notice = () => {
    expect(mock.pushToast).toHaveBeenCalledTimes(1);
    const toast = mock.pushToast.mock.calls[0]?.[0];
    expect(toast).toMatchObject({ title: "Not sent: A thread", ttlMs: Number.POSITIVE_INFINITY });
    return toast;
  };

  it("is called off with Cancel, without a notice, keeping the draft", async () => {
    renderComposer();
    typeInto(textarea(), "Look at this");
    fireEvent.keyDown(textarea(), { key: "Enter" });
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByText("Sending when uploads finish")).toBeNull());
    expect(textarea().value).toBe("Look at this");
    expect(mock.sendMessage).not.toHaveBeenCalled();
    expect(mock.pushToast).not.toHaveBeenCalled();
  });

  it("survives a short drop, however often it comes", async () => {
    vi.useFakeTimers();
    renderComposer();
    typeInto(textarea(), "Look at this");
    fireEvent.keyDown(textarea(), { key: "Enter" });
    for (let drop = 0; drop < 3; drop += 1) {
      connection("offline");
      await act(() => vi.advanceTimersByTimeAsync(RECONNECT_GRACE_MS - 1_000));
      connection("online");
    }
    await act(() => vi.advanceTimersByTimeAsync(RECONNECT_GRACE_MS * 2));
    vi.useRealTimers();
    expect(screen.getByText("Sending when uploads finish")).toBeTruthy();
    release();
    await waitFor(() => expect(mock.sendMessage).toHaveBeenCalledTimes(1));
    expect(mock.pushToast).not.toHaveBeenCalled();
  });

  it("says so when an upload fails while another thread is open", async () => {
    const view = renderComposer();
    typeInto(textarea(), "Look at this");
    fireEvent.keyDown(textarea(), { key: "Enter" });
    view.rerender(composer({ thread_id: "thread_other", title: "Another" }));
    mock.prepare.gone = true;
    release();
    await waitFor(() => expect(mock.pushToast).toHaveBeenCalled());
    expect(notice().description).toBe("A file did not upload. Your message is kept as a draft.");
    expect(mock.sendMessage).not.toHaveBeenCalled();
    expect(readThreadDraft(HOST, THREAD)).toBe("Look at this");
  });

  it("clears the thread it was sent from, and leaves another one free to send", async () => {
    const view = renderComposer();
    typeInto(textarea(), "Look at this");
    fireEvent.keyDown(textarea(), { key: "Enter" });

    mock.tray.pending.length = 0;
    mock.prepare.hold = null;
    view.rerender(composer({ thread_id: "thread_other" }));
    typeInto(textarea(), "Meanwhile");
    fireEvent.keyDown(textarea(), { key: "Enter" });
    await waitFor(() => expect(mock.sendMessage).toHaveBeenCalledTimes(1));
    expect(mock.sendMessage.mock.calls[0]?.[0]).toBe("thread_other");
    await waitFor(() => expect(textarea().value).toBe(""));
    typeInto(textarea(), "Still here");

    release();
    await waitFor(() => expect(mock.sendMessage).toHaveBeenCalledTimes(2));
    expect(mock.sendMessage.mock.calls[1]?.slice(0, 2)).toEqual([THREAD, "Look at this"]);
    await waitFor(() => expect(readThreadDraft(HOST, THREAD)).toBe(""));
    expect(textarea().value).toBe("Still here");
  });

  it("keeps waiting while another page is open, and sends once", async () => {
    const first = renderComposer();
    typeInto(textarea(), "Look at this");
    fireEvent.keyDown(textarea(), { key: "Enter" });
    first.unmount();

    // Back in the thread: the same wait, not a draft free to send again.
    renderComposer();
    expect(textarea().value).toBe("Look at this");
    expect(screen.getByText("Sending when uploads finish")).toBeTruthy();
    fireEvent.keyDown(textarea(), { key: "Enter" });
    await settleSends();
    expect(mock.prepare.calls).toHaveLength(1);

    release();
    await waitFor(() => expect(mock.sendMessage).toHaveBeenCalledTimes(1));
    await waitFor(() => expect(textarea().value).toBe(""));
    expect(screen.queryByText("Sending when uploads finish")).toBeNull();
    expect(readThreadDraft(HOST, THREAD)).toBe("");
  });

  it("can be called off by the composer opened after it", async () => {
    const first = renderComposer();
    typeInto(textarea(), "Look at this");
    fireEvent.keyDown(textarea(), { key: "Enter" });
    first.unmount();

    renderComposer();
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByText("Sending when uploads finish")).toBeNull());
    release();
    await settleSends();
    expect(mock.sendMessage).not.toHaveBeenCalled();
    expect(textarea().value).toBe("Look at this");
  });

  it("goes to the computer it was pressed on, whichever is in front by then", async () => {
    mock.front.key = "machine_a";
    const view = renderComposer();
    typeInto(textarea(), "Look at this");
    fireEvent.keyDown(textarea(), { key: "Enter" });
    view.unmount();
    mock.front.key = "machine_b";
    release();
    await waitFor(() => expect(mock.sendMessage).toHaveBeenCalledTimes(1));
    mock.front.key = null;
    expect(mock.sendMessage.mock.calls[0]?.[0]).toBe(`${THREAD}@@machine_a`);
  });

  it("ends, and says so, when the computer stays out of reach with no composer open", async () => {
    mock.front.key = "machine_a";
    vi.useFakeTimers();
    const first = renderComposer();
    typeInto(textarea(), "Look at this");
    fireEvent.keyDown(textarea(), { key: "Enter" });
    first.unmount();

    mock.state.hosts.host_ui = { online: false, name: "atlas" };
    for (const listener of [...mock.storeListeners]) listener();
    await vi.advanceTimersByTimeAsync(RECONNECT_GRACE_MS);
    vi.useRealTimers();
    mock.front.key = null;
    const { description, action } = notice();
    expect(description).toBe("The computer stayed out of reach. Your message is kept as a draft.");
    action.onClick();
    expect(mock.openThread).toHaveBeenCalledWith(`${THREAD}@@machine_a`);
    mock.state.hosts.host_ui = { online: true, name: "atlas" };
    release();
    await settleSends();
    expect(mock.sendMessage).not.toHaveBeenCalled();
    expect(readThreadDraft(HOST, THREAD)).toBe("Look at this");
    expect(mock.storeListeners.size).toBe(0);
  });
});

describe("a send on its way", () => {
  it("blocks its own thread only, also in a composer opened after it", async () => {
    let finish: (outcome: "sent") => void = () => undefined;
    mock.sendMessage.mockReturnValueOnce(
      new Promise<"sent">((resolve) => {
        finish = resolve;
      }),
    );
    mock.sendMessage.mockResolvedValue("sent");
    const view = renderComposer();
    typeInto(textarea(), "First");
    fireEvent.keyDown(textarea(), { key: "Enter" });
    await waitFor(() => expect(mock.sendMessage).toHaveBeenCalledTimes(1));

    view.rerender(
      <WorkspaceFilesContext.Provider value={fileLister}>
        <Composer summary={{ ...summary, thread_id: "thread_other" }} />
      </WorkspaceFilesContext.Provider>,
    );
    typeInto(textarea(), "Second");
    fireEvent.keyDown(textarea(), { key: "Enter" });
    await waitFor(() => expect(mock.sendMessage).toHaveBeenCalledTimes(2));
    expect(mock.sendMessage.mock.calls[1]?.slice(0, 2)).toEqual(["thread_other", "Second"]);
    view.unmount();

    renderComposer();
    expect(textarea().value).toBe("First");
    fireEvent.keyDown(textarea(), { key: "Enter" });
    await settleSends();
    expect(mock.sendMessage).toHaveBeenCalledTimes(2);

    await act(async () => finish("sent"));
    await waitFor(() => expect(textarea().value).toBe(""));
  });
});

describe("pasting", () => {
  const paste = (text: string, html: string) =>
    fireEvent.paste(textarea(), {
      clipboardData: {
        files: [new File(["x"], "image.png", { type: "image/png" })],
        getData: (type: string) => (type === "text/html" ? html : text),
      },
    });

  it("takes an Office copy as its text, and a screenshot as a file", () => {
    renderComposer();
    // Not prevented: the browser puts the text in the box.
    expect(paste("Quarterly plan", "<p>Quarterly plan</p>")).toBe(true);
    expect(mock.addFiles).not.toHaveBeenCalled();
    expect(paste("", "")).toBe(false);
    expect(mock.addFiles).toHaveBeenCalledTimes(1);
  });

  it("takes a screenshot out of reach too, where it waits in the tray", () => {
    mock.state.connection.status = "offline";
    renderComposer();
    expect(paste("", "")).toBe(false);
    expect(mock.addFiles).toHaveBeenCalledTimes(1);
    expect(mock.refuseFiles).not.toHaveBeenCalled();
  });

  it("takes the words and the picture of a copied chat message", () => {
    renderComposer();
    // Not prevented: the browser puts the caption in the box.
    expect(paste("Look at this", '<p>Look at this</p><img src="https://x.example/a.png">')).toBe(
      true,
    );
    expect(mock.addFiles).toHaveBeenCalledTimes(1);
  });

  it("says so for a thread that is still being created out of reach", () => {
    mock.state.connection.status = "offline";
    renderComposer({ thread_id: "local-start" });
    expect(paste("", "")).toBe(true);
    expect(mock.addFiles).not.toHaveBeenCalled();
    expect(mock.refuseFiles).toHaveBeenCalledTimes(1);
  });
});

describe("words typed for a question that ended", () => {
  const key = [HOST, THREAD, "q1"];
  const answer = (text: string) =>
    approvalDrafts.write(key, { answers: [{ picked: [], text }], feedback: "" });
  const resolved = (withdrawn: boolean) => {
    mock.state.logs = {
      [THREAD]: { ...log([]), approvals: { q1: { status: "resolved", withdrawn } } },
    };
  };

  it("keeps picks and notes on the interrupted card after the old session withdrew it", () => {
    const draft = { answers: [{ picked: ["red", "green"], text: "muted" }], feedback: "" };
    mock.state.threads[THREAD] = { ...summary, restart_interrupted: { question_id: "q1" } };
    approvalDrafts.write(key, draft);
    resolved(true);
    renderComposer();
    expect(textarea().value).toBe("");
    expect(approvalDrafts.read(key)).toEqual(draft);
    approvalDrafts.write(key, null);
  });

  it("join the draft when nobody answered it", async () => {
    writeThreadDraft(HOST, THREAD, "a draft");
    answer("dark green");
    const view = renderComposer();
    expect(textarea().value).toBe("a draft");
    resolved(true);
    view.rerender(
      <WorkspaceFilesContext.Provider value={fileLister}>
        <Composer summary={{ ...summary }} />
      </WorkspaceFilesContext.Provider>,
    );
    expect(textarea().value).toBe("a draft\ndark green");
    expect(readThreadDraft(HOST, THREAD)).toBe("a draft\ndark green");
    expect(approvalDrafts.read(key)).toBeNull();
  });

  it("join the draft when it was answered here without them", () => {
    writeThreadDraft(HOST, THREAD, "a draft");
    approvalDrafts.write(key, {
      answers: [{ picked: [], text: "dark green" }],
      feedback: "",
      carried: { answers: [""], feedback: "" },
    });
    resolved(false);
    renderComposer();
    expect(textarea().value).toBe("a draft\ndark green");
    expect(approvalDrafts.read(key)).toBeNull();
  });

  it("are dropped when it was answered elsewhere", () => {
    answer("dark green");
    resolved(false);
    renderComposer();
    expect(textarea().value).toBe("");
    expect(approvalDrafts.read(key)).toBeNull();
  });
});

describe("Prompt enhancement", () => {
  it("rewrites the draft using the current model and can undo without sending", async () => {
    renderComposer();
    const input = textarea();
    const button = screen.getByRole("button", { name: "Enhance prompt" }) as HTMLButtonElement;
    expect(button.disabled).toBe(true);
    fireEvent.change(input, { target: { value: "fix it" } });
    mock.request.mockResolvedValue({ type: "prompt_enhanced", text: "Fix this issue." });
    fireEvent.click(button);
    await waitFor(() => expect(input.value).toBe("Fix this issue."));
    expect(mock.request).toHaveBeenCalledWith(
      {
        type: "enhance_prompt",
        prompt: "fix it",
        instructions: expect.stringContaining(`\n\n\${userinput}`),
        harness: summary.harness,
        model: summary.model,
        generator_id: null,
      },
      { timeoutMs: 130_000 },
    );
    expect(readThreadDraft(HOST, THREAD)).toBe("Fix this issue.");
    fireEvent.click(screen.getByRole("button", { name: "Undo prompt enhancement" }));
    expect(input.value).toBe("fix it");
    expect(readThreadDraft(HOST, THREAD)).toBe("fix it");
    expect(mock.sendMessage).not.toHaveBeenCalled();
  });

  it("resolves a default selection to the model shown by the thread", async () => {
    renderComposer({ model: "default", reported_model: "running-model" });
    fireEvent.change(textarea(), { target: { value: "draft" } });
    mock.request.mockResolvedValue({ type: "prompt_enhanced", text: "revised" });
    fireEvent.click(screen.getByRole("button", { name: "Enhance prompt" }));
    await waitFor(() => expect(textarea().value).toBe("revised"));
    expect(mock.request).toHaveBeenCalledWith(
      expect.objectContaining({ model: "running-model" }),
      expect.anything(),
    );
  });

  it("keeps a rewrite when the default model is detected during the request", async () => {
    const view = renderComposer({ model: "default" });
    let resolve!: (value: unknown) => void;
    mock.request.mockImplementation(
      () =>
        new Promise((done) => {
          resolve = done;
        }),
    );
    fireEvent.change(textarea(), { target: { value: "draft" } });
    fireEvent.click(screen.getByRole("button", { name: "Enhance prompt" }));
    view.rerender(
      <WorkspaceFilesContext.Provider value={fileLister}>
        <Composer summary={{ ...summary, model: "default", reported_model: "detected" }} />
      </WorkspaceFilesContext.Provider>,
    );
    // Enhance reads the default prompt's catalogue before it sends.
    await waitFor(() => expect(mock.request).toHaveBeenCalledTimes(1));
    await act(async () => resolve({ type: "prompt_enhanced", text: "revised" }));
    expect(textarea().value).toBe("revised");
  });

  it("discards a late rewrite even if the draft was edited back to the same text", async () => {
    renderComposer();
    let resolve!: (value: unknown) => void;
    mock.request.mockImplementation(
      () =>
        new Promise((done) => {
          resolve = done;
        }),
    );
    const input = textarea();
    fireEvent.change(input, { target: { value: "old" } });
    fireEvent.click(screen.getByRole("button", { name: "Enhance prompt" }));
    expect(screen.getByRole("button", { name: "Enhancing prompt…" }).hasAttribute("disabled")).toBe(
      true,
    );
    fireEvent.change(input, { target: { value: "new" } });
    fireEvent.change(input, { target: { value: "old" } });
    await waitFor(() => expect(mock.request).toHaveBeenCalledTimes(1));
    await act(async () => resolve({ type: "prompt_enhanced", text: "too late" }));
    expect(input.value).toBe("old");
    expect(readThreadDraft(HOST, THREAD)).toBe("old");
  });

  it("keeps the draft after an empty response and lets the user retry and undo", async () => {
    renderComposer();
    const draft = "keep this";
    fireEvent.change(textarea(), { target: { value: draft } });
    mock.request.mockResolvedValueOnce({ type: "prompt_enhanced", text: "  " });
    fireEvent.click(screen.getByRole("button", { name: "Enhance prompt" }));
    const retry = await screen.findByRole("button", { name: "Retry prompt enhancement" });
    expect(textarea().value).toBe(draft);
    expect(readThreadDraft(HOST, THREAD)).toBe(draft);
    expect(mock.pushToast).toHaveBeenCalledWith(
      expect.objectContaining({
        variant: "error",
        title: expect.stringContaining("draft is unchanged"),
      }),
    );
    mock.request.mockResolvedValueOnce({ type: "prompt_enhanced", text: "Revised" });
    fireEvent.click(retry);
    await waitFor(() => expect(textarea().value).toBe("Revised"));
    fireEvent.click(screen.getByRole("button", { name: "Undo prompt enhancement" }));
    expect(textarea().value).toBe(draft);
    expect(mock.sendMessage).not.toHaveBeenCalled();
  });

  /** jsdom has no layout: one 22 px line per line of text. */
  const measurePhoneLines = () =>
    vi.spyOn(HTMLTextAreaElement.prototype, "scrollHeight", "get").mockImplementation(function (
      this: HTMLTextAreaElement,
    ) {
      return Math.max(1, this.value.split("\n").length) * 22;
    });

  it("keeps the original after a failed phone rewrite", async () => {
    mock.state.ui.phone = true;
    measurePhoneLines();
    renderComposer();
    mock.request.mockRejectedValue(new Error("model unavailable"));
    // On a phone the rewrite sits in the toolbar row text that wraps brings.
    fireEvent.change(textarea(), { target: { value: "keep\nthis" } });
    fireEvent.click(screen.getByRole("button", { name: "Enhance prompt" }));
    await waitFor(() =>
      expect(mock.pushToast).toHaveBeenCalledWith(
        expect.objectContaining({
          variant: "error",
          description: "model unavailable",
        }),
      ),
    );
    expect(textarea().value).toBe("keep\nthis");
    expect(screen.getByRole("button", { name: "Retry prompt enhancement" })).toBeTruthy();
    fireEvent.change(textarea(), { target: { value: "new\ndraft" } });
    expect(screen.getByRole("button", { name: "Enhance prompt" })).toBeTruthy();
  });

  it("keeps the phone's toolbar row, and Undo, when the rewrite fits one line", async () => {
    mock.state.ui.phone = true;
    measurePhoneLines();
    const view = renderComposer();
    fireEvent.change(textarea(), { target: { value: "fix\nit" } });
    mock.request.mockResolvedValue({ type: "prompt_enhanced", text: "Fix this issue." });
    fireEvent.click(screen.getByRole("button", { name: "Enhance prompt" }));
    await waitFor(() => expect(textarea().value).toBe("Fix this issue."));
    runAnimationFrames();
    expect(view.container.querySelector(".q-ph-pill[data-expanded]")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Undo prompt enhancement" }));
    expect(textarea().value).toBe("fix\nit");
    // The next edit decides the layout again.
    fireEvent.change(textarea(), { target: { value: "fix it" } });
    expect(view.container.querySelector(".q-ph-pill[data-expanded]")).toBeNull();
  });
});

describe("Composer drafts and history", () => {
  it("leaves the stored draft alone while browsing history", () => {
    mock.state.logs[THREAD] = log(["earlier prompt"]);
    const view = renderComposer();
    const input = textarea();

    fireEvent.change(input, { target: { value: "half typed" } });
    fireEvent.keyDown(input, { key: "ArrowUp" });

    expect(input.value).toBe("earlier prompt");
    expect(readThreadDraft(HOST, THREAD)).toBe("half typed");

    // A reload builds a fresh composer from the store.
    flushDrafts();
    view.unmount();
    renderComposer();

    expect(textarea().value).toBe("half typed");
  });

  it("keeps walking back and forward through multi-line prompts", () => {
    mock.state.logs[THREAD] = log(["alpha\nbeta", "gamma\ndelta", "epsilon\nzeta"]);
    renderComposer();
    const input = textarea();

    fireEvent.change(input, { target: { value: "in progress" } });
    input.setSelectionRange(0, 0);

    fireEvent.keyDown(input, { key: "ArrowUp" });
    runAnimationFrames();
    expect(input.value).toBe("epsilon\nzeta");
    expect(input.selectionStart).toBe(0);

    // The caret starts at the top of the recalled multi-line prompt, so the
    // first-line rule does not stop the second ArrowUp.
    fireEvent.keyDown(input, { key: "ArrowUp" });
    runAnimationFrames();
    expect(input.value).toBe("gamma\ndelta");

    fireEvent.keyDown(input, { key: "ArrowUp" });
    runAnimationFrames();
    expect(input.value).toBe("alpha\nbeta");

    fireEvent.keyDown(input, { key: "ArrowUp" });
    runAnimationFrames();
    expect(input.value).toBe("alpha\nbeta");

    fireEvent.keyDown(input, { key: "ArrowDown" });
    runAnimationFrames();
    expect(input.value).toBe("gamma\ndelta");

    fireEvent.keyDown(input, { key: "ArrowDown" });
    runAnimationFrames();
    expect(input.value).toBe("epsilon\nzeta");

    fireEvent.keyDown(input, { key: "ArrowDown" });
    runAnimationFrames();
    expect(input.value).toBe("in progress");
    expect(readThreadDraft(HOST, THREAD)).toBe("in progress");
  });

  it("does not start history from a caret below the first line", () => {
    mock.state.logs[THREAD] = log(["earlier prompt"]);
    renderComposer();
    const input = textarea();

    fireEvent.change(input, { target: { value: "line one\nline two" } });
    input.setSelectionRange(input.value.length, input.value.length);
    fireEvent.keyDown(input, { key: "ArrowUp" });

    expect(input.value).toBe("line one\nline two");
  });

  it("clears the draft after a successful send", async () => {
    mock.sendMessage.mockResolvedValue("sent");
    renderComposer();
    const input = textarea();

    fireEvent.change(input, { target: { value: "send me" } });
    fireEvent.click(screen.getByRole("button", { name: "Send reply" }));

    await waitFor(() => expect(input.value).toBe(""));
    expect(mock.sendMessage).toHaveBeenCalledWith(
      THREAD,
      "send me",
      [],
      expect.objectContaining({ steer: false }),
    );
    expect(readThreadDraft(HOST, THREAD)).toBe("");
  });

  describe("a refused message (ADR-315)", () => {
    /** Presses Send on `text` and returns the check it went with, and its answer. */
    const press = async (text: string) => {
      let answer: (outcome: "failed" | "kept") => void = () => undefined;
      mock.sendMessage.mockImplementationOnce(
        () =>
          new Promise((resolve) => {
            answer = resolve;
          }),
      );
      fireEvent.change(textarea(), { target: { value: text } });
      fireEvent.click(screen.getByRole("button", { name: "Send reply" }));
      await waitFor(() => expect(mock.sendMessage).toHaveBeenCalled());
      const inBox = mock.sendMessage.mock.calls.at(-1)?.[3]?.inBox;
      if (!inBox) throw new Error("the send said nothing about the box");
      return { inBox, answer: (outcome: "failed" | "kept") => act(async () => answer(outcome)) };
    };

    it("is still in the box until its words are others, here or in another tab", async () => {
      renderComposer();
      const { inBox, answer } = await press("first");
      expect(inBox()).toBe(true);
      fireEvent.change(textarea(), { target: { value: "second" } });
      expect(inBox()).toBe(false);
      fireEvent.change(textarea(), { target: { value: "first" } });
      expect(inBox()).toBe(true);
      writeThreadDraft(HOST, THREAD, "from another tab");
      expect(inBox()).toBe(false);
      await answer("failed");
    });

    it("is not in the box any more once its picture was drawn on again", async () => {
      const picture = {
        id: "blob_plain",
        name: "shot.png",
        mime: "image/png",
        size: 3,
        path: "/srv/shot.png",
        local_path: "",
      };
      mock.restoredAttachments.push(picture);
      renderComposer();
      const { inBox, answer } = await press("look at this");
      expect(inBox()).toBe(true);
      // The chip keeps its place and its key; its file is another.
      mock.restoredAttachments[0] = { ...picture, id: "blob_drawn_on" };
      expect(inBox()).toBe(false);
      await answer("kept");
    });

    it("leaves the newer words alone", async () => {
      renderComposer();
      const { answer } = await press("first");
      fireEvent.change(textarea(), { target: { value: "second" } });
      await answer("kept");
      expect(textarea().value).toBe("second");
      expect(readThreadDraft(HOST, THREAD)).toBe("second");
    });

    it("says by the draft why it did not go, until it is closed", async () => {
      renderComposer();
      const { answer } = await press("first");
      act(() => noteRefusedSend(mock.front.key, THREAD, { id: "a", why: "No such model." }));
      await answer("failed");
      expect(screen.getByText("No such model.")).toBeTruthy();
      cleanup();
      // Another thread was open meanwhile: the reason is still there.
      renderComposer();
      const notice = screen.getByText("No such model.").closest("[data-refused-send]");
      fireEvent.click(within(notice as HTMLElement).getByRole("button", { name: "Close" }));
      expect(screen.queryByText("No such model.")).toBeNull();
      expect(textarea().value).toBe("first");
    });

    it("forgets the reason once the box is emptied", async () => {
      renderComposer();
      const { answer } = await press("first");
      act(() => noteRefusedSend(mock.front.key, THREAD, { id: "a", why: "No such model." }));
      await answer("failed");
      fireEvent.change(textarea(), { target: { value: "" } });
      fireEvent.change(textarea(), { target: { value: "something else" } });
      expect(screen.queryByText("No such model.")).toBeNull();
    });
  });

  it("sends and opens the next thread with Cmd/Ctrl+Enter in an idle thread", async () => {
    mock.sendMessage.mockResolvedValue("sent");
    renderComposer({ agent_state: "idle" });
    const input = textarea();
    fireEvent.change(input, { target: { value: "done here" } });
    fireEvent.keyDown(input, { key: "Enter", metaKey: true });

    await waitFor(() => expect(flow.advance).toHaveBeenCalledTimes(1));
    expect(flow.planSendAndNext).toHaveBeenCalledWith(THREAD);
    expect(mock.sendMessage).toHaveBeenCalledWith(
      THREAD,
      "done here",
      [],
      expect.objectContaining({ steer: false }),
    );
    // The move comes after the send landed.
    expect(mock.sendMessage.mock.invocationCallOrder[0]).toBeLessThan(
      flow.advance.mock.invocationCallOrder[0] ?? 0,
    );
  });

  it("stays on the thread when plain Enter sends, the send fails, or another thread is open", async () => {
    mock.sendMessage.mockResolvedValue("sent");
    renderComposer({ agent_state: "idle" });
    const input = textarea();
    fireEvent.change(input, { target: { value: "plain" } });
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(input.value).toBe(""));
    expect(flow.planSendAndNext).not.toHaveBeenCalled();

    mock.sendMessage.mockResolvedValue("failed");
    fireEvent.change(input, { target: { value: "lost" } });
    fireEvent.keyDown(input, { key: "Enter", ctrlKey: true });
    await waitFor(() => expect(mock.sendMessage).toHaveBeenCalledTimes(2));
    expect(flow.advance).not.toHaveBeenCalled();

    mock.sendMessage.mockResolvedValue("sent");
    flow.open = false;
    fireEvent.change(input, { target: { value: "elsewhere" } });
    fireEvent.keyDown(input, { key: "Enter", ctrlKey: true });
    await waitFor(() => expect(input.value).toBe(""));
    expect(flow.advance).not.toHaveBeenCalled();
  });

  it("does not move on when the layout plans no move (a phone)", async () => {
    mock.sendMessage.mockResolvedValue("sent");
    flow.planSendAndNext.mockImplementation(() => null);
    renderComposer({ agent_state: "idle" });
    const input = textarea();
    fireEvent.change(input, { target: { value: "on a phone" } });
    fireEvent.keyDown(input, { key: "Enter", metaKey: true });
    await waitFor(() => expect(input.value).toBe(""));
    expect(mock.sendMessage).toHaveBeenCalledTimes(1);
    expect(flow.advance).not.toHaveBeenCalled();
  });

  it("lets a text reply be written and sent while the host reconnects (ADR-093)", async () => {
    mock.state.connection.status = "offline";
    mock.sendMessage.mockResolvedValue("queued");
    renderComposer();
    const input = textarea();

    // The box takes text, and files that wait for the daemon.
    expect(input.disabled).toBe(false);
    const attach = screen.getByRole("button", { name: "Attach files" });
    expect(attach.hasAttribute("disabled") || attach.hasAttribute("aria-disabled")).toBe(false);
    fireEvent.change(input, { target: { value: "written on the train" } });
    fireEvent.click(screen.getByRole("button", { name: "Send reply" }));

    await waitFor(() =>
      expect(mock.sendMessage).toHaveBeenCalledWith(
        THREAD,
        "written on the train",
        [],
        expect.objectContaining({ steer: false }),
      ),
    );
    await waitFor(() => expect(input.value).toBe(""));
  });

  it("sends nothing with files while offline, and never promises it will", async () => {
    mock.state.connection.status = "offline";
    mock.tray.pending.push({ key: "wait", phase: "uploading", name: "photo.jpg" });
    renderComposer();
    const input = textarea();
    expect(input.placeholder).toContain("then press Send");
    typeInto(input, "look at this");
    const send = screen.getByRole("button", { name: "Send reply" });
    expect(send.hasAttribute("disabled")).toBe(true);
    expect(send.getAttribute("aria-description")).toContain("Files wait here until atlas is back");
    fireEvent.keyDown(input, { key: "Enter" });
    await settleSends();
    expect(mock.sendMessage).not.toHaveBeenCalled();
    expect(input.value).toBe("look at this");
  });

  it("offers Send and takes Enter alike for a chips-only reply while offline", async () => {
    mock.state.connection.status = "offline";
    mock.sendMessage.mockResolvedValue("queued");
    writeReferences(referencesKey("thread", HOST, THREAD), [
      { kind: "thread", threadId: "thr_other", host: HOST, title: "Billing retries" },
    ]);
    renderComposer();
    // The button and Enter follow one rule: a chip is text, so it can wait.
    expect(screen.getByRole("button", { name: "Send reply" }).hasAttribute("disabled")).toBe(false);
    fireEvent.keyDown(textarea(), { key: "Enter" });
    await waitFor(() => expect(mock.sendMessage).toHaveBeenCalledTimes(1));
    expect(mock.sendMessage.mock.calls[0]?.[1]).toContain("Billing retries");
  });

  it("clears the stored draft once the outbox holds the reply, so a reload has one copy", async () => {
    mock.state.connection.status = "offline";
    mock.sendMessage.mockResolvedValue("queued");
    renderComposer();
    const input = textarea();
    fireEvent.change(input, { target: { value: "held elsewhere" } });
    flushDrafts();
    fireEvent.click(screen.getByRole("button", { name: "Send reply" }));

    await waitFor(() => expect(input.value).toBe(""));
    // The outbox keeps the words on this device; the draft is not a second copy.
    expect(readThreadDraft(HOST, THREAD)).toBe("");
  });

  it("clears the draft it loaded, before any typing", async () => {
    writeThreadDraft(HOST, THREAD, "loaded draft");
    flushDrafts();
    mock.sendMessage.mockResolvedValue("sent");
    renderComposer();
    const input = textarea();
    expect(input.value).toBe("loaded draft");

    fireEvent.click(screen.getByRole("button", { name: "Send reply" }));

    await waitFor(() => expect(input.value).toBe(""));
    expect(readThreadDraft(HOST, THREAD)).toBe("");
  });

  it("clears against the revision it showed, not a newer one in storage", async () => {
    let finish: (ok: "sent" | "unclear" | "failed") => void = () => undefined;
    mock.sendMessage.mockReturnValue(
      new Promise<"sent" | "unclear" | "failed">((resolve) => {
        finish = resolve;
      }),
    );
    renderComposer();
    const input = textarea();

    fireEvent.change(input, { target: { value: "being sent" } });
    flushDrafts();
    fireEvent.click(screen.getByRole("button", { name: "Send reply" }));
    await waitFor(() => expect(mock.sendMessage).toHaveBeenCalled());

    // Another tab saves newer text without this tab hearing about it.
    const key = draftStorageKey("thread", HOST, THREAD);
    window.localStorage.setItem(
      key,
      JSON.stringify({
        text: "newer from elsewhere",
        updatedAt: Date.now() + 1000,
        nonce: "other",
      }),
    );

    await act(async () => {
      finish("sent");
    });

    expect(readThreadDraft(HOST, THREAD)).toBe("newer from elsewhere");
  });

  it("keeps the draft when the send fails", async () => {
    mock.sendMessage.mockResolvedValue("failed");
    renderComposer();
    const input = textarea();

    fireEvent.change(input, { target: { value: "keep me" } });
    fireEvent.click(screen.getByRole("button", { name: "Send reply" }));

    await waitFor(() => expect(mock.sendMessage).toHaveBeenCalled());
    expect(input.value).toBe("keep me");
    expect(readThreadDraft(HOST, THREAD)).toBe("keep me");
  });

  it("keeps the draft when the send may already have reached the turn", async () => {
    mock.sendMessage.mockResolvedValue("unclear");
    renderComposer();
    const input = textarea();

    fireEvent.change(input, { target: { value: "maybe delivered" } });
    fireEvent.click(screen.getByRole("button", { name: "Send reply" }));

    await waitFor(() => expect(mock.sendMessage).toHaveBeenCalled());
    expect(input.value).toBe("maybe delivered");
    expect(readThreadDraft(HOST, THREAD)).toBe("maybe delivered");
  });

  it("clears an unconfirmed send's draft for the row that names it, not for equal words", async () => {
    mock.sendMessage.mockImplementationOnce(async (_thread, _text, _files, options) => {
      options?.queuedAs?.("c_mine");
      return "unclear";
    });
    const view = renderComposer();
    const input = textarea();
    fireEvent.change(input, { target: { value: "maybe delivered" } });
    flushDrafts();
    fireEvent.click(screen.getByRole("button", { name: "Send reply" }));
    await waitFor(() => expect(mock.sendMessage).toHaveBeenCalled());
    const show = (client_message_id: string, text: string) => {
      const row = {
        message_id: `qm_${client_message_id}`,
        client_message_id,
        text,
        attachments: [],
        queued_at: "2026-01-01T00:00:00.000Z",
        steerable: false,
        delivery_unknown: true,
      };
      mock.state.queues = { [THREAD]: { queued: [row], total: 1, revision: 1 } };
      view.rerender(
        <WorkspaceFilesContext.Provider value={fileLister}>
          <Composer summary={summary} />
        </WorkspaceFilesContext.Provider>,
      );
    };
    await act(async () => show("c_theirs", "maybe delivered"));
    expect(input.value).toBe("maybe delivered");
    await act(async () => show("c_mine", "maybe delivered, reworded"));
    expect(input.value).toBe("");
  });

  it("clears the draft once the recovered row for an unconfirmed send appears", async () => {
    mock.sendMessage.mockResolvedValue("unclear");
    const view = renderComposer();
    const input = textarea();

    fireEvent.change(input, { target: { value: "maybe delivered" } });
    flushDrafts();
    fireEvent.click(screen.getByRole("button", { name: "Send reply" }));
    await waitFor(() => expect(mock.sendMessage).toHaveBeenCalled());
    expect(input.value).toBe("maybe delivered");

    // The daemon's recovered row lands: the queue now holds the words, so the
    // copy kept for the person must go instead of inviting a second send.
    mock.state.queues = {
      [THREAD]: {
        queued: [
          {
            message_id: "qm_recovered",
            text: "maybe delivered",
            attachments: [],
            queued_at: "2026-01-01T00:00:00.000Z",
            steerable: false,
            delivery_unknown: true,
          },
        ],
        total: 1,
        revision: 1,
      },
    };
    view.rerender(
      <WorkspaceFilesContext.Provider value={fileLister}>
        <Composer summary={summary} />
      </WorkspaceFilesContext.Provider>,
    );

    await waitFor(() => expect(input.value).toBe(""));
    expect(readThreadDraft(HOST, THREAD)).toBe("");
  });

  it("clears a recovered send under an open recall without closing it", async () => {
    mock.state.logs[THREAD] = log(["earlier prompt"]);
    mock.sendMessage.mockResolvedValue("unclear");
    const view = renderComposer();
    const input = textarea();
    typeInto(input, "maybe delivered");
    fireEvent.click(screen.getByRole("button", { name: "Send reply" }));
    await waitFor(() => expect(mock.sendMessage).toHaveBeenCalled());
    await settleSends();
    input.setSelectionRange(0, 0);
    fireEvent.keyDown(input, { key: "ArrowUp" });
    runAnimationFrames();
    expect(input.value).toBe("earlier prompt");

    mock.state.queues = {
      [THREAD]: {
        queued: [
          {
            message_id: "qm_recovered",
            text: "maybe delivered",
            attachments: [],
            queued_at: "2026-01-01T00:00:00.000Z",
            steerable: false,
            delivery_unknown: true,
          },
        ],
        total: 1,
        revision: 1,
      },
    };
    view.rerender(
      <WorkspaceFilesContext.Provider value={fileLister}>
        <Composer summary={{ ...summary }} />
      </WorkspaceFilesContext.Provider>,
    );
    await waitFor(() => expect(readThreadDraft(HOST, THREAD)).toBe(""));
    expect(input.value).toBe("earlier prompt");
    input.setSelectionRange(input.value.length, input.value.length);
    fireEvent.keyDown(input, { key: "ArrowDown" });
    runAnimationFrames();
    expect(input.value).toBe("");
  });

  it("clears the draft when only its trimmed text matches the recovered row", async () => {
    mock.sendMessage.mockResolvedValue("unclear");
    const view = renderComposer();
    const input = textarea();

    fireEvent.change(input, { target: { value: "maybe delivered\n" } });
    flushDrafts();
    fireEvent.click(screen.getByRole("button", { name: "Send reply" }));
    await waitFor(() => expect(mock.sendMessage).toHaveBeenCalled());
    expect(input.value).toBe("maybe delivered\n");

    // The daemon's row holds the trimmed text; the draft's trailing newline is
    // not a newer edit, so the row replaces it.
    mock.state.queues = {
      [THREAD]: {
        queued: [
          {
            message_id: "qm_recovered",
            text: "maybe delivered",
            attachments: [],
            queued_at: "2026-01-01T00:00:00.000Z",
            steerable: false,
            delivery_unknown: true,
          },
        ],
        total: 1,
        revision: 1,
      },
    };
    view.rerender(
      <WorkspaceFilesContext.Provider value={fileLister}>
        <Composer summary={summary} />
      </WorkspaceFilesContext.Provider>,
    );

    await waitFor(() => expect(input.value).toBe(""));
    expect(readThreadDraft(HOST, THREAD)).toBe("");
  });

  it("keeps newer typing when the recovered row for an earlier send appears", async () => {
    mock.sendMessage.mockResolvedValue("unclear");
    const view = renderComposer();
    const input = textarea();

    fireEvent.change(input, { target: { value: "maybe delivered" } });
    flushDrafts();
    fireEvent.click(screen.getByRole("button", { name: "Send reply" }));
    await waitFor(() => expect(mock.sendMessage).toHaveBeenCalled());

    fireEvent.change(input, { target: { value: "a fresh draft" } });
    flushDrafts();
    mock.state.queues = {
      [THREAD]: {
        queued: [
          {
            message_id: "qm_recovered",
            text: "maybe delivered",
            attachments: [],
            queued_at: "2026-01-01T00:00:00.000Z",
            steerable: false,
            delivery_unknown: true,
          },
        ],
        total: 1,
        revision: 1,
      },
    };
    view.rerender(
      <WorkspaceFilesContext.Provider value={fileLister}>
        <Composer summary={summary} />
      </WorkspaceFilesContext.Provider>,
    );

    expect(input.value).toBe("a fresh draft");
    expect(readThreadDraft(HOST, THREAD)).toBe("a fresh draft");
  });

  describe("the files of an unconfirmed send", () => {
    const file = (id: string): Attachment => ({
      id,
      name: `${id}.png`,
      mime: "image/png",
      size: 10,
      local_path: "",
    });
    const row = (message_id: string, attachments: Attachment[]) => ({
      message_id,
      text: "",
      attachments,
      queued_at: "2026-01-01T00:00:00.000Z",
      steerable: false,
      delivery_unknown: true,
    });
    const showRows = (rows: ReturnType<typeof row>[]) => {
      mock.state.queues = { [THREAD]: { queued: rows, total: rows.length, revision: 1 } };
    };
    const composer = () => (
      <WorkspaceFilesContext.Provider value={fileLister}>
        <Composer summary={{ ...summary }} />
      </WorkspaceFilesContext.Provider>
    );
    /** Sends the tray alone, without words, and gets no confirmation. */
    const sendFiles = async () => {
      mock.sendMessage.mockResolvedValue("unclear");
      const view = render(composer());
      fireEvent.click(screen.getByRole("button", { name: "Send reply" }));
      await waitFor(() => expect(mock.sendMessage).toHaveBeenCalledTimes(1));
      await settleSends();
      expect(mock.discarded).toEqual([]);
      return view;
    };

    it("leave with its row; a file added since and newer words stay", async () => {
      mock.restoredAttachments.push(file("sent"));
      const view = await sendFiles();
      mock.restoredAttachments.push(file("added-since"));
      typeInto(textarea(), "newer words");
      showRows([row("qm_recovered", [file("sent")])]);
      view.rerender(composer());

      await waitFor(() =>
        expect(mock.discarded).toEqual([
          { threadId: threadTrayKey(HOST, THREAD), keys: ["restored-0"] },
        ]),
      );
      expect(textarea().value).toBe("newer words");
    });

    it("stay when the chip holds another file by then (drawn on since)", async () => {
      mock.restoredAttachments.push(file("sent"));
      const view = await sendFiles();
      mock.restoredAttachments[0] = file("drawn-on");
      showRows([row("qm_recovered", [file("sent")])]);
      view.rerender(composer());
      await settleSends();
      expect(mock.discarded.flatMap(({ keys }) => keys)).toEqual([]);
    });

    it("stay for a row with other files, or one that was there before the send", async () => {
      showRows([{ ...row("qm_earlier", [file("sent")]), delivery_unknown: false }]);
      mock.restoredAttachments.push(file("sent"));
      const view = await sendFiles();
      showRows([row("qm_earlier", [file("sent")]), row("qm_other", [file("other")])]);
      view.rerender(composer());
      await settleSends();
      expect(mock.discarded).toEqual([]);

      showRows([row("qm_earlier", [file("sent")]), row("qm_own", [file("sent")])]);
      view.rerender(composer());
      await waitFor(() => expect(mock.discarded).toHaveLength(1));
    });
  });

  it("leaves history mode when the user types after a recall", () => {
    mock.state.logs[THREAD] = log(["earlier prompt"]);
    renderComposer();
    const input = textarea();

    fireEvent.change(input, { target: { value: "half typed" } });
    input.setSelectionRange(0, 0);
    fireEvent.keyDown(input, { key: "ArrowUp" });
    runAnimationFrames();
    expect(input.value).toBe("earlier prompt");

    fireEvent.change(input, { target: { value: "earlier prompt edited" } });
    fireEvent.keyDown(input, { key: "ArrowDown" });
    runAnimationFrames();

    expect(input.value).toBe("earlier prompt edited");
    expect(readThreadDraft(HOST, THREAD)).toBe("earlier prompt edited");
  });

  it("restores the preserved draft after sending a recalled prompt", async () => {
    mock.state.logs[THREAD] = log(["earlier prompt"]);
    mock.sendMessage.mockResolvedValue("sent");
    renderComposer();
    const input = textarea();

    fireEvent.change(input, { target: { value: "half typed" } });
    input.setSelectionRange(0, 0);
    fireEvent.keyDown(input, { key: "ArrowUp" });
    runAnimationFrames();
    expect(input.value).toBe("earlier prompt");

    fireEvent.click(screen.getByRole("button", { name: "Send reply" }));

    await waitFor(() =>
      expect(mock.sendMessage).toHaveBeenCalledWith(
        THREAD,
        "earlier prompt",
        [],
        expect.objectContaining({ steer: false }),
      ),
    );
    await waitFor(() => expect(input.value).toBe("half typed"));
    // The recalled prompt was sent; the unsent draft it replaced was not.
    expect(readThreadDraft(HOST, THREAD)).toBe("half typed");
  });

  it("keeps the preserved draft when a recalled send comes back unconfirmed", async () => {
    mock.state.logs[THREAD] = log(["earlier prompt"]);
    mock.sendMessage.mockResolvedValue("unclear");
    const view = renderComposer();
    const input = textarea();

    fireEvent.change(input, { target: { value: "half typed" } });
    input.setSelectionRange(0, 0);
    fireEvent.keyDown(input, { key: "ArrowUp" });
    runAnimationFrames();
    fireEvent.click(screen.getByRole("button", { name: "Send reply" }));
    await waitFor(() => expect(mock.sendMessage).toHaveBeenCalled());
    await settleSends();
    expect(input.value).toBe("earlier prompt");

    mock.state.queues = {
      [THREAD]: {
        queued: [
          {
            message_id: "qm_recovered",
            text: "earlier prompt",
            attachments: [],
            queued_at: "2026-01-01T00:00:00.000Z",
            steerable: false,
            delivery_unknown: true,
          },
        ],
        total: 1,
        revision: 1,
      },
    };
    view.rerender(
      <WorkspaceFilesContext.Provider value={fileLister}>
        <Composer summary={{ ...summary }} />
      </WorkspaceFilesContext.Provider>,
    );
    await waitFor(() => expect(input.value).toBe("half typed"));
    expect(readThreadDraft(HOST, THREAD)).toBe("half typed");
  });

  it("keeps a newer recall on screen when a recalled send finishes", async () => {
    mock.state.logs[THREAD] = log(["older prompt", "newer prompt"]);
    let finish: (ok: "sent" | "unclear" | "failed") => void = () => undefined;
    mock.sendMessage.mockReturnValue(
      new Promise<"sent" | "unclear" | "failed">((resolve) => {
        finish = resolve;
      }),
    );
    renderComposer();
    const input = textarea();

    fireEvent.change(input, { target: { value: "half typed" } });
    input.setSelectionRange(0, 0);
    fireEvent.keyDown(input, { key: "ArrowUp" });
    runAnimationFrames();
    expect(input.value).toBe("newer prompt");

    fireEvent.click(screen.getByRole("button", { name: "Send reply" }));
    await waitFor(() =>
      expect(mock.sendMessage).toHaveBeenCalledWith(
        THREAD,
        "newer prompt",
        [],
        expect.objectContaining({ steer: false }),
      ),
    );

    // The person recalls farther back while the send waits. That text is their
    // newer intent, so the send must not put the old preserved draft back.
    fireEvent.keyDown(input, { key: "ArrowUp" });
    runAnimationFrames();
    expect(input.value).toBe("older prompt");

    await act(async () => {
      finish("sent");
    });

    expect(input.value).toBe("older prompt");
    expect(readThreadDraft(HOST, THREAD)).toBe("half typed");
  });

  it("does not recall history during IME composition", () => {
    mock.state.logs[THREAD] = log(["earlier prompt"]);
    renderComposer();
    const input = textarea();

    fireEvent.change(input, { target: { value: "composition text" } });
    input.setSelectionRange(0, 0);
    fireEvent.compositionStart(input);
    fireEvent.keyDown(input, { key: "ArrowUp", isComposing: true });
    runAnimationFrames();

    expect(input.value).toBe("composition text");
    expect(readThreadDraft(HOST, THREAD)).toBe("composition text");
    fireEvent.compositionEnd(input);
  });

  it("does not recall history while the file menu is open", async () => {
    mock.state.logs[THREAD] = log(["earlier prompt"]);
    renderComposer();
    const input = textarea();

    typeInto(input, "@");
    await waitFor(() => expect(option(/README\.md/)).not.toBeNull());
    input.setSelectionRange(1, 1);
    fireEvent.keyDown(input, { key: "ArrowUp" });
    runAnimationFrames();

    // The arrow moved the menu highlight; history stayed put.
    expect(input.value).toBe("@");
    expect(readThreadDraft(HOST, THREAD)).toBe("@");
  });

  it("keeps a newer draft from another tab when the send finishes", async () => {
    let finish: (ok: "sent" | "unclear" | "failed") => void = () => undefined;
    mock.sendMessage.mockReturnValue(
      new Promise<"sent" | "unclear" | "failed">((resolve) => {
        finish = resolve;
      }),
    );
    renderComposer();
    const input = textarea();

    fireEvent.change(input, { target: { value: "being sent" } });
    fireEvent.click(screen.getByRole("button", { name: "Send reply" }));
    await waitFor(() => expect(mock.sendMessage).toHaveBeenCalled());

    // The other tab saves newer text for the same thread while the send waits.
    const key = draftStorageKey("thread", HOST, THREAD);
    const remote = JSON.stringify({ text: "written elsewhere", updatedAt: Date.now() + 1000 });
    window.localStorage.setItem(key, remote);
    window.dispatchEvent(new StorageEvent("storage", { key, newValue: remote }));
    await waitFor(() => expect(input.value).toBe("written elsewhere"));

    await act(async () => {
      finish("sent");
    });

    expect(readThreadDraft(HOST, THREAD)).toBe("written elsewhere");
    expect(input.value).toBe("written elsewhere");
  });

  it("does not clear the next thread's box when a late send finishes", async () => {
    let finish: (ok: "sent" | "unclear" | "failed") => void = () => undefined;
    mock.sendMessage.mockReturnValue(
      new Promise<"sent" | "unclear" | "failed">((resolve) => {
        finish = resolve;
      }),
    );
    const secondThread = "thread_ui_two";
    writeThreadDraft(HOST, secondThread, "second thread draft");
    flushDrafts();

    const view = renderComposer();
    fireEvent.change(textarea(), { target: { value: "sent from the first thread" } });
    fireEvent.click(screen.getByRole("button", { name: "Send reply" }));
    await waitFor(() => expect(mock.sendMessage).toHaveBeenCalled());

    // The pane switches threads while the send is still in flight.
    view.rerender(
      <WorkspaceFilesContext.Provider value={fileLister}>
        <Composer summary={{ ...summary, thread_id: secondThread }} />
      </WorkspaceFilesContext.Provider>,
    );
    await waitFor(() => expect(textarea().value).toBe("second thread draft"));

    await act(async () => {
      finish("sent");
    });

    expect(textarea().value).toBe("second thread draft");
    expect(readThreadDraft(HOST, secondThread)).toBe("second thread draft");
    expect(readThreadDraft(HOST, THREAD)).toBe("");
  });

  it("does not clear the next thread's box when a late /btw side chat starts", async () => {
    let finish: (side: "asked" | "kept") => void = () => undefined;
    sideChat.hold = new Promise((resolve) => {
      finish = resolve;
    });
    sideChat.calls = 0;
    const secondThread = "thread_ui_two";
    writeThreadDraft(HOST, secondThread, "second thread draft");
    flushDrafts();

    try {
      const view = renderComposer();
      fireEvent.change(textarea(), { target: { value: "/btw what does this flag do?" } });
      fireEvent.keyDown(textarea(), { key: "Enter" });
      // A second press while the side chat starts asks nothing more.
      fireEvent.keyDown(textarea(), { key: "Enter" });
      await waitFor(() => expect(sideChat.calls).toBe(1));

      // The pane switches threads while the side chat is still starting.
      view.rerender(
        <WorkspaceFilesContext.Provider value={fileLister}>
          <Composer summary={{ ...summary, thread_id: secondThread }} />
        </WorkspaceFilesContext.Provider>,
      );
      await waitFor(() => expect(textarea().value).toBe("second thread draft"));

      await act(async () => {
        finish("asked");
      });

      expect(sideChat.calls).toBe(1);
      expect(textarea().value).toBe("second thread draft");
      expect(readThreadDraft(HOST, secondThread)).toBe("second thread draft");
      // The asked question leaves its own thread's draft.
      expect(readThreadDraft(HOST, THREAD)).toBe("");
    } finally {
      sideChat.hold = null;
    }
  });

  it("takes a sent file out of its own thread's tray when the send lands after a switch", async () => {
    mock.restoredAttachments.push({
      id: "ab".repeat(32),
      name: "notes.txt",
      mime: "text/plain",
      size: 4,
      local_path: "",
    });
    let finish: (ok: "sent" | "unclear" | "failed") => void = () => undefined;
    mock.sendMessage.mockReturnValue(
      new Promise<"sent" | "unclear" | "failed">((resolve) => {
        finish = resolve;
      }),
    );
    const secondThread = "thread_ui_two";
    const view = renderComposer();
    fireEvent.change(textarea(), { target: { value: "see the diagram" } });
    fireEvent.click(screen.getByRole("button", { name: "Send reply" }));
    await waitFor(() => expect(mock.sendMessage).toHaveBeenCalled());

    view.rerender(
      <WorkspaceFilesContext.Provider value={fileLister}>
        <Composer summary={{ ...summary, thread_id: secondThread }} />
      </WorkspaceFilesContext.Provider>,
    );
    await act(async () => {
      finish("sent");
    });

    // Discarded from the first thread's tray, not the one now on screen.
    expect(mock.discarded).toEqual([
      { threadId: threadTrayKey(HOST, THREAD), keys: ["restored-0"] },
    ]);
  });

  it("confirms the files at Send and sends nothing when one is gone", async () => {
    mock.restoredAttachments.push({
      id: "ab".repeat(32),
      name: "notes.txt",
      mime: "text/plain",
      size: 4,
      local_path: "",
    });
    mock.sendMessage.mockResolvedValue("sent");
    mock.prepare.gone = true;
    renderComposer();
    fireEvent.change(textarea(), { target: { value: "see the notes" } });
    fireEvent.click(screen.getByRole("button", { name: "Send reply" }));

    await waitFor(() => expect(mock.prepare.calls).toEqual([threadTrayKey(HOST, THREAD)]));
    expect(mock.sendMessage).not.toHaveBeenCalled();
    expect(mock.discarded).toEqual([]);
    // The text stays for the person to send once the file is dealt with.
    expect(textarea().value).toBe("see the notes");
  });

  it("re-renders when a flush gives up its queued edit to newer text", () => {
    renderComposer();
    const input = textarea();

    fireEvent.change(input, { target: { value: "my queued edit" } });
    // The other tab's newer text is already in storage, but this tab has not
    // heard the storage event yet (it ignored one while its write was queued).
    const key = draftStorageKey("thread", HOST, THREAD);
    window.localStorage.setItem(
      key,
      JSON.stringify({
        text: "newer from elsewhere",
        updatedAt: Date.now() + 1000,
        nonce: "other",
      }),
    );

    act(() => {
      flushDrafts();
    });

    expect(input.value).toBe("newer from elsewhere");
    expect(readThreadDraft(HOST, THREAD)).toBe("newer from elsewhere");
  });

  it("adopts another tab's draft only when it has no unsaved edit", async () => {
    writeThreadDraft(HOST, THREAD, "saved elsewhere");
    flushDrafts();
    renderComposer();
    const input = textarea();
    expect(input.value).toBe("saved elsewhere");

    const key = draftStorageKey("thread", HOST, THREAD);
    const remote = JSON.stringify({ text: "from the other tab", updatedAt: Date.now() });
    window.localStorage.setItem(key, remote);
    window.dispatchEvent(new StorageEvent("storage", { key, newValue: remote }));
    await waitFor(() => expect(input.value).toBe("from the other tab"));

    fireEvent.change(input, { target: { value: "my unsaved edit" } });
    window.localStorage.setItem(
      key,
      JSON.stringify({ text: "clobbered", updatedAt: Date.now() + 1 }),
    );
    window.dispatchEvent(
      new StorageEvent("storage", {
        key,
        newValue: JSON.stringify({ text: "clobbered", updatedAt: Date.now() + 1 }),
      }),
    );
    expect(input.value).toBe("my unsaved edit");
  });
});

describe("Composer @ file picker", () => {
  it("opens at a word boundary and lists workspace files", async () => {
    renderComposer();
    const input = textarea();
    typeInto(input, "ask @");

    expect(await screen.findByRole("listbox", { name: "Mention" })).toBeTruthy();
    await waitFor(() => expect(option(/README\.md/)).not.toBeNull());
    expect(option(/with space/)).not.toBeNull();
    expect(input.value).toBe("ask @");
  });

  it("does not open inside a word", async () => {
    renderComposer();
    typeInto(textarea(), "me@example.com");
    await act(async () => {
      await Promise.resolve();
    });
    expect(screen.queryByRole("listbox")).toBeNull();
  });

  it("does not open after a Unicode letter", async () => {
    renderComposer();
    typeInto(textarea(), "café@src");
    await act(async () => {
      await Promise.resolve();
    });
    expect(screen.queryByRole("listbox")).toBeNull();
  });

  it("opens after punctuation and keeps filtering as more is typed", async () => {
    renderComposer();
    const input = textarea();
    typeInto(input, "look (@");
    expect(await screen.findByRole("listbox", { name: "Mention" })).toBeTruthy();

    typeInto(input, "look (@read");
    expect(await screen.findByRole("option", { name: /README\.md/ })).toBeTruthy();
    fireEvent.keyDown(input, { key: "Enter" });
    runAnimationFrames();
    expect(input.value).toBe("look (@README.md ");
  });

  it("filters with path-aware matching as the query changes", async () => {
    renderComposer();
    const input = textarea();
    typeInto(input, "@components/comp");

    await waitFor(() => expect(option(/components\/Composer\.tsx/)).not.toBeNull(), {
      timeout: 1_000,
    });
    await waitFor(() => expect(option(/README\.md/)).toBeNull(), { timeout: 1_000 });
  });

  it("inserts the highlighted file with Enter, quotes spaces and moves the caret", async () => {
    renderComposer();
    const input = textarea();
    typeInto(input, "open @with");
    await waitFor(() => expect(option(/src\/with space\.ts/)).not.toBeNull(), {
      timeout: 1_000,
    });
    await waitFor(() => expect(option(/README\.md/)).toBeNull(), { timeout: 1_000 });

    fireEvent.keyDown(input, { key: "Enter" });
    runAnimationFrames();

    expect(input.value).toBe('open @"src/with space.ts" ');
    expect(input.selectionStart).toBe(input.value.length);
    expect(input.selectionEnd).toBe(input.value.length);
    expect(mock.sendMessage).not.toHaveBeenCalled();
    expect(readThreadDraft(HOST, THREAD)).toBe('open @"src/with space.ts" ');
  });

  it("inserts with Tab and also inserts on click", async () => {
    renderComposer();
    const input = textarea();
    typeInto(input, "@read");
    await waitFor(() => expect(option(/README\.md/)).not.toBeNull(), { timeout: 1_000 });
    fireEvent.keyDown(input, { key: "Tab" });
    runAnimationFrames();
    expect(input.value).toBe("@README.md ");

    typeInto(input, "@menu");
    await waitFor(() => expect(option(/composerMenu\.ts/)).not.toBeNull(), {
      timeout: 1_000,
    });
    fireEvent.click(option(/composerMenu\.ts/) as HTMLElement);
    runAnimationFrames();
    expect(input.value).toBe("@apps/ui/src/lib/composerMenu.ts ");
  });

  it("moves with arrows without recalling history, and Enter never sends while open", async () => {
    mock.state.logs[THREAD] = log(["earlier prompt"]);
    renderComposer();
    const input = textarea();
    typeInto(input, "@");
    await waitFor(() => expect(option(/README\.md/)).not.toBeNull());

    fireEvent.keyDown(input, { key: "ArrowDown" });
    fireEvent.keyDown(input, { key: "ArrowUp" });
    runAnimationFrames();
    expect(input.value).toBe("@");
    expect(input.value).not.toBe("earlier prompt");

    fireEvent.keyDown(input, { key: "Enter" });
    runAnimationFrames();
    expect(mock.sendMessage).not.toHaveBeenCalled();
  });

  it("keeps its hands off keys with a modifier: they select, send or move on", async () => {
    mock.sendMessage.mockResolvedValue("sent");
    renderComposer();
    const input = textarea();
    typeInto(input, "@read");
    await waitFor(() => expect(option(/README\.md/)).not.toBeNull(), { timeout: 1_000 });
    for (const chord of [
      { key: "ArrowUp", shiftKey: true },
      { key: "ArrowDown", ctrlKey: true },
      { key: "Tab", ctrlKey: true },
      { key: "Tab", altKey: true },
      { key: "Tab", metaKey: true },
    ]) {
      const press = createEvent.keyDown(input, chord);
      fireEvent(input, press);
      expect(press.defaultPrevented, JSON.stringify(chord)).toBe(false);
    }
    expect(input.value).toBe("@read");

    fireEvent.keyDown(input, { key: "Enter", code: "Enter", ctrlKey: true });
    await waitFor(() =>
      expect(mock.sendMessage).toHaveBeenCalledWith(THREAD, "@read", [], expect.anything()),
    );
  });

  it("sends with Cmd/Ctrl+Enter from an empty file menu when Enter is multiline", async () => {
    setMultilineEnter(true);
    mock.sendMessage.mockResolvedValue("sent");
    renderComposer();
    const input = textarea();
    typeInto(input, "ask @zzzz");
    expect(await screen.findByRole("listbox", { name: "Mention" })).toBeTruthy();
    fireEvent.keyDown(input, { key: "Enter", code: "Enter", ctrlKey: true });
    await waitFor(() => expect(mock.sendMessage).toHaveBeenCalledTimes(1));
  });

  it("goes on past a space in a file's name, and lets go of the prompt's own words", async () => {
    renderComposer();
    const input = textarea();
    typeInto(input, "open @src/with");
    await waitFor(() => expect(option(/src\/with space\.ts/)).not.toBeNull(), { timeout: 1_000 });
    typeInto(input, "open @src/with sp");
    expect(option(/src\/with space\.ts/)).not.toBeNull();
    fireEvent.keyDown(input, { key: "Enter" });
    runAnimationFrames();
    expect(input.value).toBe('open @"src/with space.ts" ');

    typeInto(input, "open @docs/ux.md");
    await waitFor(() => expect(option(/docs\/ux\.md/)).not.toBeNull(), { timeout: 1_000 });
    typeInto(input, "open @docs/ux.md and");
    expect(screen.queryByRole("listbox")).toBeNull();
  });

  it("sends a message that is a path, whose slash is no command", async () => {
    mock.sendMessage.mockResolvedValue("sent");
    renderComposer();
    const input = textarea();
    typeInto(input, "/tmp/build.sh");
    expect(screen.queryByRole("listbox")).toBeNull();
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() =>
      expect(mock.sendMessage).toHaveBeenCalledWith(THREAD, "/tmp/build.sh", [], expect.anything()),
    );
  });

  it("closes on Escape, leaves the typed text, then normal keys work again", async () => {
    mock.sendMessage.mockResolvedValue("sent");
    renderComposer();
    const input = textarea();
    typeInto(input, "@comp");
    await waitFor(() => expect(option(/Composer\.tsx/)).not.toBeNull(), { timeout: 1_000 });

    fireEvent.keyDown(input, { key: "Escape" });
    expect(screen.queryByRole("listbox")).toBeNull();
    expect(input.value).toBe("@comp");

    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() =>
      expect(mock.sendMessage).toHaveBeenCalledWith(
        THREAD,
        "@comp",
        [],
        expect.objectContaining({ steer: false }),
      ),
    );
  });

  it("keeps the attach button usable and both buttons named while offline", () => {
    mock.state.connection.status = "offline";
    renderComposer();
    const attach = screen.getByRole("button", { name: "Attach files" });
    const mention = screen.getByRole("button", {
      name: "Mention a file, thread, project or model",
    });
    expect(attach.hasAttribute("disabled") || attach.hasAttribute("aria-disabled")).toBe(false);
    expect(mention.hasAttribute("disabled")).toBe(true);
  });

  it("opens from the @ button", async () => {
    renderComposer();
    fireEvent.click(
      screen.getByRole("button", { name: "Mention a file, thread, project or model" }),
    );

    expect(await screen.findByRole("listbox", { name: "Mention" })).toBeTruthy();
    expect(textarea().value).toBe("@");
  });

  it("puts the @ button's mark after a draft nobody was in yet", () => {
    writeThreadDraft(HOST, THREAD, "look at");
    renderComposer();
    fireEvent.click(screen.getByRole("button", { name: /^Mention/ }));
    expect(textarea().value).toBe("look at @");
  });

  it("separates the @ button from a word and keeps the menu usable", async () => {
    renderComposer();
    const input = textarea();
    typeInto(input, "ask");

    fireEvent.click(
      screen.getByRole("button", { name: "Mention a file, thread, project or model" }),
    );
    runAnimationFrames();
    expect(input.value).toBe("ask @");
    expect(await screen.findByRole("listbox", { name: "Mention" })).toBeTruthy();

    // The next keystroke filters instead of closing the menu.
    typeInto(input, "ask @read");
    expect(await screen.findByRole("option", { name: /README\.md/ })).toBeTruthy();
  });

  it("keeps the word after the caret out of the mention", async () => {
    renderComposer();
    const input = textarea();
    // The caret sits inside "Review this part", just before "this".
    typeInto(input, "Review this part", 7);

    fireEvent.click(
      screen.getByRole("button", { name: "Mention a file, thread, project or model" }),
    );
    runAnimationFrames();
    expect(input.value).toBe("Review @ this part");
    expect(input.selectionStart).toBe(8);
    await waitFor(() => expect(option(/README\.md/)).not.toBeNull());

    fireEvent.keyDown(input, { key: "Enter" });
    runAnimationFrames();
    expect(input.value).toBe("Review @README.md this part");
  });

  it("accepts only rows computed for the query on screen", async () => {
    renderComposer();
    const input = textarea();
    typeInto(input, "@");
    // Under an empty query README.md is the highlighted row.
    await waitFor(() => expect(option(/README\.md/)).not.toBeNull());
    expect(within(screen.getByRole("listbox")).getAllByRole("option")[0]?.textContent).toContain(
      "README.md",
    );

    // Change the query and press Enter in one batch, so the component has not
    // re-rendered between the two events. The rank for the new query must be
    // used - a different file from the one highlighted under the old query.
    act(() => {
      typeAndPressInOneBatch(input, "@doc", "Enter");
    });
    runAnimationFrames();

    expect(input.value).toBe("@docs/ux.md ");
    expect(option(/README\.md/)).toBeNull();
  });

  it("offers a quiet footer when the index hit a cap", async () => {
    stubWorkspaceFiles(WORKSPACE_FILES, true);
    renderComposer();
    const input = textarea();
    typeInto(input, "@");
    await waitFor(() => expect(screen.getByText("Showing the first 5 files.")).toBeTruthy());

    typeInto(input, "@nothing-matches");
    expect(await screen.findByText("No files match “nothing-matches”.")).toBeTruthy();
    expect(screen.getByText("Showing the first 5 files.")).toBeTruthy();
  });

  it("gives every option an id, announces the highlight and scrolls it into view", async () => {
    const scrollIntoView = vi.fn();
    (Element.prototype as unknown as { scrollIntoView: unknown }).scrollIntoView = scrollIntoView;
    renderComposer();
    const input = textarea();
    typeInto(input, "@");
    await waitFor(() => expect(option(/README\.md/)).not.toBeNull());

    const first = screen.getByRole("option", { name: /README\.md/ });
    expect(first.id).toBe(`composer-menu-${THREAD}-option-0`);
    expect(input.getAttribute("aria-activedescendant")).toBe(`composer-menu-${THREAD}-option-0`);
    expect(within(screen.getByRole("listbox")).getAllByRole("option")[1]?.id).toBe(
      `composer-menu-${THREAD}-option-1`,
    );

    fireEvent.keyDown(input, { key: "ArrowDown" });
    expect(input.getAttribute("aria-activedescendant")).toBe(`composer-menu-${THREAD}-option-1`);
    expect(scrollIntoView).toHaveBeenCalledWith({ block: "nearest" });
  });

  it("does not open or move during IME composition", async () => {
    renderComposer();
    const input = textarea();
    fireEvent.compositionStart(input);
    fireEvent.change(input, { target: { value: "@に" } });
    input.setSelectionRange(2, 2);
    fireEvent.select(input);

    expect(screen.queryByRole("listbox")).toBeNull();
    fireEvent.keyDown(input, { key: "ArrowDown", isComposing: true });
    expect(screen.queryByRole("listbox")).toBeNull();

    fireEvent.compositionEnd(input);
  });

  it("keeps Shift+Enter as a newline while the picker is open", async () => {
    renderComposer();
    const input = textarea();
    typeInto(input, "@read");
    await waitFor(() => expect(option(/README\.md/)).not.toBeNull(), { timeout: 1_000 });

    const shiftEnter = createEvent.keyDown(input, { key: "Enter", shiftKey: true });
    fireEvent(input, shiftEnter);
    runAnimationFrames();
    // The textarea's own default newline is untouched: no row was accepted and
    // the key was not swallowed on the way.
    expect(shiftEnter.defaultPrevented).toBe(false);
    expect(input.value).toBe("@read");
    expect(screen.queryByRole("listbox", { name: "Mention" })).not.toBeNull();

    fireEvent.keyDown(input, { key: "Enter" });
    runAnimationFrames();
    expect(input.value).toBe("@README.md ");
  });

  it("points the popover at the caret's visible line when the textarea is scrolled", async () => {
    // jsdom has no layout: the mirror's caret sits 120 px down the content and
    // the wrapper is 200 px tall. With 40 px scrolled away the caret line is
    // 80 px down, so the popover sits 126 px above the wrapper's bottom.
    vi.spyOn(HTMLElement.prototype, "offsetTop", "get").mockImplementation(function (
      this: HTMLElement,
    ) {
      return this.tagName === "SPAN" ? 120 : 0;
    });
    vi.spyOn(Element.prototype, "clientHeight", "get").mockImplementation(function (this: Element) {
      return this.classList.contains("q-comp-in") ? 200 : 0;
    });

    renderComposer();
    const input = textarea();
    input.scrollTop = 40;
    typeInto(input, "@");

    const menu = (await screen.findByRole("listbox", { name: "Mention" })).parentElement;
    expect(menu?.className).toContain("q-comp-menu");
    await waitFor(() => expect((menu as HTMLElement).style.bottom).toBe("126px"));
  });

  it("anchors to the real caret inside a scrolled, wrapped token", async () => {
    // The marker's distance from the mirror's top follows the text after it.
    // Looking at the token end instead of the selection would measure less
    // text and put the popover on the wrong line.
    vi.spyOn(HTMLElement.prototype, "offsetTop", "get").mockImplementation(function (
      this: HTMLElement,
    ) {
      return this.tagName === "SPAN" ? (this.textContent?.length ?? 0) * 10 : 0;
    });
    vi.spyOn(Element.prototype, "clientHeight", "get").mockImplementation(function (this: Element) {
      return this.classList.contains("q-comp-in") ? 400 : 0;
    });

    renderComposer();
    const input = textarea();
    input.scrollTop = 30;
    // The caret is after "do" in "@docs"; the token runs to "next".
    typeInto(input, "a @docs next", 4);

    const menu = (await screen.findByRole("listbox", { name: "Mention" })).parentElement;
    // "ocs next" is 80 px down; 30 px is scrolled away; 400 - 50 + 6 = 356.
    await waitFor(() => expect((menu as HTMLElement).style.bottom).toBe("356px"));
  });

  it("copies computed styles to the mirror under CSS property names", async () => {
    renderComposer();
    const getPropertyValue = vi.fn((property: string) =>
      property === "line-height" ? "21px" : property === "font-size" ? "13px" : "",
    );
    vi.spyOn(window, "getComputedStyle").mockReturnValue({
      getPropertyValue,
      lineHeight: "21px",
    } as unknown as CSSStyleDeclaration);

    typeInto(textarea(), "@read");
    await waitFor(() => expect(option(/README\.md/)).not.toBeNull());

    // Chromium's getPropertyValue ignores camelCase names, so the mirror must
    // ask for the CSS spelling of every property it copies.
    expect(getPropertyValue).toHaveBeenCalledWith("font-family");
    expect(getPropertyValue).toHaveBeenCalledWith("font-size");
    expect(getPropertyValue).toHaveBeenCalledWith("line-height");
    expect(getPropertyValue).toHaveBeenCalledWith("padding-left");
    expect(getPropertyValue).not.toHaveBeenCalledWith("fontFamily");
  });

  it("opens below the caret by the measured line height", async () => {
    // The composer's line height is not the 21 px fallback.
    vi.spyOn(window, "getComputedStyle").mockReturnValue({
      getPropertyValue: (property: string) => (property === "line-height" ? "34px" : ""),
      lineHeight: "34px",
    } as unknown as CSSStyleDeclaration);
    // The caret sits 120 px down a 200 px composer; a 200 px menu above it
    // does not fit, so it opens below the caret line.
    vi.spyOn(HTMLElement.prototype, "offsetTop", "get").mockImplementation(function (
      this: HTMLElement,
    ) {
      return this.tagName === "SPAN" ? 120 : 0;
    });
    vi.spyOn(Element.prototype, "clientHeight", "get").mockImplementation(function (this: Element) {
      return this.classList.contains("q-comp-in") ? 200 : 0;
    });
    vi.spyOn(HTMLElement.prototype, "offsetHeight", "get").mockImplementation(function (
      this: HTMLElement,
    ) {
      return this.classList.contains("q-comp-menu") ? 200 : 0;
    });
    vi.spyOn(HTMLElement.prototype, "offsetWidth", "get").mockImplementation(function (
      this: HTMLElement,
    ) {
      return this.classList.contains("q-comp-menu") ? 200 : 0;
    });
    vi.spyOn(HTMLElement.prototype, "offsetParent", "get").mockImplementation(function (
      this: HTMLElement,
    ) {
      return this.classList.contains("q-comp-menu") ? document.body : null;
    });
    vi.spyOn(Element.prototype, "getBoundingClientRect").mockImplementation(function (
      this: Element,
    ) {
      return this === document.body ? domRect(0, 0, 400, 200) : domRect(0, 0, 0, 0);
    });
    vi.spyOn(window, "innerHeight", "get").mockReturnValue(600);

    renderComposer();
    typeInto(textarea(), "@read");

    const menu = (await screen.findByRole("listbox", { name: "Mention" })).parentElement;
    await waitFor(() => expect((menu as HTMLElement).style.top).toBe("158px"));
    // 120 (caret) + 34 (line) + 4, not 120 + 21 + 4.
    expect((menu as HTMLElement).style.top).not.toBe("145px");
  });

  it("shows the read error instead of claiming an empty workspace", async () => {
    fileLister = async () => {
      throw new Error("The workspace could not be read.");
    };
    renderComposer();
    typeInto(textarea(), "@");

    expect(await screen.findByText("The workspace could not be read.")).toBeTruthy();
    expect(screen.queryByText("No files in code.")).toBeNull();
  });

  it("shows an empty workspace and an empty filter state", async () => {
    stubWorkspaceFiles([]);
    renderComposer();
    const input = textarea();
    typeInto(input, "@");
    expect(await screen.findByText("No files in code.")).toBeTruthy();

    typeInto(input, "@zzz");
    expect(await screen.findByText("No files match “zzz”.")).toBeTruthy();
  });

  it("uses the folder-less sentences in a chat thread, not the host's name", async () => {
    stubWorkspaceFiles([]);
    renderComposer({ workspace_path: "" });
    const input = textarea();
    typeInto(input, "@");
    expect(
      await screen.findByText("This chat has no project folder, so there are no files to mention."),
    ).toBeTruthy();
    expect(screen.queryByText(`No files in ${HOST}.`)).toBeNull();

    typeInto(input, "#");
    expect(
      await screen.findByText(
        "This chat has no project folder, so there are no pull requests to mention.",
      ),
    ).toBeTruthy();
  });
});

describe("Composer / command menu", () => {
  it("opens only when / is the first character", async () => {
    renderComposer();
    const input = textarea();
    typeInto(input, "say /stop");
    await act(async () => {
      await Promise.resolve();
    });
    expect(screen.queryByRole("listbox")).toBeNull();

    typeInto(input, "/");
    expect(await screen.findByRole("listbox", { name: "Commands" })).toBeTruthy();
    expect(option(/Stop the turn/)).not.toBeNull();
    expect(option(/Open the terminal/)).not.toBeNull();
    expect(option(/New thread/)).not.toBeNull();
  });

  it("relabels an open menu when the language changes", async () => {
    renderComposer();
    typeInto(textarea(), "/");
    expect(await screen.findByRole("listbox", { name: "Commands" })).toBeTruthy();
    expect(option(/New thread/)).not.toBeNull();

    try {
      await act(() => setLocalePreference("es"));
      expect(option(/Nuevo hilo/)).not.toBeNull();
      expect(option(/New thread/)).toBeNull();
    } finally {
      await act(() => setLocalePreference("system"));
    }
  });

  it("runs the highlighted rein action and clears the slash text", async () => {
    renderComposer();
    const input = textarea();
    typeInto(input, "/term");
    await waitFor(() => expect(option(/Open the terminal/)).not.toBeNull());

    fireEvent.keyDown(input, { key: "Enter" });
    runAnimationFrames();

    expect(mock.toggleTerminal).toHaveBeenCalledTimes(1);
    expect(input.value).toBe("");
    expect(readThreadDraft(HOST, THREAD)).toBe("");
    expect(mock.sendMessage).not.toHaveBeenCalled();
  });

  it("runs the command ranked for the query on screen, not the old row", async () => {
    renderComposer();
    const input = textarea();
    typeInto(input, "/");
    // Under the empty query the highlighted row is Stop the turn.
    await waitFor(() => expect(option(/Stop the turn/)).not.toBeNull());

    // Type the rest of the query and press Enter before React re-renders.
    act(() => {
      typeAndPressInOneBatch(input, "/term", "Enter");
    });
    runAnimationFrames();

    expect(mock.toggleTerminal).toHaveBeenCalledTimes(1);
    expect(mock.interruptThread).not.toHaveBeenCalled();
    expect(input.value).toBe("");
    expect(readThreadDraft(HOST, THREAD)).toBe("");
  });

  it("keeps the slash text when nothing matches the query on screen", async () => {
    renderComposer();
    const input = textarea();
    typeInto(input, "/");
    await waitFor(() => expect(option(/Stop the turn/)).not.toBeNull());

    act(() => {
      typeAndPressInOneBatch(input, "/zzz", "Enter");
    });
    runAnimationFrames();

    expect(mock.interruptThread).not.toHaveBeenCalled();
    expect(mock.toggleTerminal).not.toHaveBeenCalled();
    expect(input.value).toBe("/zzz");
    expect(readThreadDraft(HOST, THREAD)).toBe("/zzz");
  });

  it("does not run a command once the live text is no longer one", async () => {
    renderComposer();
    const input = textarea();
    typeInto(input, "/");
    await waitFor(() => expect(option(/Stop the turn/)).not.toBeNull());

    // `/` becomes `@` and Enter lands before React re-renders the rows. The
    // command menu's row must not accept text that is now a file query.
    act(() => {
      typeAndPressInOneBatch(input, "@", "Enter");
    });
    runAnimationFrames();

    expect(mock.interruptThread).not.toHaveBeenCalled();
    expect(mock.toggleTerminal).not.toHaveBeenCalled();
    expect(mock.openNewThread).not.toHaveBeenCalled();
    expect(mock.setPanelTab).not.toHaveBeenCalled();
    expect(mock.toggleView).not.toHaveBeenCalled();
    expect(mock.sendMessage).not.toHaveBeenCalled();
    expect(input.value).toBe("@");
    expect(readThreadDraft(HOST, THREAD)).toBe("@");
  });

  it("offers Stop the turn only while the thread is working", async () => {
    const view = renderComposer();
    const input = textarea();
    typeInto(input, "/stop");
    expect(await screen.findByRole("option", { name: /Stop the turn/ })).toBeTruthy();
    fireEvent.keyDown(input, { key: "Enter" });
    expect(mock.interruptThread).toHaveBeenCalledWith(THREAD);
    mock.interruptThread.mockReset();

    view.rerender(
      <WorkspaceFilesContext.Provider value={fileLister}>
        <Composer summary={{ ...summary, tab: "done" }} />
      </WorkspaceFilesContext.Provider>,
    );
    const second = textarea();
    typeInto(second, "/stop");
    expect(await screen.findByRole("listbox", { name: "Commands" })).toBeTruthy();
    expect(screen.queryByRole("option", { name: /Stop the turn/ })).toBeNull();
  });

  it("starts a new thread in this workspace", async () => {
    renderComposer();
    const input = textarea();
    typeInto(input, "/new");
    await waitFor(() => expect(option(/New thread/)).not.toBeNull());
    fireEvent.keyDown(input, { key: "Enter" });
    expect(mock.openNewThread).toHaveBeenCalledWith({ host: HOST, workspace: "~/code" });
    expect(input.value).toBe("");
  });

  it("does not pull focus back after a command that opens a dialog", async () => {
    renderComposer();
    const input = textarea();
    typeInto(input, "/new");
    await waitFor(() => expect(option(/New thread/)).not.toBeNull());
    const focus = vi.spyOn(input, "focus");

    fireEvent.keyDown(input, { key: "Enter" });
    runAnimationFrames();

    expect(mock.openNewThread).toHaveBeenCalled();
    expect(focus).not.toHaveBeenCalled();
  });

  it("shows an empty command state and keeps Enter from sending", async () => {
    renderComposer();
    const input = textarea();
    typeInto(input, "/zzz");
    expect(await screen.findByText("No commands match “zzz”.")).toBeTruthy();
    fireEvent.keyDown(input, { key: "Enter" });
    expect(mock.sendMessage).not.toHaveBeenCalled();
    expect(input.value).toBe("/zzz");
  });

  it("opens the phone panel sheet for Changes and Subagents on a phone", async () => {
    mock.state.ui.phone = true;
    const seen: string[] = [];
    const listener = (event: Event) => {
      seen.push((event as CustomEvent<string>).detail);
    };
    window.addEventListener("rein:phone-panel", listener);
    try {
      renderComposer();
      const input = textarea();
      typeInto(input, "/chan");
      await waitFor(() => expect(option(/Open changes/)).not.toBeNull());
      fireEvent.keyDown(input, { key: "Enter" });

      typeInto(input, "/sub");
      await waitFor(() => expect(option(/Open subagents/)).not.toBeNull());
      fireEvent.keyDown(input, { key: "Enter" });

      expect(seen).toEqual(["changes", "subagents"]);
      expect(mock.setPanelTab).not.toHaveBeenCalled();
    } finally {
      window.removeEventListener("rein:phone-panel", listener);
    }
  });

  it("still opens the desktop panel tab from the / menu", async () => {
    renderComposer();
    const input = textarea();
    typeInto(input, "/chan");
    await waitFor(() => expect(option(/Open changes/)).not.toBeNull());
    fireEvent.keyDown(input, { key: "Enter" });
    expect(mock.setPanelTab).toHaveBeenCalledWith("changes");
  });

  it("does not pull focus back after a phone command opens the sheet", async () => {
    mock.state.ui.phone = true;
    renderComposer();
    const input = textarea();
    typeInto(input, "/chan");
    await waitFor(() => expect(option(/Open changes/)).not.toBeNull());
    const focus = vi.spyOn(input, "focus");

    fireEvent.keyDown(input, { key: "Enter" });
    runAnimationFrames();

    expect(focus).not.toHaveBeenCalled();
  });

  it("does not offer the IDE from the phone / menu", async () => {
    mock.state.ui.phone = true;
    renderComposer();
    const input = textarea();
    typeInto(input, "/");

    await waitFor(() => expect(option(/Open changes/)).not.toBeNull());
    // The phone shell never renders the IDE view, so offering it would only
    // persist a layout the phone cannot show.
    expect(option(/Open the IDE/)).toBeNull();
    expect(option(/Back to the thread/)).toBeNull();
    expect(mock.toggleView).not.toHaveBeenCalled();
  });

  it("places the phone sheet inside the visible viewport and above the composer", async () => {
    mock.state.ui.phone = true;
    // The keyboard leaves the composer at 700 px, below a visible viewport
    // that ends at 600 px. A sheet pinned to the composer's top would run
    // under the keyboard.
    vi.stubGlobal("visualViewport", {
      height: 600,
      offsetTop: 0,
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
    });
    vi.spyOn(HTMLElement.prototype, "offsetParent", "get").mockImplementation(function (
      this: HTMLElement,
    ) {
      return this.classList.contains("q-comp-sheet") ? document.body : null;
    });
    vi.spyOn(Element.prototype, "getBoundingClientRect").mockImplementation(function (
      this: Element,
    ) {
      // The composer fieldset: top 700, bottom 796.
      if (this === document.body) return domRect(0, 700, 390, 96);
      return domRect(0, 0, 0, 0);
    });

    renderComposer();
    const input = textarea();
    typeInto(input, "@read");

    const sheet = await screen.findByRole("dialog", { name: "Mention" });
    await waitFor(() => expect(sheet.style.bottom).toBe("204px"));
    // Bottom edge 796 - 204 = 592, 8 px above the visible viewport's bottom
    // (600), not at the composer's top (700). The sheet keeps 584 px on screen.
    expect(sheet.style.maxHeight).toBe("584px");
    expect(sheet.className).toContain("q-ph-sheet");
    expect(sheet.className).toContain("q-comp-sheet");
    // Geometry: the container's bottom is 796, so the sheet's top edge in
    // viewport coordinates is 796 - 204 - 584 = 8 and its bottom edge is 592,
    // which is above the composer (700) and inside the visible viewport (600).
    const containerBottom = 796;
    const sheetTop = containerBottom - Number.parseFloat(sheet.style.bottom) - 584;
    const sheetBottom = containerBottom - Number.parseFloat(sheet.style.bottom);
    expect(sheetTop).toBeGreaterThanOrEqual(0);
    expect(sheetBottom).toBeLessThanOrEqual(600);
    expect(sheetBottom).toBeLessThan(700);
    expect(within(sheet).getByText("Files in code")).toBeTruthy();

    fireEvent.click(await within(sheet).findByRole("option", { name: /README\.md/ }));
    runAnimationFrames();
    expect(input.value).toBe("@README.md ");
    expect(screen.queryByRole("dialog", { name: "Mention" })).toBeNull();
  });

  it("keeps the phone sheet closed after Done, like Escape", async () => {
    mock.state.ui.phone = true;
    renderComposer();
    const input = textarea();
    typeInto(input, "@read");

    const sheet = await screen.findByRole("dialog", { name: "Mention" });
    fireEvent.click(within(sheet).getByRole("button", { name: "Done" }));
    expect(screen.queryByRole("dialog", { name: "Mention" })).toBeNull();

    // The same @token stays dismissed on the next keystroke, as with Esc.
    typeInto(input, "@rea");
    await act(async () => {
      await Promise.resolve();
    });
    expect(screen.queryByRole("dialog", { name: "Mention" })).toBeNull();
  });
});

describe("Composer rewind restore", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mock.restoredAttachments.length = 0;
    mock.state.ui.composerRestores = [];
  });

  it("renders a restored attachment and sends it with the prompt", async () => {
    const attachment = {
      id: "a".repeat(64),
      name: "notes.txt",
      mime: "text/plain",
      size: 12,
      local_path: "/tmp/notes.txt",
    };
    mock.state.ui.composerRestores = [
      {
        threadId: THREAD,
        token: 11,
        prompt: "the edited prompt",
        attachments: [attachment],
      },
    ];
    mock.sendMessage.mockResolvedValue("sent");
    renderComposer();
    runAnimationFrames();

    expect(await screen.findByText("notes.txt")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Send reply" }));
    await waitFor(() =>
      expect(mock.sendMessage).toHaveBeenCalledWith(
        THREAD,
        "the edited prompt",
        [attachment],
        expect.objectContaining({
          steer: false,
        }),
      ),
    );
  });

  it("puts the restored prompt below the unsent draft and adopts its attachments", () => {
    writeThreadDraft(HOST, THREAD, "my unsent draft");
    mock.state.ui.composerRestores = [
      {
        threadId: THREAD,
        token: 9,
        prompt: "the edited prompt",
        attachments: [],
      },
    ];
    renderComposer();
    runAnimationFrames();
    expect(textarea().value).toBe("my unsent draft\n\nthe edited prompt");
    expect(mock.consumeComposerRestore).toHaveBeenCalledWith(9);
  });

  it("adopts the restored prompt once under StrictMode", () => {
    mock.state.ui.composerRestores = [
      {
        threadId: THREAD,
        token: 12,
        prompt: "the edited prompt",
        attachments: [],
      },
    ];
    render(
      <StrictMode>
        <WorkspaceFilesContext.Provider value={fileLister}>
          <Composer summary={summary} />
        </WorkspaceFilesContext.Provider>
      </StrictMode>,
    );
    runAnimationFrames();
    expect(textarea().value).toBe("the edited prompt");
    expect(mock.restoreAttachments).toHaveBeenCalledTimes(1);
    mock.state.ui.composerRestores = [];
  });

  it("keeps the draft alone when the restore belongs to another thread", () => {
    writeThreadDraft(HOST, THREAD, "my unsent draft");
    mock.state.ui.composerRestores = [
      {
        threadId: "other_thread",
        token: 10,
        prompt: "elsewhere",
        attachments: [],
      },
    ];
    renderComposer();
    runAnimationFrames();
    expect(textarea().value).toBe("my unsent draft");
    expect(mock.consumeComposerRestore).not.toHaveBeenCalled();
    mock.state.ui.composerRestores = [];
  });
});

describe("follow-up behaviour and queued messages", () => {
  const queuedMessage = (id: string, text: string) => ({
    message_id: id,
    text,
    attachments: [] as Attachment[],
    queued_at: "2026-01-01T00:00:00.000Z",
    steerable: true,
    delivery_unknown: false,
  });

  const running: Partial<ThreadSummary> = {
    agent_state: "thinking",
    active_turn_id: "turn_running",
    steer: true,
    queued_count: 0,
    queue_revision: 0,
  };

  /**
   * Renders a running thread with the queue rows the store cache holds.
   *
   * The summary only counts the queue, so the rows are seeded where the
   * component reads them: `state.queues`, keyed by thread.
   */
  const showQueued = (
    overrides: Partial<ThreadSummary> = {},
    queue: Array<ReturnType<typeof queuedMessage> & { revision?: number }> = [],
  ) => {
    mock.state.queues = {
      ...mock.state.queues,
      [THREAD]: { queued: queue, total: queue.length, revision: 1 },
    };
    return (
      <WorkspaceFilesContext.Provider value={fileLister}>
        <Composer
          summary={{
            ...summary,
            ...running,
            ...overrides,
            queued_count: queue.length,
          }}
        />
      </WorkspaceFilesContext.Provider>
    );
  };

  beforeEach(() => {
    mock.sendMessage.mockResolvedValue("sent");
    mock.editQueuedMessage.mockResolvedValue(true);
    setFollowUpBehavior("queue");
    setMultilineEnter(false);
  });

  afterEach(() => {
    setFollowUpBehavior("queue");
    setMultilineEnter(false);
  });

  it("steers the turn on screen at the press, not one that started during the file check", async () => {
    setFollowUpBehavior("steer");
    let release: () => void = () => undefined;
    mock.prepare.hold = new Promise<void>((resolve) => {
      release = resolve;
    });
    const view = render(showQueued({ active_turn_id: "turn_a" }));
    fireEvent.change(textarea(), { target: { value: "about this turn" } });
    fireEvent.keyDown(textarea(), { key: "Enter" });
    await waitFor(() => expect(mock.prepare.calls).toHaveLength(1));

    // Turn A ends and turn B starts while the attachments are checked.
    view.rerender(showQueued({ active_turn_id: "turn_b" }));
    await act(async () => release());

    await waitFor(() => expect(mock.sendMessage).toHaveBeenCalledTimes(1));
    expect(mock.sendMessage).toHaveBeenLastCalledWith(
      THREAD,
      "about this turn",
      [],
      expect.objectContaining({
        steer: true,
        observedTurnId: "turn_a",
      }),
    );
  });

  it("shows Queue while running and sends the opposite action with Cmd/Ctrl+Enter", async () => {
    render(showQueued());
    const input = textarea();

    // The empty box's slot is Stop; text makes it Queue.
    expect(screen.getByRole("button", { name: "Stop" }).dataset.action).toBe("stop");
    fireEvent.change(input, { target: { value: "follow up" } });
    expect(screen.getByRole("button", { name: "Send reply" }).dataset.action).toBe("queue");
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() =>
      expect(mock.sendMessage).toHaveBeenLastCalledWith(
        THREAD,
        "follow up",
        [],
        expect.objectContaining({
          steer: false,
        }),
      ),
    );
    await waitFor(() => expect(input.value).toBe(""));

    fireEvent.change(input, { target: { value: "steer this" } });
    fireEvent.keyDown(input, { key: "Enter", ctrlKey: true });
    await waitFor(() =>
      expect(mock.sendMessage).toHaveBeenLastCalledWith(
        THREAD,
        "steer this",
        [],
        expect.objectContaining({
          steer: true,
          observedTurnId: "turn_running",
        }),
      ),
    );
    // While a turn runs, Cmd/Ctrl+Enter keeps its meaning and stays put.
    expect(flow.planSendAndNext).not.toHaveBeenCalled();
  });

  it("shows Queue, not Steer, while the computer is out of reach (ADR-093)", async () => {
    setFollowUpBehavior("steer");
    mock.state.connection.status = "offline";
    mock.sendMessage.mockResolvedValue("queued");
    render(showQueued());
    const send = screen.getByRole("button", { name: "Send reply" });

    // A press would queue, so the button says so.
    expect(send.dataset.action).toBe("queue");
    fireEvent.change(textarea(), { target: { value: "later" } });
    fireEvent.keyDown(textarea(), { key: "Enter" });
    await waitFor(() =>
      expect(mock.sendMessage).toHaveBeenLastCalledWith(
        THREAD,
        "later",
        [],
        expect.objectContaining({ steer: false }),
      ),
    );
  });

  it("queues until the daemon says the prompt was accepted", () => {
    setFollowUpBehavior("steer");
    render(
      showQueued({ turn_controls: { steer_ready: false, stopping: false, queue_held: false } }),
    );
    // The empty box's slot is Stop (ADR-180); a reply shows what it would do.
    fireEvent.change(textarea(), { target: { value: "into the turn" } });
    expect(screen.getByRole("button", { name: "Send reply" }).dataset.action).toBe("queue");
  });

  it("shows Steer when the client default is Steer and the agent can take it", async () => {
    setFollowUpBehavior("steer");
    render(showQueued());
    const input = textarea();

    fireEvent.change(input, { target: { value: "into the turn" } });
    expect(screen.getByRole("button", { name: "Send reply" }).dataset.action).toBe("steer");
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() =>
      expect(mock.sendMessage).toHaveBeenLastCalledWith(
        THREAD,
        "into the turn",
        [],
        expect.objectContaining({
          steer: true,
          observedTurnId: "turn_running",
        }),
      ),
    );
    await waitFor(() => expect(input.value).toBe(""));

    // Cmd/Ctrl+Enter is the opposite action, so it queues.
    fireEvent.change(input, { target: { value: "wait a turn" } });
    fireEvent.keyDown(input, { key: "Enter", ctrlKey: true });
    await waitFor(() =>
      expect(mock.sendMessage).toHaveBeenLastCalledWith(
        THREAD,
        "wait a turn",
        [],
        expect.objectContaining({
          steer: false,
        }),
      ),
    );
  });

  it("never offers Steer for a harness without mid-turn input", async () => {
    setFollowUpBehavior("steer");
    render(showQueued({ steer: false }));
    const input = textarea();

    fireEvent.change(input, { target: { value: "queued" } });
    expect(screen.getByRole("button", { name: "Send reply" }).dataset.action).toBe("queue");
    fireEvent.keyDown(input, { key: "Enter", ctrlKey: true });
    await waitFor(() =>
      expect(mock.sendMessage).toHaveBeenLastCalledWith(
        THREAD,
        "queued",
        [],
        expect.objectContaining({
          steer: false,
        }),
      ),
    );
  });

  it("sends with Cmd/Ctrl+Enter and opposite with Shift when Enter is multiline", async () => {
    setMultilineEnter(true);
    render(showQueued());
    const input = textarea();

    fireEvent.change(input, { target: { value: "one\ntwo" } });
    fireEvent.keyDown(input, { key: "Enter" });
    expect(mock.sendMessage).not.toHaveBeenCalled();

    fireEvent.keyDown(input, { key: "Enter", ctrlKey: true });
    await waitFor(() =>
      expect(mock.sendMessage).toHaveBeenLastCalledWith(
        THREAD,
        "one\ntwo",
        [],
        expect.objectContaining({
          steer: false,
        }),
      ),
    );
    await waitFor(() => expect(input.value).toBe(""));

    fireEvent.change(input, { target: { value: "one\ntwo" } });
    fireEvent.keyDown(input, { key: "Enter", ctrlKey: true, shiftKey: true });
    await waitFor(() =>
      expect(mock.sendMessage).toHaveBeenLastCalledWith(
        THREAD,
        "one\ntwo",
        [],
        expect.objectContaining({
          steer: true,
          observedTurnId: "turn_running",
        }),
      ),
    );
  });

  it("sends a draft of files or chips alone with that chord, not the oldest queued message", () => {
    setMultilineEnter(true);
    mock.sendMessage.mockResolvedValue("sent");
    /** Whether the box takes the chord; the page steers the oldest queued one with it otherwise. */
    const taken = () =>
      !fireEvent.keyDown(textarea(), { key: "Enter", ctrlKey: true, shiftKey: true });
    const running = {
      agent_state: "thinking",
      active_turn_id: "turn_running",
      steer: true,
    } as const;
    renderComposer(running);
    expect(taken()).toBe(false);
    cleanup();
    // Files that are still on their way count too: the draft waits, nothing else goes.
    mock.tray.pending.push({ key: "f", phase: "uploading", name: "notes.txt" });
    renderComposer(running);
    expect(taken()).toBe(true);
    cleanup();
    mock.tray.pending.length = 0;
    writeReferences(referencesKey("thread", HOST, THREAD), [
      { kind: "thread", threadId: "thread_other", title: "Other", host: HOST },
    ]);
    renderComposer(running);
    expect(taken()).toBe(true);
  });

  it("sends and opens the next thread with Cmd/Ctrl+Shift+Enter when Enter is multiline", async () => {
    setMultilineEnter(true);
    mock.sendMessage.mockResolvedValue("sent");
    renderComposer({ agent_state: "idle" });
    const input = textarea();

    // Cmd/Ctrl+Enter is the plain send here: it stays on the thread.
    fireEvent.change(input, { target: { value: "one\ntwo" } });
    fireEvent.keyDown(input, { key: "Enter", metaKey: true });
    await waitFor(() => expect(input.value).toBe(""));
    expect(mock.sendMessage).toHaveBeenCalledTimes(1);
    expect(flow.planSendAndNext).not.toHaveBeenCalled();
    expect(flow.advance).not.toHaveBeenCalled();

    // Adding Shift, with no turn running, sends and moves on.
    fireEvent.change(input, { target: { value: "three" } });
    fireEvent.keyDown(input, { key: "Enter", metaKey: true, shiftKey: true });
    await waitFor(() => expect(flow.advance).toHaveBeenCalledTimes(1));
    expect(flow.planSendAndNext).toHaveBeenCalledWith(THREAD);
    expect(mock.sendMessage).toHaveBeenLastCalledWith(
      THREAD,
      "three",
      [],
      expect.objectContaining({ steer: false }),
    );
    expect(mock.sendMessage.mock.invocationCallOrder[1]).toBeLessThan(
      flow.advance.mock.invocationCallOrder[0] ?? 0,
    );
  });

  it("edits the newest queued message with Option+Up and Cancel restores the draft", () => {
    render(showQueued({}, [queuedMessage("qm_one", "queued words")]));
    const input = textarea();
    fireEvent.change(input, { target: { value: "my draft" } });
    input.setSelectionRange(0, 0);

    fireEvent.keyDown(input, { key: "ArrowUp", altKey: true });
    expect(input.value).toBe("queued words");

    fireEvent.change(input, { target: { value: "edited words" } });
    input.setSelectionRange(0, 0);
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));

    expect(input.value).toBe("my draft");
    expect(readThreadDraft(HOST, THREAD)).toBe("my draft");
    expect(mock.editQueuedMessage).not.toHaveBeenCalled();
  });

  it("keeps the draft's chips when a chip is added while a queued message is open", () => {
    mock.state.threads = {
      thr_a: { ...summary, thread_id: "thr_a", title: "Alpha" },
      thr_b: { ...summary, thread_id: "thr_b", title: "Beta" },
    };
    render(showQueued({}, [queuedMessage("qm_one", "queued words")]));
    const input = textarea();
    const pasteLink = (id: string) =>
      fireEvent.paste(input, {
        clipboardData: { files: [], getData: () => `http://localhost:5173/t/${id}` },
      });
    pasteLink("thr_a");
    input.setSelectionRange(0, 0);
    fireEvent.keyDown(input, { key: "ArrowUp", altKey: true });
    expect(input.value).toBe("queued words");

    pasteLink("thr_b");
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    const chips = screen.getByRole("list", { name: /Referenced threads/ });
    expect(within(chips).getAllByText("Alpha").length).toBeGreaterThan(0);
    expect(within(chips).getAllByText("Beta").length).toBeGreaterThan(0);
  });

  it("saves an edit in place", async () => {
    render(showQueued({}, [queuedMessage("qm_one", "queued words")]));
    const input = textarea();
    input.setSelectionRange(0, 0);
    fireEvent.keyDown(input, { key: "ArrowUp", altKey: true });

    fireEvent.change(input, { target: { value: "edited words" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));

    await waitFor(() =>
      expect(mock.editQueuedMessage).toHaveBeenCalledWith(
        THREAD,
        "qm_one",
        "edited words",
        [],
        undefined,
      ),
    );
  });

  it("keeps an edit of a message changed elsewhere, and replaces that only when asked again", async () => {
    const row = { ...queuedMessage("qm_one", "queued words"), revision: 0 };
    const view = render(showQueued({}, [row]));
    const input = textarea();
    input.setSelectionRange(0, 0);
    fireEvent.keyDown(input, { key: "ArrowUp", altKey: true });
    fireEvent.change(input, { target: { value: "my words" } });

    const theirs = { ...row, text: "their words", revision: 3 };
    mock.editQueuedMessage.mockResolvedValueOnce(theirs);
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(screen.getByText(/Changed elsewhere since/)).toBeTruthy());
    expect(mock.editQueuedMessage).toHaveBeenCalledTimes(1);
    expect(mock.editQueuedMessage).toHaveBeenCalledWith(THREAD, "qm_one", "my words", [], 0);
    view.rerender(showQueued({}, [theirs]));
    expect(input.value).toBe("my words");
    // A reload goes on from the version that was seen.
    expect(queuedEdits.read([HOST, THREAD, "qm_one"])).toMatchObject({
      text: "my words",
      revision: 3,
    });

    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() =>
      expect(mock.editQueuedMessage).toHaveBeenLastCalledWith(THREAD, "qm_one", "my words", [], 3),
    );
  });

  it("keeps the old words typed again over its own save, which replaced them", async () => {
    const row = { ...queuedMessage("qm_one", "A"), revision: 0 };
    let answer: (ok: boolean) => void = () => undefined;
    mock.editQueuedMessage.mockReturnValueOnce(
      new Promise<boolean>((resolve) => {
        answer = resolve;
      }),
    );
    render(showQueued({}, [row]));
    const input = textarea();
    input.setSelectionRange(0, 0);
    fireEvent.keyDown(input, { key: "ArrowUp", altKey: true });
    fireEvent.change(input, { target: { value: "B" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    // Back to A before the answer: that is a change of what is saved by then.
    fireEvent.change(input, { target: { value: "A" } });
    showQueued({}, [{ ...row, text: "B", revision: 1 }]);
    await act(async () => answer(true));
    const kept = { originalText: "B", revision: 1 };
    expect(queuedEdits.read([HOST, THREAD, "qm_one"])).toMatchObject({ ...kept, text: "A" });
    fireEvent.change(input, { target: { value: "C" } });
    fireEvent.change(input, { target: { value: "A" } });
    expect(queuedEdits.read([HOST, THREAD, "qm_one"])).toMatchObject({ ...kept, text: "A" });
  });

  describe("a Save whose box was closed before the answer", () => {
    const place = [HOST, THREAD, "qm_one"];
    /** Saves "saved words" over `row`, types `then`, and closes the box. */
    const saveAndLeave = async (row: ReturnType<typeof queuedMessage>, then: string | null) => {
      let answer: (ok: boolean) => void = () => undefined;
      mock.editQueuedMessage.mockReturnValueOnce(
        new Promise<boolean>((resolve) => {
          answer = resolve;
        }),
      );
      const view = render(showQueued({}, [row]));
      const input = textarea();
      input.setSelectionRange(0, 0);
      fireEvent.keyDown(input, { key: "ArrowUp", altKey: true });
      fireEvent.change(input, { target: { value: "saved words" } });
      fireEvent.click(screen.getByRole("button", { name: "Save" }));
      if (then !== null) fireEvent.change(input, { target: { value: then } });
      view.unmount();
      // The event of the change comes before the answer.
      const saved = { ...row, text: "saved words", revision: 4 };
      showQueued({}, [saved]);
      return { saved, answer: (ok: boolean) => act(async () => answer(ok)) };
    };

    it.each([
      ["newer words", "typed since"],
      ["the words from before", "queued words"],
    ])("keeps %s, as a change of what was saved", async (_what, then) => {
      const row = { ...queuedMessage("qm_one", "queued words"), revision: 3 };
      const { answer } = await saveAndLeave(row, then);
      await answer(true);
      expect(queuedEdits.read(place)).toEqual({
        messageId: "qm_one",
        originalText: "saved words",
        text: then,
        revision: 4,
      });
    });

    it("keeps nothing when nothing was typed since, and closes the box that came back", async () => {
      const row = { ...queuedMessage("qm_one", "queued words"), revision: 3 };
      const { saved, answer } = await saveAndLeave(row, null);
      render(showQueued({}, [saved]));
      expect(screen.getByRole("button", { name: "Save" })).toBeTruthy();
      await answer(true);
      expect(screen.queryByRole("button", { name: "Save" })).toBeNull();
      expect(queuedEdits.read(place)).toBeNull();
    });
  });

  it("asks before it replaces words that changed while an older daemon named no version", async () => {
    const row = queuedMessage("qm_one", "queued words");
    const view = render(showQueued({}, [row]));
    const input = textarea();
    input.setSelectionRange(0, 0);
    fireEvent.keyDown(input, { key: "ArrowUp", altKey: true });
    fireEvent.change(input, { target: { value: "begun before the update" } });
    // The computer was updated, and another device changed the message.
    view.rerender(showQueued({}, [{ ...row, text: "of the other device", revision: 7 }]));
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(screen.getByText(/Changed elsewhere since/)).toBeTruthy());
    expect(mock.editQueuedMessage).not.toHaveBeenCalled();
    expect(input.value).toBe("begun before the update");
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() =>
      expect(mock.editQueuedMessage).toHaveBeenCalledWith(
        THREAD,
        "qm_one",
        "begun before the update",
        [],
        7,
      ),
    );
  });

  it("knows its own words in the row that a repeated Save meets", async () => {
    const row = { ...queuedMessage("qm_one", "queued words"), revision: 3 };
    render(showQueued({}, [row]));
    const input = textarea();
    input.setSelectionRange(0, 0);
    fireEvent.keyDown(input, { key: "ArrowUp", altKey: true });
    fireEvent.change(input, { target: { value: "saved with no answer" } });
    mock.editQueuedMessage.mockResolvedValueOnce({
      ...row,
      text: "saved with no answer",
      revision: 5,
    });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(screen.queryByRole("button", { name: "Save" })).toBeNull());
    expect(screen.queryByText(/Changed elsewhere since/)).toBeNull();
    expect(queuedEdits.read([HOST, THREAD, "qm_one"])).toBeNull();
  });

  it.each([
    ["one line", "    go()", "go()"],
    ["several lines", "    if ready:\n        go()", "if ready:\n        go()"],
  ])(
    "keeps an edit of %s that differs from another device's in its indentation alone",
    async (_what, mine, theirs) => {
      const row = { ...queuedMessage("qm_one", "queued words"), revision: 3 };
      render(showQueued({}, [row]));
      const input = textarea();
      input.setSelectionRange(0, 0);
      fireEvent.keyDown(input, { key: "ArrowUp", altKey: true });
      fireEvent.change(input, { target: { value: mine } });
      mock.editQueuedMessage.mockResolvedValueOnce({ ...row, text: theirs, revision: 5 });
      fireEvent.click(screen.getByRole("button", { name: "Save" }));
      await waitFor(() => expect(screen.getByText(/Changed elsewhere since/)).toBeTruthy());
      expect(input.value).toBe(mine);
      expect(queuedEdits.read([HOST, THREAD, "qm_one"])).toMatchObject({ text: mine });
    },
  );

  it("does not ask about its own words, saved before the computer was updated", async () => {
    const row = queuedMessage("qm_one", "queued words");
    const view = render(showQueued({}, [row]));
    const input = textarea();
    input.setSelectionRange(0, 0);
    fireEvent.keyDown(input, { key: "ArrowUp", altKey: true });
    fireEvent.change(input, { target: { value: "saved, with the answer lost" } });
    view.rerender(showQueued({}, [{ ...row, text: "saved, with the answer lost", revision: 7 }]));
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(screen.queryByRole("button", { name: "Save" })).toBeNull());
    expect(screen.queryByText(/Changed elsewhere since/)).toBeNull();
  });

  it("goes on from its own save when more was typed meanwhile", async () => {
    const row = { ...queuedMessage("qm_one", "queued words"), revision: 0 };
    let answer: (ok: boolean) => void = () => undefined;
    mock.editQueuedMessage.mockReturnValueOnce(
      new Promise<boolean>((resolve) => {
        answer = resolve;
      }),
    );
    render(showQueued({}, [row]));
    const input = textarea();
    input.setSelectionRange(0, 0);
    fireEvent.keyDown(input, { key: "ArrowUp", altKey: true });
    fireEvent.change(input, { target: { value: "version A" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    fireEvent.change(input, { target: { value: "version B" } });
    // The answer brings the row it saved.
    showQueued({}, [{ ...row, text: "version A", revision: 1 }]);
    await act(async () => answer(true));
    expect(screen.queryByText(/Changed elsewhere since/)).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() =>
      expect(mock.editQueuedMessage).toHaveBeenLastCalledWith(THREAD, "qm_one", "version B", [], 1),
    );
  });

  it("never saves a text-only queued message emptied, which would later send nothing", async () => {
    render(showQueued({}, [queuedMessage("qm_one", "queued words")]));
    const input = textarea();
    input.setSelectionRange(0, 0);
    fireEvent.keyDown(input, { key: "ArrowUp", altKey: true });

    fireEvent.change(input, { target: { value: "  \n " } });
    const save = screen.getByRole("button", { name: "Save" }) as HTMLButtonElement;
    expect(save.disabled).toBe(true);
    fireEvent.keyDown(input, { key: "Enter" });
    fireEvent.click(save);
    await settleSends();
    expect(mock.editQueuedMessage).not.toHaveBeenCalled();
  });

  it("saves an edit that empties a queued message's text but keeps its files", async () => {
    const file = {
      id: "att_one",
      name: "shot.png",
      mime: "image/png",
      size: 10,
      local_path: "/tmp/shot.png",
    };
    render(showQueued({}, [{ ...queuedMessage("qm_one", "queued words"), attachments: [file] }]));
    const input = textarea();
    input.setSelectionRange(0, 0);
    fireEvent.keyDown(input, { key: "ArrowUp", altKey: true });

    fireEvent.change(input, { target: { value: "" } });
    const save = screen.getByRole("button", { name: "Save" }) as HTMLButtonElement;
    expect(save.disabled).toBe(false);
    fireEvent.keyDown(input, { key: "Enter" });

    await waitFor(() =>
      expect(mock.editQueuedMessage).toHaveBeenCalledWith(THREAD, "qm_one", "", [file], undefined),
    );
  });

  it("keeps the draft's files out of an edit, and says which files the message has", async () => {
    const file = {
      id: "att_one",
      name: "wrong.png",
      mime: "image/png",
      size: 10,
      local_path: "/tmp/wrong.png",
    };
    // A file that failed in the draft has nothing to do with the edit.
    mock.tray.pending.push({ key: "bad", phase: "failed", name: "draft-file.txt" });
    mock.tray.blockedReason = "Retry or remove the failed attachment.";
    render(showQueued({}, [{ ...queuedMessage("qm_one", "queued words"), attachments: [file] }]));
    expect(screen.getByText("draft-file.txt")).toBeTruthy();
    const input = textarea();
    input.setSelectionRange(0, 0);
    fireEvent.keyDown(input, { key: "ArrowUp", altKey: true });

    expect(screen.queryByText("draft-file.txt")).toBeNull();
    expect(screen.getByText(/Keeps its file: wrong\.png/)).toBeTruthy();
    const attach = screen.getByRole("button", { name: "Attach files" });
    // Not natively disabled, so its tip can say why.
    expect(attach.getAttribute("aria-disabled")).toBe("true");
    expect(attach.getAttribute("aria-description")).toBeTruthy();
    const shot = new File(["x"], "image.png", { type: "image/png" });
    fireEvent.paste(input, { clipboardData: { files: [shot], getData: () => "" } });
    const composer = input.closest("fieldset") as HTMLElement;
    fireEvent.drop(composer, { dataTransfer: { types: ["Files"], files: [shot] } });
    expect(mock.addFiles).not.toHaveBeenCalled();
    expect(mock.refuseFiles).toHaveBeenCalledTimes(2);

    fireEvent.change(input, { target: { value: "edited words" } });
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() =>
      expect(mock.editQueuedMessage).toHaveBeenCalledWith(
        THREAD,
        "qm_one",
        "edited words",
        [file],
        undefined,
      ),
    );
    // The draft's file is back where it was.
    await waitFor(() => expect(screen.getByText("draft-file.txt")).toBeTruthy());
    expect(mock.discarded).toEqual([]);
  });

  it("keeps newer text typed while a Save acknowledgement is in flight", async () => {
    let resolveSave: (ok: boolean) => void = () => undefined;
    mock.editQueuedMessage.mockReturnValueOnce(
      new Promise<boolean>((resolve) => {
        resolveSave = resolve;
      }),
    );
    render(showQueued({}, [queuedMessage("qm_one", "queued words")]));
    const input = textarea();
    input.setSelectionRange(0, 0);
    fireEvent.keyDown(input, { key: "ArrowUp", altKey: true });

    fireEvent.change(input, { target: { value: "version A" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() =>
      expect(mock.editQueuedMessage).toHaveBeenCalledWith(
        THREAD,
        "qm_one",
        "version A",
        [],
        undefined,
      ),
    );

    // The acknowledgement for A arrives after the person typed B. Closing the
    // editor now would throw B away.
    fireEvent.change(input, { target: { value: "version B" } });
    resolveSave(true);
    await act(async () => {
      await Promise.resolve();
    });

    expect(input.value).toBe("version B");
    expect(screen.getByRole("button", { name: "Save" })).toBeTruthy();
  });

  it("saves once until the answer, whichever button or key asks, then again", async () => {
    let answer: (ok: boolean) => void = () => undefined;
    mock.editQueuedMessage.mockReturnValueOnce(
      new Promise<boolean>((resolve) => {
        answer = resolve;
      }),
    );
    render(showQueued({}, [queuedMessage("qm_one", "queued words")]));
    const input = textarea();
    input.setSelectionRange(0, 0);
    fireEvent.keyDown(input, { key: "ArrowUp", altKey: true });
    fireEvent.change(input, { target: { value: "version A" } });
    const save = () => screen.getByRole("button", { name: "Save" }) as HTMLButtonElement;
    fireEvent.click(save());
    expect(save().disabled).toBe(true);
    fireEvent.change(input, { target: { value: "version B" } });
    fireEvent.keyDown(input, { key: "Enter" });
    await settleSends();
    expect(mock.editQueuedMessage).toHaveBeenCalledTimes(1);

    await act(async () => answer(true));
    expect(input.value).toBe("version B");
    expect(save().disabled).toBe(false);
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() =>
      expect(mock.editQueuedMessage).toHaveBeenLastCalledWith(
        THREAD,
        "qm_one",
        "version B",
        [],
        undefined,
      ),
    );
  });

  it("puts words dictated for the draft there, not in the queued message opened since", () => {
    writeThreadDraft(HOST, THREAD, "a draft");
    render(showQueued({}, [queuedMessage("qm_one", "queued words")]));
    const input = textarea();
    const mic = () => screen.getByRole("button", { name: "Test dictation" });
    expect(mic().dataset.draft).toBe("");
    input.setSelectionRange(0, 0);
    fireEvent.keyDown(input, { key: "ArrowUp", altKey: true });
    expect(mic().dataset.draft).toBe("qm_one");
    fireEvent.click(screen.getByRole("button", { name: "Test late dictation" }));
    expect(input.value).toBe("queued words");
    expect(readThreadDraft(HOST, THREAD)).toBe("a draft\nlate words");
    expect(mock.toastAddedToDraft).toHaveBeenCalledTimes(1);
  });

  it("keeps an open edit when an older summary arrives", () => {
    mock.state.queues = {
      ...mock.state.queues,
      [THREAD]: {
        queued: [queuedMessage("qm_one", "queued words")],
        total: 1,
        revision: 4,
      },
    };
    const view = render(
      showQueued({ queued_count: 1, queue_revision: 4 }, [queuedMessage("qm_one", "queued words")]),
    );
    const input = textarea();
    input.setSelectionRange(0, 0);
    fireEvent.keyDown(input, { key: "ArrowUp", altKey: true });
    fireEvent.change(input, { target: { value: "editing at revision four" } });

    // A summary written before the rows this client holds says nothing waits;
    // it must not end the edit or clear its text.
    view.rerender(
      showQueued({ queued_count: 0, queue_revision: 3 }, [queuedMessage("qm_one", "queued words")]),
    );

    expect(input.value).toBe("editing at revision four");
    expect(screen.getByRole("button", { name: "Save" })).toBeTruthy();
  });

  it("a late Save reply does not close an edit opened after it", async () => {
    let resolveSave: (ok: boolean) => void = () => undefined;
    mock.editQueuedMessage.mockReturnValueOnce(
      new Promise<boolean>((resolve) => {
        resolveSave = resolve;
      }),
    );
    render(
      showQueued({}, [
        queuedMessage("qm_one", "first queued"),
        queuedMessage("qm_two", "second queued"),
      ]),
    );
    const input = textarea();
    const openEdit = (messageId: string, text: string) => {
      act(() => {
        window.dispatchEvent(
          new CustomEvent("rein:edit-queued", {
            detail: {
              threadId: THREAD,
              message: {
                message_id: messageId,
                text,
                attachments: [],
                queued_at: "2026-01-01T00:00:00.000Z",
                steerable: true,
                delivery_unknown: false,
              },
            },
          }),
        );
      });
    };

    openEdit("qm_one", "first queued");
    fireEvent.change(input, { target: { value: "edited qm_one" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(mock.editQueuedMessage).toHaveBeenCalled());

    // While that save is in flight the person opens the other message and
    // starts typing.
    openEdit("qm_two", "second queued");
    fireEvent.change(input, { target: { value: "typing the second" } });

    resolveSave(true);
    await act(async () => {
      await Promise.resolve();
    });

    expect(input.value).toBe("typing the second");
    expect(screen.getByRole("button", { name: "Save" })).toBeTruthy();
  });

  it("does not send the draft with a press on the check mark, when the message starts first", async () => {
    writeThreadDraft(HOST, THREAD, "not finished yet");
    flushDrafts();
    const view = render(showQueued({}, [queuedMessage("qm_one", "queued words")]));
    const button = () => view.container.querySelector("button.q-send") as HTMLElement;
    const input = textarea();
    input.setSelectionRange(0, 0);
    fireEvent.keyDown(input, { key: "ArrowUp", altKey: true });
    const save = button();
    expect(save.dataset.action).toBe("save");
    fireEvent.pointerDown(save);

    view.rerender(showQueued({}, []));
    expect(input.value).toBe("not finished yet");
    // A button of its own, so that a held Space is over with the one it was on.
    expect(button()).not.toBe(save);
    fireEvent.click(button(), { detail: 1 });
    fireEvent.pointerCancel(button());
    await settleSends();
    expect(mock.sendMessage).not.toHaveBeenCalled();
    expect(mock.editQueuedMessage).not.toHaveBeenCalled();
  });

  it("does not save over files that another device changed while the button was down", async () => {
    const files = (id: string) => ({
      ...queuedMessage("qm_one", "queued words"),
      attachments: [{ id, name: "a.txt", mime: "text/plain", size: 1, local_path: "" }],
    });
    const view = render(showQueued({}, [files("one")]));
    const input = textarea();
    input.setSelectionRange(0, 0);
    fireEvent.keyDown(input, { key: "ArrowUp", altKey: true });
    fireEvent.change(input, { target: { value: "better words" } });
    const save = screen.getByRole("button", { name: "Save" });
    fireEvent.keyDown(save, { key: " " });
    view.rerender(showQueued({}, [files("two")]));
    fireEvent.click(save, { detail: 0 });
    await settleSends();
    expect(mock.editQueuedMessage).not.toHaveBeenCalled();
    fireEvent.click(save);
    await waitFor(() =>
      expect(mock.editQueuedMessage).toHaveBeenCalledWith(
        THREAD,
        "qm_one",
        "better words",
        [expect.objectContaining({ id: "two" })],
        undefined,
      ),
    );
  });

  it("ends an edit when the message starts and keeps the text when no draft existed", () => {
    writeThreadDraft(HOST, THREAD, "");
    flushDrafts();
    const view = render(showQueued({}, [queuedMessage("qm_one", "queued words")]));
    const input = textarea();
    input.setSelectionRange(0, 0);
    fireEvent.keyDown(input, { key: "ArrowUp", altKey: true });
    fireEvent.change(input, { target: { value: "changed while it started" } });

    view.rerender(showQueued({}, []));

    expect(input.value).toBe("changed while it started");
    expect(readThreadDraft(HOST, THREAD)).toBe("changed while it started");
    // Stored already: the draft another window goes on typing would else be the later one.
    expect(window.localStorage.getItem(draftStorageKey("thread", HOST, THREAD))).toContain(
      "changed while it started",
    );
  });

  /** Opens the newest queued message and changes its text. */
  function editNewest(text: string): HTMLTextAreaElement {
    const input = textarea();
    input.setSelectionRange(0, 0);
    fireEvent.keyDown(input, { key: "ArrowUp", altKey: true });
    fireEvent.change(input, { target: { value: text } });
    return input;
  }

  it("keeps an unsaved edit across another thread, and never writes it there", () => {
    const rows = [queuedMessage("qm_one", "queued words")];
    writeThreadDraft(HOST, "thread_other", "");
    const view = render(showQueued({ queued_count: 1 }, rows));
    const input = editNewest("half an edit");

    mock.state.queues = {
      ...mock.state.queues,
      thread_other: { queued: [], total: 0, revision: 0 },
    };
    const shown = (overrides: Partial<ThreadSummary>) => (
      <WorkspaceFilesContext.Provider value={fileLister}>
        <Composer summary={{ ...summary, ...overrides }} />
      </WorkspaceFilesContext.Provider>
    );
    view.rerender(shown({ thread_id: "thread_other" }));
    expect(textarea()).toBe(input);
    expect(input.value).toBe("");
    expect(screen.queryByRole("button", { name: "Save" })).toBeNull();
    expect(readThreadDraft(HOST, "thread_other")).toBe("");

    view.rerender(showQueued({ queued_count: 1 }, rows));
    expect(textarea().value).toBe("half an edit");
    expect(screen.getByRole("button", { name: "Save" })).toBeTruthy();

    // The composer going away (the IDE, a reload) keeps it too, and it waits
    // for the queue before it opens.
    view.unmount();
    mock.state.queues = {};
    const again = render(shown({ queued_count: 1 }));
    expect(textarea().value).toBe("");
    again.rerender(showQueued({ queued_count: 1 }, rows));
    expect(textarea().value).toBe("half an edit");
  });

  it("forgets an edit that was saved or cancelled", async () => {
    render(showQueued({}, [queuedMessage("qm_one", "queued words")]));
    editNewest("saved words");
    expect(queuedEdits.read([HOST, THREAD, "qm_one"])?.text).toBe("saved words");
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(queuedEdits.read([HOST, THREAD, "qm_one"])).toBeNull());

    editNewest("other words");
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(queuedEdits.read([HOST, THREAD, "qm_one"])).toBeNull();
  });

  it("stashes a changed edit whose message went while a draft was waiting", () => {
    const view = render(showQueued({}, [queuedMessage("qm_one", "queued words")]));
    fireEvent.change(textarea(), { target: { value: "a draft" } });
    const input = editNewest("changed");
    view.rerender(showQueued({}, []));

    expect(input.value).toBe("a draft");
    const stashes = readStashes(stashKey("thread", HOST, THREAD));
    expect(stashes.map((stash) => stash.text)).toEqual(["changed"]);
    expect(mock.pushToast).toHaveBeenCalledWith(
      expect.objectContaining({ title: expect.stringContaining("Your edit is stashed") }),
    );
  });

  it("keeps the text of an edit whose message went while another thread was open", () => {
    const view = render(showQueued({}, [queuedMessage("qm_one", "queued words")]));
    editNewest("changed elsewhere");
    view.unmount();
    // It started while no window was there, so none is waited for.
    render(showQueued({}, []));
    expect(textarea().value).toBe("changed elsewhere");
    expect(readThreadDraft(HOST, THREAD)).toBe("changed elsewhere");
    expect(queuedEdits.read([HOST, THREAD, "qm_one"])).toBeNull();
  });

  it.each([
    ["leaves an edit to the window it is open in", true, ""],
    ["hands back what no window has open", false, "typed there"],
  ])("%s when its message starts", (_what, isOpenThere, left) => {
    const place = [HOST, THREAD, "qm_one"];
    writeThreadDraft(HOST, THREAD, "");
    vi.useFakeTimers();
    const view = render(showQueued({}, [queuedMessage("qm_one", "queued words")]));
    const theirs = { messageId: "qm_one", originalText: "queued words" };
    queuedEdits.write(place, { ...theirs, text: "typed" });
    view.rerender(showQueued({}, []));
    expect(textarea().value).toBe("");
    // The window it is typed in goes on for a moment, and then hands it back itself.
    queuedEdits.write(place, { ...theirs, text: "typed there" });
    if (isOpenThere) expect(queuedEdits.take(place)?.text).toBe("typed there");
    act(() => void vi.advanceTimersByTime(1_100));
    vi.useRealTimers();
    expect(textarea().value).toBe(left);
    expect(queuedEdits.read(place)).toBeNull();
    writeThreadDraft(HOST, THREAD, "");
  });

  /** Hands the thread words, as Add to chat, Quote and a rewind do. */
  const handOver = (...prompts: string[]) => {
    mock.state.ui.composerRestores = prompts.map((prompt, index) => ({
      threadId: THREAD,
      token: 900 + index,
      prompt,
      attachments: [],
    }));
  };

  it("keeps an open edit when words are added to the thread, which go to the draft", () => {
    const rows = [queuedMessage("qm_one", "queued words")];
    writeThreadDraft(HOST, THREAD, "a draft");
    const view = render(showQueued({}, rows));
    const input = editNewest("half an edit");

    handOver("terminal output", "more output");
    view.rerender(showQueued({}, rows));
    mock.state.ui.composerRestores = [];

    expect(input.value).toBe("half an edit");
    expect(queuedEdits.read([HOST, THREAD, "qm_one"])?.text).toBe("half an edit");
    expect(readThreadDraft(HOST, THREAD)).toBe("a draft\n\nterminal output\n\nmore output");
    // Nothing on screen changed, so it is said.
    expect(mock.toastAddedToDraft).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(input.value).toBe("a draft\n\nterminal output\n\nmore output");
  });

  it("adds words to the next thread, not to the edit left open on the last one", () => {
    const rows = [queuedMessage("qm_one", "queued words")];
    writeThreadDraft(HOST, "thread_other", "");
    const view = render(showQueued({ queued_count: 1 }, rows));
    editNewest("half an edit");
    mock.state.ui.composerRestores = [
      { threadId: "thread_other", token: 950, prompt: "a quote", attachments: [] },
    ];
    view.rerender(
      <WorkspaceFilesContext.Provider value={fileLister}>
        <Composer summary={{ ...summary, thread_id: "thread_other" }} />
      </WorkspaceFilesContext.Provider>,
    );
    mock.state.ui.composerRestores = [];
    expect(textarea().value).toBe("a quote");
    expect(readThreadDraft(HOST, "thread_other")).toBe("a quote");
    expect(queuedEdits.list([HOST, "thread_other"])).toEqual([]);
    expect(queuedEdits.read([HOST, THREAD, "qm_one"])?.text).toBe("half an edit");
    writeThreadDraft(HOST, "thread_other", "");
  });

  const edit = (messageId: string, text: string) =>
    act(() => {
      window.dispatchEvent(
        new CustomEvent("rein:edit-queued", {
          detail: { threadId: THREAD, message: queuedMessage(messageId, text) },
        }),
      );
    });
  const stashed = () => readStashes(stashKey("thread", HOST, THREAD)).map((stash) => stash.text);
  const two = () => [
    queuedMessage("qm_one", "first queued"),
    queuedMessage("qm_two", "second queued"),
  ];

  it("stashes a changed edit when another queued message is opened", () => {
    render(showQueued({}, two()));
    const input = editNewest("changed second");
    edit("qm_one", "first queued");
    expect(input.value).toBe("first queued");
    expect(stashed()).toEqual(["changed second"]);
    expect(mock.pushToast).toHaveBeenCalledWith(
      expect.objectContaining({ title: expect.stringContaining("stashed") }),
    );
    // An unchanged one leaves nothing behind.
    edit("qm_two", "second queued");
    expect(stashed()).toEqual(["changed second"]);
  });

  it("opens an edit again that an older build kept for the thread", () => {
    const text = "changed before the update";
    queuedEdits.write([HOST, THREAD], { messageId: "qm_two", originalText: "second queued", text });
    render(showQueued({}, two()));
    expect(textarea().value).toBe(text);
    edit("qm_one", "first queued");
    expect(stashed()).toEqual([text]);
  });

  it("brings back that edit also when Edit is pressed on its message", () => {
    const text = "changed before the update";
    render(showQueued({}, two()));
    queuedEdits.write([HOST, THREAD], { messageId: "qm_two", originalText: "second queued", text });
    edit("qm_two", "second queued");
    expect(textarea().value).toBe(text);
  });

  it("keeps the changed text when Edit is pressed again on the same message", () => {
    render(showQueued({}, two()));
    const input = editNewest("changed second");
    edit("qm_two", "second queued");
    expect(input.value).toBe("changed second");
    expect(stashed()).toEqual([]);
  });

  it.each([
    [true, []],
    [false, ["changed second"]],
  ])(
    "opened over a Save on its way (saved: %s), stashes only what was not saved",
    async (ok, left) => {
      let answer: (ok: boolean) => void = () => undefined;
      mock.editQueuedMessage.mockReturnValueOnce(
        new Promise<boolean>((resolve) => {
          answer = resolve;
        }),
      );
      render(showQueued({}, two()));
      const input = editNewest("changed second");
      fireEvent.click(screen.getByRole("button", { name: "Save" }));
      edit("qm_one", "first queued");
      expect(stashed()).toEqual([]);
      await act(async () => answer(ok));
      expect(stashed()).toEqual(left);
      expect(input.value).toBe("first queued");
    },
  );

  it("stashes the words from before, typed again over a Save on its way", async () => {
    let answer: (ok: boolean) => void = () => undefined;
    mock.editQueuedMessage.mockReturnValueOnce(
      new Promise<boolean>((resolve) => {
        answer = resolve;
      }),
    );
    render(showQueued({}, two()));
    const input = editNewest("changed second");
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    // By the time of the answer that is a change of what is saved.
    fireEvent.change(input, { target: { value: "second queued" } });
    edit("qm_one", "first queued");
    expect(stashed()).toEqual(["second queued"]);
    await act(async () => answer(true));
    expect(stashed()).toEqual(["second queued"]);
  });

  it.each([
    ["a Save", () => fireEvent.click(screen.getByRole("button", { name: "Save" }))],
    ["a letter", () => fireEvent.change(textarea(), { target: { value: "changed further" } })],
    ["Cancel", () => fireEvent.click(screen.getByRole("button", { name: "Cancel" }))],
  ])(
    "leaves the edit of another message to the window it is open in, by %s",
    async (_what, act_) => {
      render(showQueued({}, two()));
      editNewest("changed second");
      const theirs = { messageId: "qm_one", originalText: "first queued", text: "changed there" };
      queuedEdits.write([HOST, THREAD, "qm_one"], theirs);
      act_();
      await settleSends();
      expect(queuedEdits.read([HOST, THREAD, "qm_one"])).toEqual(theirs);
      expect(stashed()).toEqual([]);
    },
  );

  it("stashes them also once that Save had no answer", async () => {
    let answer: (ok: boolean) => void = () => undefined;
    mock.editQueuedMessage.mockReturnValueOnce(
      new Promise<boolean>((resolve) => {
        answer = resolve;
      }),
    );
    render(showQueued({}, two()));
    const input = editNewest("changed second");
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    fireEvent.change(input, { target: { value: "second queued" } });
    await act(async () => answer(false));
    edit("qm_one", "first queued");
    expect(stashed()).toEqual(["second queued"]);
  });

  describe("the same message open in another window", () => {
    const place = [HOST, THREAD, "qm_two"];
    /** What the other window stores of it, or null when it saved or gave up the edit. */
    const there = (text: string | null) => {
      const key = Object.keys(window.localStorage).find((each) => each.endsWith(".qm_two")) ?? "";
      const value = { messageId: "qm_two", originalText: "second queued", text };
      const newValue = text === null ? null : JSON.stringify({ value, updatedAt: Date.now() });
      if (newValue === null) window.localStorage.removeItem(key);
      else window.localStorage.setItem(key, newValue);
      act(() => void window.dispatchEvent(new StorageEvent("storage", { key, newValue })));
    };

    /** Another window stores words for the open edit, and its event is still on the way. */
    const typeThere = (text: string) => {
      window.dispatchEvent(new Event("blur"));
      const key = Object.keys(window.localStorage).find((each) => each.endsWith(".qm_two")) ?? "";
      const value = { messageId: "qm_two", originalText: "second queued", text };
      window.localStorage.setItem(key, JSON.stringify({ value, updatedAt: Date.now() + 5 }));
      return key;
    };

    it("puts the words typed there aside, unheard as another message is opened here", () => {
      render(showQueued({}, two()));
      const input = editNewest("typed here");
      const key = typeThere("typed there");
      edit("qm_one", "first queued");
      expect(input.value).toBe("first queued");
      expect(stashed()).toEqual(["typed there"]);
      expect(window.localStorage.getItem(key)).toBeNull();
    });

    it("shows the words typed there at the first Cancel, and gives them up at the next", () => {
      render(showQueued({}, two()));
      const input = editNewest("typed here");
      const key = typeThere("typed there");
      fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
      expect(input.value).toBe("typed there");
      expect(window.localStorage.getItem(key)).not.toBeNull();
      fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
      expect(window.localStorage.getItem(key)).toBeNull();
      expect(screen.queryByRole("button", { name: "Cancel" })).toBeNull();
    });

    it("keeps the words typed there while a Save waited here, unheard at its answer", async () => {
      let answer: (ok: boolean) => void = () => undefined;
      mock.editQueuedMessage.mockReturnValueOnce(
        new Promise<boolean>((resolve) => {
          answer = resolve;
        }),
      );
      render(showQueued({}, two()));
      const input = editNewest("saved here");
      fireEvent.click(screen.getByRole("button", { name: "Save" }));
      window.dispatchEvent(new Event("blur"));
      const key = Object.keys(window.localStorage).find((each) => each.endsWith(".qm_two")) ?? "";
      const value = { messageId: "qm_two", originalText: "second queued", text: "typed there" };
      const updatedAt = Date.now() + 5;
      window.localStorage.setItem(key, JSON.stringify({ value, updatedAt }));
      await act(async () => answer(true));
      expect(input.value).toBe("typed there");
      expect(screen.getByRole("button", { name: "Save" })).toBeTruthy();
      // They replace what was saved now, and are no later than they were.
      window.dispatchEvent(new Event("blur"));
      expect(JSON.parse(window.localStorage.getItem(key) ?? "null")).toMatchObject({
        value: { originalText: "saved here", text: "typed there" },
        updatedAt,
      });
    });

    it("shows the words typed there, and goes on from them", () => {
      render(showQueued({}, two()));
      const input = editNewest("typed here");
      window.dispatchEvent(new Event("blur"));
      there("typed here, and there");
      expect(input.value).toBe("typed here, and there");
      fireEvent.change(input, { target: { value: "typed here, and there, and here" } });
      expect(queuedEdits.read(place)?.text).toBe("typed here, and there, and here");
      expect(stashed()).toEqual([]);
    });

    it("is not closed there by an undo here, which leaves nothing to open again", () => {
      const view = render(showQueued({}, two()));
      editNewest("typed here");
      fireEvent.change(textarea(), { target: { value: "second queued" } });
      expect(queuedEdits.read(place)?.text).toBe("second queued");
      view.unmount();
      render(showQueued({}, two()));
      expect(textarea().value).toBe("");
      edit("qm_two", "second, changed since");
      expect(textarea().value).toBe("second, changed since");
      edit("qm_one", "first queued");
      expect(stashed()).toEqual([]);
    });

    it("leaves a prompt recalled here in the box when it is closed there", () => {
      writeThreadDraft(HOST, THREAD, "");
      mock.state.logs[THREAD] = log(["earlier prompt"]);
      render(showQueued({}, two()));
      const input = editNewest("typed here");
      window.dispatchEvent(new Event("blur"));
      input.setSelectionRange(0, 0);
      fireEvent.keyDown(input, { key: "ArrowUp" });
      runAnimationFrames();
      there(null);
      expect(input.value).toBe("earlier prompt");
      expect(readThreadDraft(HOST, THREAD)).toBe("earlier prompt");
      writeThreadDraft(HOST, THREAD, "");
    });

    it("is closed here once it was saved or given up there", () => {
      writeThreadDraft(HOST, THREAD, "the draft");
      render(showQueued({}, two()));
      const input = editNewest("typed here");
      window.dispatchEvent(new Event("blur"));
      there(null);
      expect(input.value).toBe("the draft");
      expect(screen.queryByRole("button", { name: "Save" })).toBeNull();
      expect(stashed()).toEqual([]);
    });
  });

  describe("a Save without an answer, whose message then starts", () => {
    /** Saves "saved words" with no answer, types `then`, and lets the message start with `said`. */
    const start = async (
      then: string | null,
      said: string | null,
      isNamed = true,
      before = ["said before"],
    ) => {
      vi.useFakeTimers();
      mock.editQueuedMessage.mockResolvedValueOnce(false);
      mock.state.logs[THREAD] = log(before);
      const row = {
        ...queuedMessage("qm_one", "queued words"),
        ...(isNamed ? { client_message_id: "cm_1" } : {}),
      };
      const view = render(showQueued({}, [row]));
      const input = editNewest("saved words");
      fireEvent.click(screen.getByRole("button", { name: "Save" }));
      if (then !== null) fireEvent.change(input, { target: { value: then } });
      await act(async () => undefined);
      if (said !== null) {
        const started = log([...before, said]);
        for (const item of started.turns.at(-1)?.items ?? []) {
          if (item.kind === "message") item.itemId = "item_client_cm_1";
        }
        mock.state.logs[THREAD] = started;
      }
      view.rerender(showQueued({}, []));
      act(() => void vi.advanceTimersByTime(6_000));
      return input;
    };
    afterEach(() => {
      vi.useRealTimers();
      delete mock.state.logs[THREAD];
      writeThreadDraft(HOST, THREAD, "");
    });

    it.each([
      ["nothing, when it said them", null, "saved words", ""],
      ["them, when it said the words from before", null, "queued words", "saved words"],
      [
        "the words from before, typed again, when it said the saved ones",
        "queued words",
        "saved words",
        "queued words",
      ],
      ["nothing, when it said just those", "queued words", "queued words", ""],
      ["them, when nothing tells what it said", null, null, "saved words"],
    ])("hands back %s", async (_what, then, said, left) => {
      expect((await start(then, said)).value).toBe(left);
      expect(readThreadDraft(HOST, THREAD)).toBe(left);
      expect(queuedEdits.list([HOST, THREAD])).toEqual([]);
    });

    it("knows the saved words in a later turn of an older computer, which names no id", async () => {
      expect((await start(null, "saved words", false)).value).toBe("");
      expect(queuedEdits.list([HOST, THREAD])).toEqual([]);
    });

    it("does not take the same words from before the Save for it there", async () => {
      expect((await start(null, null, false, ["saved words"])).value).toBe("saved words");
      expect(queuedEdits.list([HOST, THREAD])).toEqual([]);
    });
  });

  it("keeps an edit that reopened while the draft's send was on its way", async () => {
    writeThreadDraft(HOST, THREAD, "the draft");
    queuedEdits.write([HOST, THREAD, "qm_one"], {
      messageId: "qm_one",
      originalText: "queued words",
      text: "half an edit",
    });
    let land: (outcome: "sent") => void = () => undefined;
    mock.sendMessage.mockReturnValueOnce(
      new Promise<"sent">((resolve) => {
        land = resolve;
      }),
    );
    // The queue is not loaded yet, so the box holds the draft.
    mock.state.queues = {};
    const view = render(
      <WorkspaceFilesContext.Provider value={fileLister}>
        <Composer summary={{ ...summary, ...running, queued_count: 1 }} />
      </WorkspaceFilesContext.Provider>,
    );
    fireEvent.click(screen.getByRole("button", { name: "Send reply" }));
    await waitFor(() => expect(mock.sendMessage).toHaveBeenCalledTimes(1));

    view.rerender(showQueued({}, [queuedMessage("qm_one", "queued words")]));
    expect(textarea().value).toBe("half an edit");
    await act(async () => land("sent"));

    expect(textarea().value).toBe("half an edit");
    expect(readThreadDraft(HOST, THREAD)).toBe("");
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(textarea().value).toBe("");
  });

  it("closes a recall when the message starts and its changed text becomes the draft", async () => {
    writeThreadDraft(HOST, THREAD, "");
    flushDrafts();
    mock.state.logs[THREAD] = log(["earlier prompt"]);
    mock.sendMessage.mockResolvedValue("sent");
    const view = render(showQueued({}, [queuedMessage("qm_one", "queued words")]));
    const input = textarea();
    input.setSelectionRange(0, 0);
    fireEvent.keyDown(input, { key: "ArrowUp", altKey: true });
    expect(input.value).toBe("queued words");
    input.setSelectionRange(0, 0);
    fireEvent.keyDown(input, { key: "ArrowUp" });
    runAnimationFrames();
    expect(input.value).toBe("earlier prompt");

    // The message's turn starts while the recalled prompt is on screen.
    view.rerender(showQueued({}, []));
    expect(input.value).toBe("earlier prompt");

    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() =>
      expect(mock.sendMessage).toHaveBeenCalledWith(
        THREAD,
        "earlier prompt",
        [],
        expect.anything(),
      ),
    );
    await waitFor(() => expect(input.value).toBe(""));
    flushDrafts();
    expect(readThreadDraft(HOST, THREAD)).toBe("");
  });

  it.each([
    ["starts", () => undefined, "earlier prompt", ["changed"]],
    [
      "is saved",
      () => fireEvent.click(screen.getByRole("button", { name: "Save" })),
      "earlier prompt",
      [],
    ],
  ])(
    "keeps a prompt recalled over a changed edit when the message %s",
    async (_what, first, shown, stashes) => {
      writeThreadDraft(HOST, THREAD, "");
      mock.state.logs[THREAD] = log(["earlier prompt"]);
      const view = render(showQueued({}, [queuedMessage("qm_one", "queued words")]));
      const input = editNewest("changed");
      first();
      input.setSelectionRange(0, 0);
      fireEvent.keyDown(input, { key: "ArrowUp" });
      runAnimationFrames();
      expect(input.value).toBe("earlier prompt");
      await settleSends();
      view.rerender(showQueued({}, []));
      expect(input.value).toBe(shown);
      expect(readThreadDraft(HOST, THREAD)).toBe(shown);
      expect(stashed()).toEqual(stashes);
      writeThreadDraft(HOST, THREAD, "");
    },
  );

  it("restores the draft when the message is removed mid-edit", () => {
    const view = render(showQueued({}, [queuedMessage("qm_one", "queued words")]));
    const input = textarea();
    fireEvent.change(input, { target: { value: "a draft" } });
    input.setSelectionRange(0, 0);
    fireEvent.keyDown(input, { key: "ArrowUp", altKey: true });
    fireEvent.change(input, { target: { value: "changed" } });

    view.rerender(showQueued({}, []));

    expect(input.value).toBe("a draft");
  });

  it("keeps the original draft when a second message is opened for editing", () => {
    render(
      showQueued({}, [
        queuedMessage("qm_one", "first queued"),
        queuedMessage("qm_two", "second queued"),
      ]),
    );
    const input = textarea();
    fireEvent.change(input, { target: { value: "my draft" } });
    input.setSelectionRange(0, 0);
    fireEvent.keyDown(input, { key: "ArrowUp", altKey: true });
    expect(input.value).toBe("second queued");

    // The person picks another queued message from the thread. The box holds
    // that message; the draft stays the one the first edit displaced.
    act(() => {
      window.dispatchEvent(
        new CustomEvent("rein:edit-queued", {
          detail: {
            threadId: THREAD,
            message: {
              message_id: "qm_one",
              text: "first queued",
              attachments: [],
              queued_at: "2026-01-01T00:00:00.000Z",
              steerable: true,
              delivery_unknown: false,
            },
          },
        }),
      );
    });
    expect(input.value).toBe("first queued");

    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(input.value).toBe("my draft");
    expect(readThreadDraft(HOST, THREAD)).toBe("my draft");
  });

  it("restores the draft another tab saved while the edit was open", () => {
    writeThreadDraft(HOST, THREAD, "my draft");
    flushDrafts();
    render(showQueued({}, [queuedMessage("qm_one", "queued words")]));
    const input = textarea();
    input.setSelectionRange(0, 0);
    fireEvent.keyDown(input, { key: "ArrowUp", altKey: true });
    fireEvent.change(input, { target: { value: "editing now" } });

    // The other tab saved newer text while this box held the queued message.
    // The edit began with "my draft", but that is not what the thread has now.
    const key = draftStorageKey("thread", HOST, THREAD);
    const stored = JSON.stringify({
      text: "another tab's draft",
      updatedAt: Date.now() + 5_000,
      nonce: "another-tab",
    });
    window.localStorage.setItem(key, stored);
    act(() => {
      window.dispatchEvent(new StorageEvent("storage", { key, newValue: stored }));
    });

    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));

    expect(input.value).toBe("another tab's draft");
    expect(readThreadDraft(HOST, THREAD)).toBe("another tab's draft");
  });

  it("keeps an active edit when another tab writes the thread's draft", () => {
    render(showQueued({}, [queuedMessage("qm_one", "queued words")]));
    const input = textarea();
    fireEvent.change(input, { target: { value: "my draft" } });
    input.setSelectionRange(0, 0);
    fireEvent.keyDown(input, { key: "ArrowUp", altKey: true });
    fireEvent.change(input, { target: { value: "editing now" } });

    // Another tab saved this thread's draft; a storage event is how this tab
    // hears about it, after this tab's own earlier write reached the disk.
    act(() => {
      flushDrafts();
      window.dispatchEvent(
        new StorageEvent("storage", {
          key: draftStorageKey("thread", HOST, THREAD),
          newValue: JSON.stringify({
            text: "another tab's draft",
            updatedAt: Date.now() + 1_000,
            nonce: "another-tab",
          }),
        }),
      );
    });

    expect(input.value).toBe("editing now");
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(input.value).toBe("my draft");
  });

  it("does not refill the composer when an unchanged edit ends", () => {
    writeThreadDraft(HOST, THREAD, "");
    flushDrafts();
    const view = render(showQueued({}, [queuedMessage("qm_one", "queued words")]));
    const input = textarea();
    input.setSelectionRange(0, 0);
    fireEvent.keyDown(input, { key: "ArrowUp", altKey: true });

    // The message starts while it is open here, and nothing was changed.
    view.rerender(showQueued({}, []));

    expect(input.value).toBe("");
    expect(readThreadDraft(HOST, THREAD)).toBe("");
  });
});

describe("Composer harness commands, references and stash (ADR-119)", () => {
  it("lists the harness's own commands and skills under / and inserts the chosen one", async () => {
    mock.request.mockImplementation(async (request) => {
      expect(request).toMatchObject({
        type: "list_harness_commands",
        harness: "claude_code",
        thread_id: THREAD,
      });
      return {
        type: "harness_commands",
        commands: [
          {
            name: "doctor",
            kind: "command",
            invocation: "/doctor",
            description: "Check the installation",
            argument_hint: "<area>",
          },
          {
            name: "release-notes",
            kind: "skill",
            invocation: "/release-notes",
            description: "Write release notes",
            argument_hint: null,
          },
        ],
      };
    });
    renderComposer();
    const input = textarea();
    typeInto(input, "/");
    await waitFor(() => expect(option(/\/doctor/)).not.toBeNull());
    expect(option(/\/release-notes/)).not.toBeNull();
    // rein's own actions stay, under their own heading.
    expect(option(/Open the terminal/)).not.toBeNull();
    expect(screen.getByText("Claude Code commands")).toBeTruthy();
    expect(screen.getByText("Skills")).toBeTruthy();

    // The closest match leads, whichever group it is in. (`/compact` is
    // rein's own Compact now, ADR-245, so a plain harness command stands in.)
    typeInto(input, "/doc");
    await waitFor(() => expect(screen.getAllByRole("option")[0]?.textContent).toContain("/doctor"));
    fireEvent.keyDown(input, { key: "Enter" });
    runAnimationFrames();
    expect(input.value).toBe("/doctor ");
    expect(mock.sendMessage).not.toHaveBeenCalled();
  });

  it("shows no harness commands when the daemon reports none", async () => {
    mock.request.mockResolvedValue({ type: "harness_commands", commands: [] });
    renderComposer();
    typeInto(textarea(), "/");
    await waitFor(() => expect(option(/Open the terminal/)).not.toBeNull());
    expect(screen.queryByText("Skills")).toBeNull();
    expect(screen.queryAllByRole("option").every((row) => !row.textContent?.startsWith("/"))).toBe(
      true,
    );
  });

  it("turns a pasted thread link into a chip that the send carries as text", async () => {
    mock.state.threads = {
      thr_other: {
        ...summary,
        thread_id: "thr_other",
        title: "Billing retries",
        workspace_path: "/code/billing",
        harness: "codex",
      },
    };
    mock.sendMessage.mockResolvedValue("sent");
    renderComposer();
    const input = textarea();
    fireEvent.paste(input, {
      clipboardData: {
        files: [],
        getData: () => "http://localhost:5173/t/thr_other",
      },
    });
    const chips = await screen.findByRole("list", { name: /Referenced threads/ });
    expect(within(chips).getAllByText("Billing retries").length).toBeGreaterThan(0);
    // Its card says what the agent will be told about it.
    expect(within(chips).getByRole("tooltip", { hidden: true }).textContent).toContain(
      "billing · Codex",
    );
    expect(input.value).toBe("");

    typeInto(input, "Pick up where this left off");
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(mock.sendMessage).toHaveBeenCalledTimes(1));
    const sent = mock.sendMessage.mock.calls[0]?.[1] ?? "";
    expect(sent).toBe(
      "Pick up where this left off\n\n" +
        "Referenced thread “Billing retries” (rein thread thr_other, Codex in /code/billing).",
    );
    // The chip went with it.
    await waitFor(() =>
      expect(screen.queryByRole("list", { name: /Referenced threads/ })).toBeNull(),
    );
  });

  it("sends the chips there when the file check ends, not the ones the press rendered", async () => {
    mock.sendMessage.mockResolvedValue("sent");
    const key = referencesKey("thread", HOST, THREAD);
    const chip = (threadId: string, title: string) => ({
      kind: "thread" as const,
      threadId,
      host: HOST,
      title,
    });
    writeReferences(key, [chip("thr_gone", "Removed meanwhile")]);
    let release: () => void = () => undefined;
    mock.prepare.hold = new Promise<void>((resolve) => {
      release = resolve;
    });
    renderComposer();
    const input = textarea();
    typeInto(input, "Look at these");
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(mock.prepare.calls).toHaveLength(1));

    // During the check one chip is removed and another is added.
    act(() => writeReferences(key, [chip("thr_new", "Added meanwhile")]));
    await act(async () => release());

    await waitFor(() => expect(mock.sendMessage).toHaveBeenCalledTimes(1));
    const sent = mock.sendMessage.mock.calls[0]?.[1] ?? "";
    expect(sent).toContain("Added meanwhile");
    expect(sent).not.toContain("Removed meanwhile");
    // What went is what leaves: nothing is left looking unsent or sent wrongly.
    await waitFor(() => expect(readReferences(key)).toEqual([]));
  });

  it("leaves a chip added with the next message's words to that message", async () => {
    mock.sendMessage.mockResolvedValue("sent");
    const key = referencesKey("thread", HOST, THREAD);
    const chip = (threadId: string, title: string) => ({
      kind: "thread" as const,
      threadId,
      host: HOST,
      title,
    });
    writeReferences(key, [chip("thr_first", "Of the first")]);
    let release: () => void = () => undefined;
    mock.prepare.hold = new Promise<void>((resolve) => {
      release = resolve;
    });
    renderComposer();
    const input = textarea();
    typeInto(input, "First question");
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(mock.prepare.calls).toHaveLength(1));

    // Not even the same words, typed again, are the message on its way.
    typeInto(input, "First question, and");
    typeInto(input, "First question");
    const next = chip("thr_second", "Of the second");
    act(() => writeReferences(key, [...readReferences(key), next]));
    await act(async () => release());

    await waitFor(() => expect(mock.sendMessage).toHaveBeenCalledTimes(1));
    const sent = mock.sendMessage.mock.calls[0]?.[1] ?? "";
    expect(sent).toContain("First question");
    expect(sent).toContain("Of the first");
    expect(sent).not.toContain("Of the second");
    await waitFor(() => expect(readReferences(key)).toEqual([next]));
    expect(input.value).toBe("First question");
  });

  it("shows what was added to its draft from outside, and the next letter keeps it", () => {
    renderComposer();
    typeInto(textarea(), "My own words");
    act(() => void writeDraftFromOutside(HOST, THREAD, "My own words\n\nReview comment"));
    expect(textarea().value).toBe("My own words\n\nReview comment");
    typeInto(textarea(), `${textarea().value}!`);
    expect(readThreadDraft(HOST, THREAD)).toBe("My own words\n\nReview comment!");
  });

  it("sends nothing to another computer that took the place of its own during the check", async () => {
    let there = "paired:a";
    setKeptHosts({
      ofThread: () => there,
      ofComputer: () => there,
      ofClient: () => there,
      front: () => "local",
      countOf: () => 1,
      hasThread: () => true,
      mayTake: () => true,
      remember: () => undefined,
    });
    try {
      let release: () => void = () => undefined;
      mock.prepare.hold = new Promise<void>((resolve) => {
        release = resolve;
      });
      mock.sendMessage.mockClear();
      renderComposer();
      typeInto(textarea(), "Only for the first computer");
      fireEvent.keyDown(textarea(), { key: "Enter" });
      await waitFor(() => expect(mock.prepare.calls).toHaveLength(1));
      there = "paired:b";
      await act(async () => release());
      await waitFor(() =>
        expect(mock.pushToast).toHaveBeenCalledWith(
          expect.objectContaining({ title: expect.stringContaining("Another computer answers") }),
        ),
      );
      expect(mock.sendMessage).not.toHaveBeenCalled();
      expect(readThreadDraft(`${HOST}@@paired:a`, THREAD)).toBe("Only for the first computer");
    } finally {
      writeThreadDraft(`${HOST}@@paired:a`, THREAD, "");
      resetKeptHostsForTests();
    }
  });

  it("leaves a chip taken out and added again to the message it was added to", async () => {
    mock.sendMessage.mockResolvedValue("sent");
    const key = referencesKey("thread", HOST, THREAD);
    const chip = { kind: "thread" as const, threadId: "thr_again", host: HOST, title: "Again" };
    writeReferences(key, [{ ...chip, added: "first" }]);
    let release: () => void = () => undefined;
    mock.prepare.hold = new Promise<void>((resolve) => {
      release = resolve;
    });
    renderComposer();
    typeInto(textarea(), "Without it after all");
    fireEvent.keyDown(textarea(), { key: "Enter" });
    await waitFor(() => expect(mock.prepare.calls).toHaveLength(1));
    act(() => writeReferences(key, []));
    typeInto(textarea(), "The next one, with it");
    const again = { ...chip, added: "second" };
    act(() => writeReferences(key, [again]));
    await act(async () => release());
    await waitFor(() => expect(mock.sendMessage).toHaveBeenCalledTimes(1));
    expect(mock.sendMessage.mock.calls[0]?.[1]).toBe("Without it after all");
    await waitFor(() => expect(textarea().value).toBe("The next one, with it"));
    expect(readReferences(key)).toEqual([again]);
  });

  it("counts words typed and erased in another window as the next message's", async () => {
    mock.sendMessage.mockResolvedValue("sent");
    const key = referencesKey("thread", HOST, THREAD);
    const chip = (threadId: string, title: string) => ({
      kind: "thread" as const,
      threadId,
      host: HOST,
      title,
    });
    const first = chip("thr_first", "Of the first");
    writeReferences(key, [first]);
    let release: () => void = () => undefined;
    mock.prepare.hold = new Promise<void>((resolve) => {
      release = resolve;
    });
    renderComposer();
    fireEvent.keyDown(textarea(), { key: "Enter" });
    await waitFor(() => expect(mock.prepare.calls).toHaveLength(1));

    /** The other window stores a value; this one is told of it. */
    const elsewhere = (name: string, value: unknown) =>
      act(() => {
        const newValue = value === null ? null : JSON.stringify(value);
        if (newValue === null) window.localStorage.removeItem(name);
        else window.localStorage.setItem(name, newValue);
        window.dispatchEvent(new StorageEvent("storage", { key: name, newValue }));
      });
    const draft = draftStorageKey("thread", HOST, THREAD);
    elsewhere(draft, { text: "And", updatedAt: Date.now(), nonce: "other" });
    elsewhere(draft, null);
    const next = chip("thr_second", "Of the second");
    elsewhere(key, [first, next]);
    await act(async () => release());

    await waitFor(() => expect(mock.sendMessage).toHaveBeenCalledTimes(1));
    const sent = mock.sendMessage.mock.calls[0]?.[1];
    expect(sent).toContain("Of the first");
    expect(sent).not.toContain("Of the second");
    await waitFor(() => expect(readReferences(key)).toEqual([next]));
  });

  it("counts words typed and erased during the check as the next message's", async () => {
    mock.sendMessage.mockResolvedValue("sent");
    const key = referencesKey("thread", HOST, THREAD);
    const chip = (threadId: string, title: string) => ({
      kind: "thread" as const,
      threadId,
      host: HOST,
      title,
    });
    writeReferences(key, [chip("thr_first", "Of the first")]);
    let release: () => void = () => undefined;
    mock.prepare.hold = new Promise<void>((resolve) => {
      release = resolve;
    });
    renderComposer();
    // Chips alone: the draft has no words, before and after.
    fireEvent.keyDown(textarea(), { key: "Enter" });
    await waitFor(() => expect(mock.prepare.calls).toHaveLength(1));
    typeInto(textarea(), "And");
    typeInto(textarea(), "");
    const next = chip("thr_second", "Of the second");
    act(() => writeReferences(key, [...readReferences(key), next]));
    await act(async () => release());

    await waitFor(() => expect(mock.sendMessage).toHaveBeenCalledTimes(1));
    expect(mock.sendMessage.mock.calls[0]?.[1]).not.toContain("Of the second");
    await waitFor(() => expect(readReferences(key)).toEqual([next]));
  });

  it("leaves the start-in-background chord alone in a thread", async () => {
    mock.sendMessage.mockResolvedValue("sent");
    renderComposer();
    const input = textarea();
    typeInto(input, "not yet");
    fireEvent.keyDown(input, { key: "Enter", code: "Enter", ctrlKey: true, altKey: true });
    await act(async () => undefined);
    expect(mock.sendMessage).not.toHaveBeenCalled();
    expect(input.value).toBe("not yet");
  });

  it("drops an unconfirmed send's chips once its recovered row appears", async () => {
    mock.state.threads = {
      thr_other: { ...summary, thread_id: "thr_other", title: "Billing retries" },
    };
    mock.sendMessage.mockResolvedValue("unclear");
    const view = renderComposer();
    const input = textarea();
    fireEvent.paste(input, {
      clipboardData: { files: [], getData: () => "http://localhost:5173/t/thr_other" },
    });
    await screen.findByRole("list", { name: /Referenced threads/ });
    typeInto(input, "maybe delivered");
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(mock.sendMessage).toHaveBeenCalledTimes(1));
    const sent = mock.sendMessage.mock.calls[0]?.[1] ?? "";
    // Until the row appears the box (text and chip) is the only copy.
    expect(screen.getByRole("list", { name: /Referenced threads/ })).toBeTruthy();

    mock.state.queues = {
      [THREAD]: {
        queued: [
          {
            message_id: "qm_recovered",
            text: sent,
            attachments: [],
            queued_at: "2026-01-01T00:00:00.000Z",
            steerable: false,
            delivery_unknown: true,
          },
        ],
        total: 1,
        revision: 1,
      },
    };
    view.rerender(
      <WorkspaceFilesContext.Provider value={fileLister}>
        <Composer summary={summary} />
      </WorkspaceFilesContext.Provider>,
    );
    await waitFor(() => expect(input.value).toBe(""));
    expect(screen.queryByRole("list", { name: /Referenced threads/ })).toBeNull();
  });

  it("removes a chip with its button", async () => {
    mock.state.threads = { thr_other: { ...summary, thread_id: "thr_other", title: "Other" } };
    renderComposer();
    fireEvent.paste(textarea(), {
      clipboardData: { files: [], getData: () => "https://relay.example/app/t/thr_other" },
    });
    fireEvent.click(await screen.findByRole("button", { name: "Remove Other" }));
    expect(screen.queryByRole("list", { name: /Referenced threads/ })).toBeNull();
  });

  it("stashes the draft with Cmd/Ctrl+S and brings it back into an empty composer", async () => {
    renderComposer();
    const input = textarea();
    typeInto(input, "half a thought");
    fireEvent.keyDown(input, { key: "s", code: "KeyS", ctrlKey: true });
    expect(input.value).toBe("");
    expect(readThreadDraft(HOST, THREAD)).toBe("");
    const restore = screen.getByRole("button", { name: "Bring back the stashed prompt" });
    expect(restore).toBeTruthy();

    fireEvent.keyDown(input, { key: "s", code: "KeyS", ctrlKey: true });
    expect(input.value).toBe("half a thought");
    expect(screen.queryByRole("button", { name: "Bring back the stashed prompt" })).toBeNull();
  });

  it("keeps the prompt in the box when storage doesn't take the stash", async () => {
    const realSetItem = Storage.prototype.setItem;
    const setItem = vi.spyOn(Storage.prototype, "setItem").mockImplementation(function (
      this: Storage,
      key: string,
      value: string,
    ) {
      if (key.startsWith("rein.prompt-stash.")) {
        throw new DOMException("The quota has been exceeded.", "QuotaExceededError");
      }
      realSetItem.call(this, key, value);
    });
    try {
      renderComposer();
      const input = textarea();
      typeInto(input, "half a thought");
      fireEvent.keyDown(input, { key: "s", code: "KeyS", ctrlKey: true });
      expect(input.value).toBe("half a thought");
      expect(screen.queryByRole("button", { name: "Bring back the stashed prompt" })).toBeNull();
      flushDrafts();
      expect(readThreadDraft(HOST, THREAD)).toBe("half a thought");
    } finally {
      setItem.mockRestore();
    }
  });

  it("keeps the stash's copy of a prompt whose draft storage doesn't take", async () => {
    renderComposer();
    const input = textarea();
    typeInto(input, "half a thought");
    fireEvent.keyDown(input, { key: "s", code: "KeyS", ctrlKey: true });
    const setItem = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new DOMException("The quota has been exceeded.", "QuotaExceededError");
    });
    try {
      fireEvent.keyDown(input, { key: "s", code: "KeyS", ctrlKey: true });
      expect(input.value).toBe("half a thought");
      expect(readStashes(stashKey("thread", HOST, THREAD)).map((stash) => stash.text)).toEqual([
        "half a thought",
      ]);
    } finally {
      setItem.mockRestore();
    }
  });

  it("stashes a recalled prompt and keeps the draft recall preserved", async () => {
    mock.state.logs[THREAD] = log(["an earlier prompt"]);
    renderComposer();
    const input = textarea();
    typeInto(input, "my draft");
    input.setSelectionRange(0, 0);
    fireEvent.keyDown(input, { key: "ArrowUp" });
    expect(input.value).toBe("an earlier prompt");
    fireEvent.keyDown(input, { key: "s", code: "KeyS", ctrlKey: true });
    expect(input.value).toBe("my draft");
    flushDrafts();
    expect(readThreadDraft(HOST, THREAD)).toBe("my draft");
    typeInto(input, "");
    fireEvent.keyDown(input, { key: "s", code: "KeyS", ctrlKey: true });
    expect(input.value).toBe("an earlier prompt");
  });

  it("stashes a recalled prompt alone and leaves the draft's files and chips", async () => {
    mock.state.logs[THREAD] = log(["an earlier prompt"]);
    mock.state.threads = { thr_other: { ...summary, thread_id: "thr_other", title: "Other" } };
    mock.restoredAttachments.push({
      id: "blob_draft",
      name: "draft.png",
      mime: "image/png",
      size: 4,
      local_path: "/tmp/draft.png",
    });
    renderComposer();
    const input = textarea();
    typeInto(input, "my draft");
    fireEvent.paste(input, {
      clipboardData: { files: [], getData: () => "https://relay.example/app/t/thr_other" },
    });
    expect(screen.getByRole("list", { name: /Referenced threads/ })).toBeTruthy();
    input.setSelectionRange(0, 0);
    fireEvent.keyDown(input, { key: "ArrowUp" });
    expect(input.value).toBe("an earlier prompt");
    mock.clearTray.mockClear();

    fireEvent.keyDown(input, { key: "s", code: "KeyS", ctrlKey: true });

    expect(input.value).toBe("my draft");
    expect(mock.clearTray).not.toHaveBeenCalled();
    expect(screen.getByRole("list", { name: /Referenced threads/ })).toBeTruthy();
    const [stashed] = readStashes(stashKey("thread", HOST, THREAD));
    expect(stashed).toMatchObject({ text: "an earlier prompt", attachments: [], references: [] });
  });

  it("keeps a waiting stash when another prompt is stashed, and brings back the newest", async () => {
    renderComposer();
    const input = textarea();
    const stash = () => fireEvent.keyDown(input, { key: "s", code: "KeyS", ctrlKey: true });
    typeInto(input, "first thought");
    stash();
    typeInto(input, "second thought");
    stash();
    expect(input.value).toBe("");
    expect(screen.getByRole("button", { name: "Bring back the stashed prompt" }).textContent).toBe(
      "Stashed · 2",
    );

    // The button does what the chord does in an empty box.
    fireEvent.click(screen.getByRole("button", { name: "Bring back the stashed prompt" }));
    expect(input.value).toBe("second thought");
    typeInto(input, "");
    stash();
    expect(input.value).toBe("first thought");
    expect(screen.queryByRole("button", { name: "Bring back the stashed prompt" })).toBeNull();
  });
});

/**
 * ArrowUp recall shows an earlier prompt without touching the stored draft, so
 * a send in recall mode keeps that draft. Any other change to the box makes
 * the box the draft again: if recall stayed open, the send would leave the
 * sent words in storage and offer them again (ADR-119).
 */
describe("recall closes on every change that is not a recall step", () => {
  beforeEach(() => {
    mock.state.ui.composerRestores = [];
  });

  /** Types a draft, then recalls the thread's earlier prompt over it. */
  const recallOverDraft = () => {
    mock.state.logs[THREAD] = log(["earlier prompt"]);
    mock.sendMessage.mockResolvedValue("sent");
    const view = renderComposer();
    const input = textarea();
    fireEvent.change(input, { target: { value: "half typed" } });
    input.setSelectionRange(0, 0);
    fireEvent.keyDown(input, { key: "ArrowUp" });
    runAnimationFrames();
    expect(input.value).toBe("earlier prompt");
    return { view, input };
  };

  /** Hands the box a prompt the way a rewind or a quote does. */
  const handBack = (view: ReturnType<typeof renderComposer>, prompt: string, token: number) => {
    mock.state.ui.composerRestores = [{ threadId: THREAD, token, prompt, attachments: [] }];
    view.rerender(
      <WorkspaceFilesContext.Provider value={fileLister}>
        <Composer summary={summary} />
      </WorkspaceFilesContext.Provider>,
    );
    runAnimationFrames();
    mock.state.ui.composerRestores = [];
  };

  /** Sends what is on screen and checks nothing is left to send again. */
  const sendAndExpectNothingLeft = async (input: HTMLTextAreaElement, sent: string) => {
    expect(input.value).toBe(sent);
    fireEvent.click(screen.getByRole("button", { name: "Send reply" }));
    await waitFor(() =>
      expect(mock.sendMessage).toHaveBeenCalledWith(
        THREAD,
        sent,
        [],
        expect.objectContaining({ steer: false }),
      ),
    );
    await waitFor(() => expect(input.value).toBe(""));
    flushDrafts();
    expect(readThreadDraft(HOST, THREAD)).toBe("");
    // Opening the thread again offers nothing: the sent words are gone.
    cleanup();
    renderComposer();
    expect(textarea().value).toBe("");
  };

  it("sends a rewound prompt adopted during a recall and clears the draft", async () => {
    const { view, input } = recallOverDraft();
    handBack(view, "the edited prompt", 41);
    await sendAndExpectNothingLeft(input, "half typed\n\nthe edited prompt");
  });

  it("sends a quote added during a recall and clears the draft", async () => {
    const { view, input } = recallOverDraft();
    const quote = quoteBlock("a line from the reply");
    handBack(view, quote, 42);
    await sendAndExpectNothingLeft(input, `half typed\n\n${quote}`);
  });

  it("sends dictated words added during a recall and clears the draft", async () => {
    const { input } = recallOverDraft();
    fireEvent.click(screen.getAllByRole("button", { name: "Test dictation" })[0] as HTMLElement);
    await sendAndExpectNothingLeft(input, "earlier prompt spoken words");
  });

  it("closes a recall when a queued message is opened and cancelled", async () => {
    mock.state.logs[THREAD] = log(["earlier prompt"]);
    mock.sendMessage.mockResolvedValue("queued");
    mock.state.queues = {
      [THREAD]: {
        queued: [
          {
            message_id: "qm_one",
            text: "queued words",
            attachments: [],
            queued_at: "2026-01-01T00:00:00.000Z",
            steerable: false,
            delivery_unknown: false,
          },
        ],
        total: 1,
        revision: 1,
      },
    };
    const running: Partial<ThreadSummary> = {
      agent_state: "thinking",
      active_turn_id: "turn_running",
      steer: false,
      queued_count: 1,
      queue_revision: 1,
    };
    renderComposer(running);
    const input = textarea();
    fireEvent.change(input, { target: { value: "half typed" } });
    input.setSelectionRange(0, 0);
    fireEvent.keyDown(input, { key: "ArrowUp" });
    runAnimationFrames();
    expect(input.value).toBe("earlier prompt");

    input.setSelectionRange(0, 0);
    fireEvent.keyDown(input, { key: "ArrowUp", altKey: true });
    expect(input.value).toBe("queued words");
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    runAnimationFrames();
    expect(input.value).toBe("half typed");

    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() =>
      expect(mock.sendMessage).toHaveBeenCalledWith(
        THREAD,
        "half typed",
        [],
        expect.objectContaining({ steer: false }),
      ),
    );
    await waitFor(() => expect(input.value).toBe(""));
    flushDrafts();
    expect(readThreadDraft(HOST, THREAD)).toBe("");
  });
});

describe("Suggested next prompt (ADR-143)", () => {
  const offered = {
    suggested_prompt: { text: "Run the full test suite", turn_id: "turn_9" },
  } satisfies Partial<ThreadSummary>;

  beforeEach(() => {
    resetDismissedSuggestions();
  });

  it("shows the suggestion as the empty box's placeholder and Tab takes it", () => {
    renderComposer(offered);
    const input = textarea();
    expect(input.placeholder).toBe("Run the full test suite");

    fireEvent.keyDown(input, { key: "Tab" });
    runAnimationFrames();

    expect(input.value).toBe("Run the full test suite");
    expect(readThreadDraft(HOST, THREAD)).toBe("Run the full test suite");
    expect(input.selectionStart).toBe(input.value.length);
    // Nothing is sent: the person reads it and sends it themselves.
    expect(mock.sendMessage).not.toHaveBeenCalled();
  });

  it("takes it with Right Arrow too", () => {
    renderComposer(offered);
    fireEvent.keyDown(textarea(), { key: "ArrowRight" });
    expect(textarea().value).toBe("Run the full test suite");
  });

  it("dismisses it with Escape until the next turn's suggestion", () => {
    const view = renderComposer(offered);
    fireEvent.keyDown(textarea(), { key: "Escape" });
    expect(textarea().value).toBe("");
    expect(textarea().placeholder).not.toBe("Run the full test suite");
    // Tab is left to move focus again.
    const tab = createEvent.keyDown(textarea(), { key: "Tab" });
    fireEvent(textarea(), tab);
    expect(tab.defaultPrevented).toBe(false);

    // A remount keeps the dismissal; the next turn's suggestion shows.
    view.unmount();
    renderComposer(offered);
    expect(textarea().placeholder).not.toBe("Run the full test suite");
    cleanup();
    renderComposer({ suggested_prompt: { text: "Open a pull request", turn_id: "turn_10" } });
    expect(textarea().placeholder).toBe("Open a pull request");
  });

  it("leaves the keys alone once the box has text, and with a modifier", () => {
    renderComposer(offered);
    const input = textarea();
    const shiftTab = createEvent.keyDown(input, { key: "Tab", shiftKey: true });
    fireEvent(input, shiftTab);
    expect(shiftTab.defaultPrevented).toBe(false);
    expect(input.value).toBe("");

    fireEvent.change(input, { target: { value: "my own words" } });
    fireEvent.keyDown(input, { key: "Tab" });
    fireEvent.keyDown(input, { key: "ArrowRight" });
    expect(input.value).toBe("my own words");
  });

  it("is not offered while a turn runs", () => {
    renderComposer({ ...offered, agent_state: "thinking", active_turn_id: "turn_11" });
    expect(textarea().placeholder).not.toBe("Run the full test suite");
    fireEvent.keyDown(textarea(), { key: "Tab" });
    expect(textarea().value).toBe("");
  });

  it("offers a keycap on a desktop that takes it", () => {
    renderComposer(offered);
    fireEvent.click(screen.getByRole("button", { name: "Use suggestion" }));
    expect(textarea().value).toBe("Run the full test suite");
    expect(screen.queryByRole("button", { name: "Use suggestion" })).toBeNull();
  });

  it("offers a Use suggestion button on the phone instead of Tab", () => {
    mock.state.ui.phone = true;
    const view = renderComposer(offered);
    const use = screen.getByRole("button", { name: "Use suggestion" });
    // The phone's own tap target, not the desktop's Tab keycap: a pill that
    // says what it does, outside the input row where the send button sits.
    expect(use.classList.contains("q-suggest-use")).toBe(true);
    expect(use.textContent).toBe("Use suggestion");
    expect(use.querySelector("kbd, svg")).toBeNull();
    expect(use.closest(".q-ph-pill")).toBeNull();
    // A screen reader hears about the button, not keys a phone lacks.
    // The permission mode has a region of its own in the phone's row, silent here.
    const regions = [...view.container.querySelectorAll("[aria-live='polite']")];
    const said = regions.map((region) => region.textContent ?? "").filter(Boolean);
    expect(said).toHaveLength(1);
    const live = said[0] ?? "";
    expect(live).toContain("Suggested next prompt: Run the full test suite");
    expect(live).toContain("Tap Use suggestion");
    expect(live).not.toContain("Tab");
    expect(live).not.toContain("Escape");
    fireEvent.click(use);
    expect(textarea().value).toBe("Run the full test suite");
    // The send button takes the slot back once there is something to send.
    expect(screen.getByRole("button", { name: "Send reply" })).toBeTruthy();
  });

  it("takes it on the phone when a space is typed into the empty box", () => {
    mock.state.ui.phone = true;
    renderComposer(offered);
    const input = textarea();
    // A phone has no Tab key: T3 Code mobile's space takes the suggestion.
    typeInto(input, " ");
    runAnimationFrames();
    expect(input.value).toBe("Run the full test suite");
    expect(readThreadDraft(HOST, THREAD)).toBe("Run the full test suite");
    expect(mock.sendMessage).not.toHaveBeenCalled();
  });

  it("keeps a typed space on a desktop and in a phone box without a suggestion", () => {
    renderComposer(offered);
    typeInto(textarea(), " ");
    expect(textarea().value).toBe(" ");
    cleanup();
    mock.state.ui.phone = true;
    renderComposer();
    typeInto(textarea(), " ");
    expect(textarea().value).toBe(" ");
  });

  it("announces each suggestion once to screen readers", () => {
    const view = renderComposer(offered);
    const live = () => view.container.querySelector("[aria-live='polite']");
    expect(live()?.textContent).toContain("Suggested next prompt: Run the full test suite");
    view.unmount();
    const again = renderComposer(offered);
    expect(again.container.querySelector("[aria-live='polite']")?.textContent).toBe("");
  });
});

describe("Thread goals (ADR-144)", () => {
  const activeGoal = {
    objective: "All relay tests pass",
    status: "active" as const,
    driver: "rein" as const,
    turns: 3,
    turn_cap: 20,
    set_at: "2026-12-14T10:00:00.000Z",
    updated_at: "2026-12-14T10:05:00.000Z",
  };

  function answerGoals(goals: { driver: "rein" | "harness"; pause: boolean } | null) {
    const requests: Array<{ type: string; command?: unknown }> = [];
    mock.request.mockImplementation(async (request: { type: string; command?: unknown }) => {
      requests.push(request);
      if (request.type === "list_harness_commands") {
        return { type: "harness_commands", commands: [], ...(goals ? { goals } : {}) };
      }
      if (request.type === "thread_goal") return { type: "thread_goal", goal: activeGoal };
      throw new Error(`unexpected ${request.type}`);
    });
    return requests;
  }

  it("lists /goal where goals work and sends /goal <criteria> as the thread's goal", async () => {
    const requests = answerGoals({ driver: "rein", pause: true });
    renderComposer({ harness: "codex" });
    const input = textarea();
    typeInto(input, "/");
    await waitFor(() => expect(option(/\/goal/)).not.toBeNull());
    typeInto(input, "/goal all relay tests pass");
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() =>
      expect(requests).toContainEqual(
        expect.objectContaining({
          type: "thread_goal",
          thread_id: THREAD,
          command: { kind: "set", objective: "all relay tests pass" },
        }),
      ),
    );
    await waitFor(() => expect(input.value).toBe(""));
    expect(mock.sendMessage).not.toHaveBeenCalled();
  });

  it("hides /goal on a computer without goals and sends the words as a message", async () => {
    answerGoals(null);
    mock.sendMessage.mockResolvedValue("sent");
    renderComposer({ harness: "codex" });
    const input = textarea();
    typeInto(input, "/");
    await waitFor(() => expect(option(/Open the terminal/)).not.toBeNull());
    expect(option(/\/goal/)).toBeNull();
    typeInto(input, "/goal ship it");
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(mock.sendMessage).toHaveBeenCalledTimes(1));
    expect(mock.sendMessage.mock.calls[0]?.[1]).toBe("/goal ship it");
  });

  it("shows an active goal with its turns, and pauses and clears it", async () => {
    const requests = answerGoals({ driver: "rein", pause: true });
    renderComposer({ harness: "codex", goal: activeGoal });
    const chip = screen.getByRole("region", { name: "Goal" });
    expect(chip.textContent).toContain("All relay tests pass");
    expect(chip.textContent).toContain("3/20 turns");
    expect(within(chip).queryByRole("button", { name: "Resume the goal" })).toBeNull();
    fireEvent.click(within(chip).getByRole("button", { name: "Pause the goal" }));
    await waitFor(() =>
      expect(requests).toContainEqual(
        expect.objectContaining({ type: "thread_goal", command: { kind: "pause" } }),
      ),
    );
    await waitFor(() =>
      expect(within(chip).getByRole("button", { name: "Clear the goal" })).not.toHaveProperty(
        "disabled",
        true,
      ),
    );
    fireEvent.click(within(chip).getByRole("button", { name: "Clear the goal" }));
    await waitFor(() =>
      expect(requests).toContainEqual(
        expect.objectContaining({ type: "thread_goal", command: { kind: "clear" } }),
      ),
    );
  });

  it("sends /goal once on a double Enter and keeps words typed while the computer answers", async () => {
    // GPT P0: the goal send is guarded like any send.
    let answer: (value: unknown) => void = () => {};
    const requests: Array<{ type: string }> = [];
    mock.request.mockImplementation(async (request: { type: string }) => {
      requests.push(request);
      if (request.type === "list_harness_commands") {
        return { type: "harness_commands", commands: [], goals: { driver: "rein", pause: true } };
      }
      if (request.type === "thread_goal") {
        return new Promise((resolve) => {
          answer = resolve;
        });
      }
      throw new Error(`unexpected ${request.type}`);
    });
    renderComposer({ harness: "codex" });
    const input = textarea();
    typeInto(input, "/goal all relay tests pass");
    fireEvent.keyDown(input, { key: "Enter" });
    fireEvent.keyDown(input, { key: "Enter" });
    const goalRequests = () => requests.filter((request) => request.type === "thread_goal");
    await waitFor(() => expect(goalRequests()).toHaveLength(1));
    // The person goes on typing while the computer answers.
    typeInto(input, "then tidy the docs");
    fireEvent.keyDown(input, { key: "Enter" });
    answer({ type: "thread_goal", goal: activeGoal });
    await waitFor(() => expect(input.value).toBe("then tidy the docs"));
    await act(async () => {
      await Promise.resolve();
    });
    expect(input.value).toBe("then tidy the docs");
    expect(goalRequests()).toHaveLength(1);
    expect(mock.sendMessage).not.toHaveBeenCalled();
  });

  it("keeps /goal in the box and sends nothing when the computer cannot be asked", async () => {
    // GPT P1: a failed lookup never turns a control into a chat message.
    const requests: Array<{ type: string }> = [];
    mock.request.mockImplementation(async (request: { type: string }) => {
      requests.push(request);
      throw new Error("the computer did not answer");
    });
    mock.sendMessage.mockResolvedValue("sent");
    renderComposer({ harness: "codex" });
    const input = textarea();
    typeInto(input, "/goal pause");
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() =>
      expect(requests.some((request) => request.type === "list_harness_commands")).toBe(true),
    );
    await act(async () => {
      await Promise.resolve();
    });
    expect(input.value).toBe("/goal pause");
    expect(mock.sendMessage).not.toHaveBeenCalled();
    expect(requests.some((request) => request.type === "thread_goal")).toBe(false);
  });

  it("sends a known goal's controls to its computer without a command list", async () => {
    const requests: Array<{ type: string; command?: unknown }> = [];
    mock.request.mockImplementation(async (request: { type: string; command?: unknown }) => {
      requests.push(request);
      if (request.type === "thread_goal") return { type: "thread_goal", goal: activeGoal };
      throw new Error("the command list is unavailable");
    });
    renderComposer({ harness: "codex", goal: activeGoal });
    const input = textarea();
    typeInto(input, "/goal pause");
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() =>
      expect(requests).toContainEqual(
        expect.objectContaining({ type: "thread_goal", command: { kind: "pause" } }),
      ),
    );
    await waitFor(() => expect(input.value).toBe(""));
    expect(mock.sendMessage).not.toHaveBeenCalled();
  });

  describe("pressed on one computer, answered with another in front", () => {
    /** Presses Enter on `/goal ship it`, then moves on while the computer is asked. */
    async function pressAndMoveOn(goals: { driver: "rein"; pause: boolean } | null) {
      let answerList: (value: unknown) => void = () => undefined;
      mock.request.mockImplementation(async (request: { type: string }) => {
        if (request.type === "thread_goal") return { type: "thread_goal", goal: null };
        return new Promise((resolve) => {
          answerList = resolve;
        });
      });
      mock.sendMessage.mockResolvedValue("sent");
      mock.front.key = "machine_a";
      renderComposer({ harness: "codex" });
      typeInto(textarea(), "/goal ship it");
      fireEvent.keyDown(textarea(), { key: "Enter" });
      mock.front.key = "machine_b";
      mock.restoredAttachments.push({
        id: "late",
        name: "late.png",
        mime: "image/png",
        size: 1,
        local_path: "",
      });
      act(() =>
        writeReferences(referencesKey("thread", HOST, THREAD), [
          { kind: "thread", threadId: "thr_late", host: HOST, title: "Late chip" },
        ]),
      );
      await act(async () => answerList({ type: "harness_commands", commands: [], goals }));
      await settleSends();
    }

    it("sets the goal on the first", async () => {
      await pressAndMoveOn({ driver: "rein", pause: true });
      expect(mock.request).toHaveBeenLastCalledWith(
        expect.objectContaining({ type: "thread_goal", thread_id: `${THREAD}@@machine_a` }),
      );
      expect(mock.sendMessage).not.toHaveBeenCalled();
    });

    it("sends the words there where goals do not work, and nothing added since", async () => {
      await pressAndMoveOn(null);
      expect(mock.sendMessage).toHaveBeenCalledTimes(1);
      expect(mock.sendMessage.mock.calls[0]?.slice(0, 3)).toEqual([
        `${THREAD}@@machine_a`,
        "/goal ship it",
        [],
      ]);
      expect(readReferences(referencesKey("thread", HOST, THREAD))).toHaveLength(1);
      expect(mock.discarded.flatMap(({ keys }) => keys)).toEqual([]);
    });
  });

  it.each([
    ["/goal ship it", "thread_goal"],
    ["/compact", "compact_thread"],
  ])("sends a recalled %s and gives back the draft it was recalled over", async (command, type) => {
    mock.state.logs[THREAD] = log([command]);
    mock.request.mockImplementation(async (request: { type: string }) => {
      if (request.type === "thread_goal") return { type: "thread_goal", goal: null };
      if (request.type === "compact_thread") return { type: "compact_started", owner: "rein" };
      return { type: "harness_commands", commands: [], goals: { driver: "rein", pause: true } };
    });
    renderComposer({ harness: "codex" });
    const input = textarea();
    typeInto(input, "half a thought");
    input.setSelectionRange(0, 0);
    fireEvent.keyDown(input, { key: "ArrowUp" });
    expect(input.value).toBe(command);
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() =>
      expect(mock.request).toHaveBeenCalledWith(expect.objectContaining({ type })),
    );
    await waitFor(() => expect(input.value).toBe("half a thought"));
    flushDrafts();
    expect(readThreadDraft(HOST, THREAD)).toBe("half a thought");
  });

  it("sends an old computer's /goal as a message and keeps words typed during the lookup", async () => {
    // GPT P0 (round 2): the fallback send clears only the draft it sent.
    let answerList: (value: unknown) => void = () => {};
    mock.request.mockImplementation(async (request: { type: string }) => {
      if (request.type === "list_harness_commands") {
        return new Promise((resolve) => {
          answerList = resolve;
        });
      }
      throw new Error(`unexpected ${request.type}`);
    });
    mock.sendMessage.mockResolvedValue("sent");
    renderComposer({ harness: "codex" });
    const input = textarea();
    typeInto(input, "/goal ship it");
    fireEvent.keyDown(input, { key: "Enter" });
    // The person goes on typing while the computer is asked.
    typeInto(input, "then tidy the docs");
    await act(async () => {
      answerList({ type: "harness_commands", commands: [] });
    });
    await waitFor(() => expect(mock.sendMessage).toHaveBeenCalledTimes(1));
    expect(mock.sendMessage.mock.calls[0]?.[1]).toBe("/goal ship it");
    await act(async () => {
      await Promise.resolve();
    });
    expect(input.value).toBe("then tidy the docs");
    flushDrafts();
    expect(readThreadDraft(HOST, THREAD)).toBe("then tidy the docs");
  });

  it("labels /goal while a turn runs, and the queue chord never stops the turn", async () => {
    // GPT P1 (round 2): the button says it sets the goal and stops the turn;
    // the opposite chord sends nothing.
    const requests = answerGoals({ driver: "rein", pause: true });
    mock.state.queues = {
      ...mock.state.queues,
      [THREAD]: { queued: [], total: 0, revision: 1 },
    };
    renderComposer({
      harness: "codex",
      agent_state: "thinking",
      active_turn_id: "turn_running",
      steer: true,
      queued_count: 0,
      queue_revision: 0,
    });
    const input = textarea();
    expect(screen.getByRole("button", { name: "Stop" }).dataset.action).toBe("stop");
    typeInto(input, "/goal ship it");
    const send = screen.getByRole("button", {
      name: "Set the goal: stops the running turn (Enter)",
    });
    expect(send.dataset.action).toBe("goal");
    expect(send.getAttribute("aria-description")).toBe(
      "Set the goal: stops the running turn (Enter)",
    );

    // The other chord (queue or steer) never interrupts.
    fireEvent.keyDown(input, { key: "Enter", ctrlKey: true });
    await act(async () => {
      await Promise.resolve();
    });
    expect(requests.some((request) => request.type === "thread_goal")).toBe(false);
    expect(mock.pushToast).toHaveBeenCalledWith(
      expect.objectContaining({
        title:
          "A goal command can't be queued or steered. Press Enter to send it now; it stops the running turn.",
      }),
    );
    expect(input.value).toBe("/goal ship it");
    expect(mock.sendMessage).not.toHaveBeenCalled();

    // The button does what it says.
    fireEvent.click(send);
    await waitFor(() =>
      expect(requests).toContainEqual(
        expect.objectContaining({
          type: "thread_goal",
          command: { kind: "set", objective: "ship it" },
        }),
      ),
    );
    expect(mock.sendMessage).not.toHaveBeenCalled();
  });

  it("names the running goal turn on the chip while one runs", () => {
    answerGoals({ driver: "rein", pause: true });
    renderComposer({
      harness: "codex",
      goal: activeGoal,
      agent_state: "thinking",
      active_turn_id: "turn_running",
    });
    const chip = screen.getByRole("region", { name: "Goal" });
    expect(chip.textContent).toContain("turn 4 of 20");
    expect(chip.textContent).not.toContain("3/20 turns");
  });

  it("offers Resume on a stopped goal and says why, and no pause on Claude Code's own goal", () => {
    answerGoals({ driver: "rein", pause: true });
    const { unmount } = renderComposer({
      harness: "codex",
      goal: { ...activeGoal, status: "stopped", halt: "turn_cap", turns: 20 },
    });
    const chip = screen.getByRole("region", { name: "Goal" });
    expect(chip.textContent).toContain("Goal stopped");
    expect(chip.textContent).toContain("Turn limit reached");
    expect(within(chip).getByRole("button", { name: "Resume the goal" })).toBeTruthy();
    unmount();
    renderComposer({
      harness: "claude_code",
      goal: (({ turn_cap: _cap, ...rest }) => ({ ...rest, driver: "harness" as const, turns: 0 }))(
        activeGoal,
      ),
    });
    const claude = screen.getByRole("region", { name: "Goal" });
    expect(within(claude).queryByRole("button", { name: "Pause the goal" })).toBeNull();
    expect(claude.textContent).not.toContain("turns");
    expect(within(claude).getByRole("button", { name: "Clear the goal" })).toBeTruthy();
  });
});

describe("Phone thread composer like T3 Code mobile (ADR-165)", () => {
  /** A thread between turns (the shared fixture still counts as Working). */
  const idle: Partial<ThreadSummary> = { tab: "done" };
  const runningTurn: Partial<ThreadSummary> = {
    agent_state: "thinking",
    active_turn_id: "turn_running",
    steer: true,
  };

  /**
   * jsdom has no layout: the box reports one 22 px line per line of text, as
   * a browser would for text that does not wrap.
   */
  function measureLines(): void {
    vi.spyOn(HTMLTextAreaElement.prototype, "scrollHeight", "get").mockImplementation(function (
      this: HTMLTextAreaElement,
    ) {
      return Math.max(1, this.value.split("\n").length) * 22;
    });
  }

  function pill(view: ReturnType<typeof render>): HTMLElement {
    const element = view.container.querySelector<HTMLElement>(".q-ph-pill");
    if (!element) throw new Error("No phone pill");
    return element;
  }

  /** The send slot: Send, or Stop while a turn runs and the box is empty. */
  function sendSlot(view: ReturnType<typeof render>): HTMLButtonElement {
    const button = view.container.querySelector<HTMLButtonElement>(".q-ph-tools .q-send");
    if (!button) throw new Error("No send slot");
    return button;
  }

  beforeEach(() => {
    mock.state.ui.phone = true;
    mock.sendMessage.mockResolvedValue("sent");
    setFollowUpBehavior("queue");
    measureLines();
  });

  it("lays out one row: + then the text, the model, the mic and Send", () => {
    const view = renderComposer();
    const row = view.container.querySelector(".q-ph-row");
    if (!row) throw new Error("No phone row");
    const parts = [
      within(row as HTMLElement).getByRole("button", { name: "Attach files" }),
      textarea(),
      row.querySelector("[data-model-picker-trigger]"),
      within(row as HTMLElement).getByRole("button", { name: "Test dictation" }),
      sendSlot(view),
    ];
    for (const [index, part] of parts.entries()) {
      expect(part, `part ${index}`).toBeTruthy();
      const next = parts[index + 1];
      if (next) {
        expect(
          (part as Node).compareDocumentPosition(next as Node) & Node.DOCUMENT_POSITION_FOLLOWING,
        ).toBeTruthy();
      }
    }
    expect(pill(view).hasAttribute("data-expanded")).toBe(false);
    // The model is its harness's logo alone; its name stays its accessible name.
    const model = row.querySelector("[data-model-picker-trigger]") as HTMLElement;
    expect(model.textContent).toContain("claude-sonnet-4-5");
    expect(model.querySelector(".truncate")).toBeNull();
    // No room in one row for the rewrite or the permission picker, whose
    // trigger is only an anchor for its shortcut, out of sight and reach.
    const permission = row.querySelector("[data-permission-trigger]") as HTMLElement;
    expect(permission.classList.contains("q-perm-anchor")).toBe(true);
    expect(permission.getAttribute("aria-hidden")).toBe("true");
    expect(permission.tabIndex).toBe(-1);
    expect(row.querySelector(".q-ph-enhance")).toBeNull();
  });

  it("moves the text above a toolbar row once it wraps, and back when it fits", () => {
    const view = renderComposer();
    const input = textarea();
    fireEvent.change(input, { target: { value: "first line\nsecond line" } });
    expect(pill(view).hasAttribute("data-expanded")).toBe(true);
    const row = view.container.querySelector(".q-ph-row") as HTMLElement;
    // The toolbar row adds the model's name, the permission picker and the rewrite.
    const model = row.querySelector("[data-model-picker-trigger]") as HTMLElement;
    expect(model.querySelector(".truncate")?.textContent).toBe("claude-sonnet-4-5");
    const permission = row.querySelector("[data-permission-trigger]") as HTMLElement;
    expect(permission.classList.contains("q-perm-anchor")).toBe(false);
    expect(permission.getAttribute("aria-hidden")).toBeNull();
    expect(view.container.querySelector(".q-ph-enhance button")).toBeTruthy();
    // The same box all along: the layout never remounts what is being typed.
    expect(textarea()).toBe(input);

    fireEvent.change(input, { target: { value: "one line" } });
    expect(pill(view).hasAttribute("data-expanded")).toBe(false);
    expect(textarea()).toBe(input);
  });

  it("keeps a long paste scrolled to its end in the expanded row", () => {
    const view = renderComposer();
    const input = textarea();
    fireEvent.change(input, { target: { value: "first line\nsecond line" } });
    expect(pill(view).hasAttribute("data-expanded")).toBe(true);
    // Measuring the unwrapped width squeezes the box, which a browser
    // answers by scrolling it back to its first line.
    const squeezed = vi
      .spyOn(HTMLTextAreaElement.prototype, "scrollWidth", "get")
      .mockImplementation(function (this: HTMLTextAreaElement) {
        this.scrollTop = 0;
        return 0;
      });
    const pasted = ["one", "two", "three", "four", "five", "six"].join("\n");
    // The browser has scrolled the caret's line (the last) into view.
    input.scrollTop = 44;
    fireEvent.change(input, { target: { value: pasted } });
    runAnimationFrames();
    expect(input.scrollTop).toBe(44);
    // Six lines wrap by their height alone: nothing squeezes the box.
    expect(squeezed).not.toHaveBeenCalled();
    expect(pill(view).hasAttribute("data-expanded")).toBe(true);
  });

  describe("when the box's width changes without its text", () => {
    /** 8 px a character; the one-row slot is `slot` wide, wrapped text 180 px more. */
    let slot = 200;
    /** The mic's width: 44 px, wider while it listens (its timer). */
    let mic = 44;
    type Report = (entries: { contentRect: { width: number } }[]) => void;
    /** Each observer's callback, by the element it watches. */
    let observers: { target: Element; callback: Report }[] = [];
    const boxWidth = (box: HTMLTextAreaElement) =>
      box.closest(".q-ph-pill")?.hasAttribute("data-expanded") ? slot + 180 : slot;
    /**
     * The observers report the box's and the mic's widths as a browser would
     * after layout; the composer re-lays itself out on the next frame.
     */
    const reportWidth = () => {
      act(() => {
        for (const { target, callback } of observers) {
          const width =
            target instanceof HTMLTextAreaElement
              ? boxWidth(target)
              : target.classList.contains("q-ph-mic")
                ? mic
                : 0;
          callback([{ contentRect: { width } }]);
        }
      });
      runAnimationFrames();
    };

    beforeEach(() => {
      slot = 200;
      mic = 44;
      observers = [];
      vi.stubGlobal(
        "ResizeObserver",
        class {
          callback: Report;
          constructor(callback: Report) {
            this.callback = callback;
          }
          observe(target: Element) {
            observers.push({ target, callback: this.callback });
          }
          disconnect() {
            observers = observers.filter((entry) => entry.callback !== this.callback);
          }
        },
      );
      vi.spyOn(HTMLTextAreaElement.prototype, "clientWidth", "get").mockImplementation(function (
        this: HTMLTextAreaElement,
      ) {
        return boxWidth(this);
      });
      vi.spyOn(HTMLTextAreaElement.prototype, "scrollHeight", "get").mockImplementation(function (
        this: HTMLTextAreaElement,
      ) {
        return Math.max(1, Math.ceil((this.value.length * 8) / boxWidth(this))) * 22;
      });
      vi.spyOn(HTMLTextAreaElement.prototype, "scrollWidth", "get").mockImplementation(function (
        this: HTMLTextAreaElement,
      ) {
        return this.style.whiteSpace === "pre" ? this.value.length * 8 : boxWidth(this);
      });
    });

    it("expands once a narrower screen wraps the line", () => {
      const view = renderComposer();
      reportWidth();
      // 19 characters, 152 px: one line in a 200 px slot.
      fireEvent.change(textarea(), { target: { value: "Run the tests again" } });
      expect(pill(view).hasAttribute("data-expanded")).toBe(false);
      slot = 120;
      reportWidth();
      expect(pill(view).hasAttribute("data-expanded")).toBe(true);
      // The switch's own width change is only noted: no flip back.
      reportWidth();
      expect(pill(view).hasAttribute("data-expanded")).toBe(true);
    });

    it("goes back to one row once a wider screen fits the line", () => {
      slot = 120;
      const view = renderComposer();
      reportWidth();
      fireEvent.change(textarea(), { target: { value: "Run the tests again" } });
      expect(pill(view).hasAttribute("data-expanded")).toBe(true);
      // Still too wide for the 120 px slot: the row keeps its layout.
      reportWidth();
      expect(pill(view).hasAttribute("data-expanded")).toBe(true);
      slot = 200;
      reportWidth();
      expect(pill(view).hasAttribute("data-expanded")).toBe(false);
      reportWidth();
      expect(pill(view).hasAttribute("data-expanded")).toBe(false);
    });

    it("goes back to one row when dictation ends without an edit", () => {
      const view = renderComposer();
      reportWidth();
      // 19 characters, 152 px: one line in the 200 px slot.
      fireEvent.change(textarea(), { target: { value: "Run the tests again" } });
      expect(pill(view).hasAttribute("data-expanded")).toBe(false);
      // Dictation starts: the mic's timer takes 60 px from the one row.
      mic = 104;
      slot = 140;
      reportWidth();
      expect(pill(view).hasAttribute("data-expanded")).toBe(true);
      // Under wrapped text the box keeps its width; only the mic shrinks back.
      mic = 44;
      slot = 200;
      reportWidth();
      expect(pill(view).hasAttribute("data-expanded")).toBe(false);
    });

    it("lays out once a frame, never inside the observers' callbacks", () => {
      const view = renderComposer();
      reportWidth();
      fireEvent.change(textarea(), { target: { value: "Run the tests again" } });
      slot = 120;
      act(() => {
        for (const { target, callback } of observers) {
          if (target instanceof HTMLTextAreaElement) callback([{ contentRect: { width: 120 } }]);
        }
      });
      // Still the old layout until the frame runs.
      expect(pill(view).hasAttribute("data-expanded")).toBe(false);
      runAnimationFrames();
      expect(pill(view).hasAttribute("data-expanded")).toBe(true);
    });
  });

  it("opens the permission menu from its shortcut in the one row, at once", async () => {
    const view = renderComposer();
    textarea().focus();
    expect(pill(view).hasAttribute("data-expanded")).toBe(false);
    await act(async () => {
      window.dispatchEvent(new CustomEvent("rein:permissions"));
    });
    expect(screen.getByRole("menuitemradio", { name: "Plan" })).toBeTruthy();
    await act(async () => {
      fireEvent.keyDown(screen.getByRole("menuitemradio", { name: "Plan" }), { key: "Escape" });
    });
    await waitFor(() => expect(screen.queryByRole("menuitemradio", { name: "Plan" })).toBeNull());
    // Focus goes back to the box, not to the hidden trigger.
    expect(document.activeElement).toBe(textarea());
    // Nothing is left waiting to open once the text wraps.
    fireEvent.change(textarea(), { target: { value: "first line\nsecond line" } });
    expect(pill(view).hasAttribute("data-expanded")).toBe(true);
    expect(screen.queryByRole("menuitemradio", { name: "Plan" })).toBeNull();
  });

  it("keeps an empty box one line high however its placeholder would wrap", () => {
    // A browser counts a placeholder that wraps in an empty box's height.
    vi.spyOn(HTMLTextAreaElement.prototype, "scrollHeight", "get").mockImplementation(function (
      this: HTMLTextAreaElement,
    ) {
      return this.value.length === 0 ? 44 : Math.max(1, this.value.split("\n").length) * 22;
    });
    const view = renderComposer();
    runAnimationFrames();
    expect(textarea().placeholder).toBe("Reply to Claude Code");
    expect(textarea().hasAttribute("data-suggestion")).toBe(false);
    expect(textarea().style.height).toBe("22px");
    expect(pill(view).hasAttribute("data-expanded")).toBe(false);
  });

  it("lets the offline reason wrap and expand the row, so it can be read", () => {
    // A browser counts a placeholder that wraps in an empty box's height; the
    // reason is long enough to wrap in the one-row slot.
    vi.spyOn(HTMLTextAreaElement.prototype, "scrollHeight", "get").mockImplementation(function (
      this: HTMLTextAreaElement,
    ) {
      if (this.value.length === 0) return 44;
      return this.value.length > 40 ? 44 : Math.max(1, this.value.split("\n").length) * 22;
    });
    mock.state.hosts.host_ui = { online: false, name: "atlas" };
    try {
      const view = renderComposer(idle);
      runAnimationFrames();
      const input = textarea();
      expect(input.placeholder).toContain("atlas");
      expect(input.hasAttribute("data-reason")).toBe(true);
      // Not cut to one line: the box is as tall as the reason's words.
      expect(input.style.height).toBe("44px");
      expect(pill(view).hasAttribute("data-expanded")).toBe(true);
    } finally {
      mock.state.hosts.host_ui = { online: true, name: "atlas" };
    }
  });

  describe("with a suggestion offered in the empty box", () => {
    /** 8 px a character; the one-row slot is 200 px wide, wrapped text 380 px. */
    const widthOf = (box: HTMLTextAreaElement) => {
      const set = Number.parseFloat(box.style.width);
      if (Number.isFinite(set) && set > 0) return set;
      return box.closest(".q-ph-pill")?.hasAttribute("data-expanded") ? 380 : 200;
    };
    const offering = (text: string): Partial<ThreadSummary> => ({
      ...idle,
      suggested_prompt: { text, turn_id: "turn_9" },
    });

    beforeEach(() => {
      resetDismissedSuggestions();
      vi.spyOn(HTMLTextAreaElement.prototype, "getBoundingClientRect").mockImplementation(function (
        this: HTMLTextAreaElement,
      ) {
        return { width: widthOf(this), height: 22 } as DOMRect;
      });
      vi.spyOn(HTMLTextAreaElement.prototype, "clientWidth", "get").mockImplementation(function (
        this: HTMLTextAreaElement,
      ) {
        return widthOf(this);
      });
      vi.spyOn(HTMLTextAreaElement.prototype, "scrollHeight", "get").mockImplementation(function (
        this: HTMLTextAreaElement,
      ) {
        return Math.max(1, Math.ceil((this.value.length * 8) / widthOf(this))) * 22;
      });
      vi.spyOn(HTMLTextAreaElement.prototype, "scrollWidth", "get").mockImplementation(function (
        this: HTMLTextAreaElement,
      ) {
        return this.style.whiteSpace === "pre" ? this.value.length * 8 : widthOf(this);
      });
    });

    it("keeps one row for a short one", () => {
      const view = renderComposer(offering("Run the full test suite"));
      runAnimationFrames();
      expect(textarea().getAttribute("data-suggestion")).toBe("");
      expect(pill(view).hasAttribute("data-expanded")).toBe(false);
    });

    it("keeps one row for a long one too, until it is taken", () => {
      const long = "Run the full test suite again and fix whatever breaks first";
      const view = renderComposer(offering(long));
      runAnimationFrames();
      // It comes by itself, so nothing moves for it (ADR-295).
      expect(pill(view).hasAttribute("data-expanded")).toBe(false);
      expect(textarea().style.height).toBe("22px");
      expect(textarea().placeholder).toBe(long);
      expect(textarea().title).toBe(long);
      // The person's own words, once they are: laid out like any others.
      fireEvent.click(screen.getByRole("button", { name: "Use suggestion" }));
      runAnimationFrames();
      expect(pill(view).hasAttribute("data-expanded")).toBe(true);
    });

    it("floats its button, unless a stash has a row for it to join", () => {
      const row = (view: ReturnType<typeof renderComposer>) =>
        view.container.querySelector<HTMLElement>(".q-ph-suggest");
      const alone = renderComposer(offering("Run the full test suite"));
      expect(row(alone)?.dataset.float).toBe("");
      alone.unmount();
      pushStash(stashKey("thread", HOST, THREAD), {
        text: "older",
        attachments: [],
        references: [],
        at: 1,
      });
      const beside = renderComposer(offering("Run the full test suite"));
      expect(row(beside)?.dataset.float).toBeUndefined();
      expect(within(row(beside) as HTMLElement).getAllByRole("button")).toHaveLength(2);
    });
  });

  it("stays one row for an empty box", () => {
    const view = renderComposer();
    fireEvent.change(textarea(), { target: { value: "a\nb" } });
    fireEvent.change(textarea(), { target: { value: "" } });
    expect(pill(view).hasAttribute("data-expanded")).toBe(false);
  });

  it("always shows Send, disabled while there is nothing to send", () => {
    const view = renderComposer(idle);
    const send = sendSlot(view);
    expect(send.getAttribute("aria-label")).toBe("Send reply");
    expect(send.disabled).toBe(true);
    fireEvent.change(textarea(), { target: { value: "hello" } });
    expect(sendSlot(view).disabled).toBe(false);
    expect(sendSlot(view).classList.contains("ready")).toBe(true);
  });

  it("stops the running turn from the send slot when the box is empty", () => {
    const view = renderComposer(runningTurn);
    const stop = screen.getByRole("button", { name: "Stop" });
    expect(stop).toBe(sendSlot(view));
    fireEvent.click(stop);
    expect(mock.interruptThread).toHaveBeenCalledWith(THREAD);
    expect(mock.sendMessage).not.toHaveBeenCalled();
  });

  it("sends nothing with a finger put down on Send for a turn that then ended", async () => {
    mock.sendMessage.mockResolvedValue("sent");
    const view = renderComposer(runningTurn);
    fireEvent.change(textarea(), { target: { value: "for that turn" } });
    fireEvent.pointerDown(sendSlot(view));
    view.rerender(
      <WorkspaceFilesContext.Provider value={fileLister}>
        <Composer summary={{ ...summary, agent_state: "idle" }} />
      </WorkspaceFilesContext.Provider>,
    );
    // Without a choice to hold it for, it is another button by now.
    fireEvent.click(sendSlot(view), { detail: 1 });
    fireEvent.pointerCancel(sendSlot(view));
    await settleSends();
    expect(mock.sendMessage).not.toHaveBeenCalled();
    fireEvent.click(sendSlot(view));
    await waitFor(() => expect(mock.sendMessage).toHaveBeenCalledTimes(1));
  });

  it("keeps Send, disabled with the tray's reason, while a file uploads or failed", async () => {
    for (const phase of ["uploading", "failed"] as const) {
      mock.tray.pending.splice(0, mock.tray.pending.length, {
        key: `pending-${phase}`,
        phase,
        name: "notes.txt",
      });
      mock.tray.blockedReason =
        phase === "uploading"
          ? "Wait for the files to finish uploading."
          : "Remove the failed file.";
      const view = renderComposer(runningTurn);
      expect(screen.queryByRole("button", { name: "Stop" }), phase).toBeNull();
      const send = sendSlot(view);
      expect(send.getAttribute("data-action"), phase).toBe("queue");
      expect(send.disabled, phase).toBe(true);
      // Heard on the button, and shown over the spot around it: a disabled button
      // may get no pointer.
      expect(send.getAttribute("aria-description"), phase).toBe(mock.tray.blockedReason);
      const spot = send.parentElement as HTMLElement;
      fireEvent.pointerEnter(spot, { pointerType: "mouse" });
      fireEvent.pointerMove(spot, { pointerType: "mouse" });
      // The file's own Remove has a tip as well.
      await waitFor(
        () =>
          expect(
            screen.getAllByRole("tooltip", { hidden: true }).map((tip) => tip.textContent),
            phase,
          ).toContain(mock.tray.blockedReason),
        { timeout: 3_000 },
      );
      cleanup();
    }
  });

  it("changes nothing for a drop of a second or two, then says the computer is gone (ADR-297)", () => {
    vi.useFakeTimers();
    try {
      mock.state.connection = { status: "degraded", downSince: Date.now() };
      renderComposer(runningTurn);
      const words = textarea().placeholder;
      expect(words).not.toContain("reconnects");
      act(() => {
        vi.advanceTimersByTime(1_000);
      });
      const stop = screen.getByRole("button", { name: "Stop" });
      expect(textarea().placeholder).toBe(words);
      // Still a Stop: the client holds the request until the link is back.
      fireEvent.click(stop);
      expect(mock.interruptThread).toHaveBeenCalledWith(THREAD);

      act(() => {
        vi.advanceTimersByTime(2_000);
      });
      expect(screen.queryByRole("button", { name: "Stop" })).toBeNull();
      expect(textarea().placeholder).toContain("reconnects");
    } finally {
      vi.useRealTimers();
    }
  });

  it("offers no Stop for a thread that only waits while the link is down, however briefly", () => {
    const waiting = {
      agent_state: "waiting" as const,
      active_turn_id: null,
      waits: [{ kind: "pull_request", repository: "a/b", number: 1 }],
    } as unknown as Partial<ThreadSummary>;
    renderComposer({ ...runningTurn, ...waiting });
    // There is no turn to name, but the request goes out at once.
    expect(screen.getByRole("button", { name: "Stop" })).toBeTruthy();
    cleanup();
    mock.state.connection = { status: "degraded", downSince: Date.now() };
    renderComposer({ ...runningTurn, ...waiting });
    expect(screen.queryByRole("button", { name: "Stop" })).toBeNull();
  });

  it("says at once when the client gave up", () => {
    mock.state.connection = { status: "offline" };
    renderComposer(runningTurn);
    expect(screen.queryByRole("button", { name: "Stop" })).toBeNull();
    expect(textarea().placeholder).toContain("reconnects");
  });

  it("says in words why files hold Send back while the computer is out of reach", () => {
    mock.state.connection.status = "offline";
    mock.tray.pending.push({ key: "wait", phase: "uploading", name: "photo.jpg" });
    const view = renderComposer(idle);
    expect(sendSlot(view).disabled).toBe(true);
    expect(screen.getByRole("status").textContent).toContain("Files wait here until atlas is back");
    // Not the promise that the reply sends by itself.
    expect(textarea().placeholder).not.toContain("reconnects");
  });

  it("brings back the newest stashed prompt with a button above the box", () => {
    const key = stashKey("thread", HOST, THREAD);
    for (const text of ["older", "newer"]) {
      pushStash(key, { text, attachments: [], references: [], at: 1 });
    }
    const view = renderComposer(idle);
    const restore = screen.getByRole("button", { name: /Bring back the stashed prompt/ });
    expect(restore.textContent).toBe("Stashed · 2");
    expect(pill(view).contains(restore)).toBe(false);

    // With a draft in the box a tap says what it waits for and moves nothing.
    typeInto(textarea(), "a draft");
    expect(restore.getAttribute("aria-disabled")).toBe("true");
    fireEvent.click(restore);
    expect(textarea().value).toBe("a draft");
    expect(readStashes(key)).toHaveLength(2);
    expect(mock.pushToast).toHaveBeenCalledWith(
      expect.objectContaining({ title: expect.stringContaining("Send or clear") }),
    );

    typeInto(textarea(), "");
    fireEvent.click(restore);
    expect(textarea().value).toBe("newer");
    expect(readStashes(key).map((stash) => stash.text)).toEqual(["older"]);
  });

  it("disables the phone Stop slot while waiting for confirmation", () => {
    const view = renderComposer({
      ...runningTurn,
      turn_controls: { stopping: true, queue_held: true, steer_ready: false },
    });
    expect(sendSlot(view).disabled).toBe(true);
    expect(screen.getByText("Stopping…")).toBeTruthy();
  });

  it("offers Force stop only for the unresponsive turn", () => {
    renderComposer({
      ...runningTurn,
      turn_controls: {
        stopping: true,
        queue_held: true,
        steer_ready: false,
        force_stop: "stop:turn",
      },
    });
    expect(screen.getByText("Agent not responding to Stop")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Force stop" }));
    expect(mock.forceStopTurn).toHaveBeenCalledWith(THREAD, "stop:turn");
  });

  it("turns the slot back into Queue or Steer once there is text", () => {
    const view = renderComposer(runningTurn);
    fireEvent.change(textarea(), { target: { value: "also check the docs" } });
    expect(screen.queryByRole("button", { name: "Stop" })).toBeNull();
    expect(sendSlot(view).getAttribute("data-action")).toBe("queue");
    cleanup();
    setFollowUpBehavior("steer");
    const steering = renderComposer(runningTurn);
    fireEvent.change(textarea(), { target: { value: "also check the docs" } });
    expect(sendSlot(steering).getAttribute("data-action")).toBe("steer");
  });

  it("offers Stop only while the computer is reachable and a turn runs: not offline, nor while idle", () => {
    const between = renderComposer(idle);
    expect(screen.queryByRole("button", { name: "Stop" })).toBeNull();
    expect(sendSlot(between).getAttribute("aria-label")).toBe("Send reply");
    cleanup();
    mock.state.connection.status = "offline";
    const offline = renderComposer(runningTurn);
    expect(screen.queryByRole("button", { name: "Stop" })).toBeNull();
    expect(sendSlot(offline).disabled).toBe(true);
    cleanup();
    mock.state.connection.status = "online";
    mock.state.hosts.host_ui = { online: false, name: "atlas" };
    try {
      renderComposer(runningTurn);
      expect(screen.queryByRole("button", { name: "Stop" })).toBeNull();
    } finally {
      mock.state.hosts.host_ui = { online: true, name: "atlas" };
    }
  });

  it("keeps the queued message's check in the slot while editing it", () => {
    mock.state.queues = {
      [THREAD]: {
        queued: [
          {
            message_id: "queued-1",
            text: "queued words",
            attachments: [],
            queued_at: "2026-01-01T00:00:00.000Z",
            steerable: true,
            delivery_unknown: false,
          },
        ],
        total: 1,
        revision: 1,
      },
    };
    const view = renderComposer({ ...runningTurn, queued_count: 1 });
    act(() => {
      window.dispatchEvent(
        new CustomEvent("rein:edit-queued", {
          detail: {
            threadId: THREAD,
            message: (mock.state.queues[THREAD]?.queued ?? [])[0],
          },
        }),
      );
    });
    // Emptied while editing: still Save, never Stop.
    fireEvent.change(textarea(), { target: { value: "" } });
    expect(screen.queryByRole("button", { name: "Stop" })).toBeNull();
    expect(sendSlot(view).getAttribute("data-action")).toBe("save");
  });

  it("offers Queue and Steer on a long press only while a steerable turn runs", async () => {
    // The menu scrolls its highlighted row into view; jsdom has no layout.
    Element.prototype.scrollIntoView = vi.fn();
    const between = renderComposer(idle);
    fireEvent.change(textarea(), { target: { value: "words" } });
    expect(between.container.querySelector(".q-ph-send-hold")).toBeNull();
    expect(sendSlot(between).hasAttribute("aria-describedby")).toBe(false);
    cleanup();
    const noSteer = renderComposer({ ...runningTurn, steer: false });
    fireEvent.change(textarea(), { target: { value: "words" } });
    expect(noSteer.container.querySelector(".q-ph-send-hold")).toBeNull();
    cleanup();
    mock.state.connection.status = "offline";
    const offline = renderComposer(runningTurn);
    fireEvent.change(textarea(), { target: { value: "words" } });
    expect(offline.container.querySelector(".q-ph-send-hold")).toBeNull();
    cleanup();
    mock.state.connection.status = "online";
    // The words above wait as the thread's draft; this composer starts empty.
    writeThreadDraft(HOST, THREAD, "");
    flushDrafts();

    const view = renderComposer(runningTurn);
    // Empty: the slot is Stop, which has no choice to offer.
    expect(view.container.querySelector(".q-ph-send-hold")).toBeNull();
    fireEvent.change(textarea(), { target: { value: "steer this way" } });
    const hold = view.container.querySelector(".q-ph-send-hold");
    expect(hold).toBeTruthy();
    // A role-less wrapper carries no name; Send itself says it can be held.
    expect(hold?.hasAttribute("aria-label")).toBe(false);
    const holdHint = sendSlot(view).getAttribute("aria-describedby") ?? "";
    expect(document.getElementById(holdHint)?.textContent).toBe("Hold for Queue or Steer");
    // A plain tap still queues, the default.
    expect(sendSlot(view).getAttribute("data-action")).toBe("queue");
    await act(async () => {
      fireEvent.contextMenu(sendSlot(view), { clientX: 300, clientY: 700 });
    });
    expect(screen.getByRole("menuitem", { name: /Queue/ })).toBeTruthy();
    // The default is said, not only drawn as a check.
    const described = (name: RegExp) => {
      const ids = screen.getByRole("menuitem", { name }).getAttribute("aria-describedby") ?? "";
      return ids
        .split(/\s+/)
        .filter(Boolean)
        .map((id) => document.getElementById(id)?.textContent ?? "")
        .join(" ");
    };
    expect(described(/Queue/)).toContain("Current default");
    expect(described(/Steer/)).not.toContain("Current default");
    await act(async () => {
      fireEvent.click(screen.getByRole("menuitem", { name: /Steer/ }));
    });
    await waitFor(() => expect(mock.sendMessage).toHaveBeenCalledTimes(1));
    expect(mock.sendMessage).toHaveBeenLastCalledWith(
      THREAD,
      "steer this way",
      [],
      expect.objectContaining({ steer: true }),
    );
  });
});

describe("Desktop composer layout guard (ADR-165 leaves it alone)", () => {
  it("keeps its structure: tray, input, footer with the controls and Send last", () => {
    // Between turns, so the slot is Send (a running turn's is Stop, below).
    const view = renderComposer({ tab: "done" });
    const root = view.container.querySelector("fieldset.q-composer");
    if (!root) throw new Error("No desktop composer");
    expect(view.container.querySelector(".q-ph-pill, .q-ph-row")).toBeNull();
    const footer = root.querySelector(":scope > .q-comp-f");
    if (!footer) throw new Error("No footer");
    const labels = Array.from(footer.children).map(
      (child) =>
        child.getAttribute("aria-label") ??
        child.querySelector("button")?.getAttribute("aria-label") ??
        child.className,
    );
    expect(labels).toEqual([
      "Attach files",
      "Mention a file, thread, project or model",
      "Test dictation",
      expect.any(String),
      "grow",
      "q-tctrls",
      "Send reply",
    ]);
    // The model keeps its name and the permission picker its place.
    const model = footer.querySelector("[data-model-picker-trigger]") as HTMLElement;
    expect(model.querySelector(".truncate")?.textContent).toBe("claude-sonnet-4-5");
    expect(footer.querySelector("[data-permission-trigger]")).toBeTruthy();
    // Send is the last control, alone in the spot its tip shows over.
    const send = Array.from(footer.querySelectorAll("button")).at(-1);
    expect(send?.classList.contains("q-send")).toBe(true);
    expect(footer.lastElementChild?.children).toHaveLength(1);
    expect(footer.lastElementChild?.firstElementChild).toBe(send);
  });
});

/** Lets a send that started run until it would reach the daemon. */
async function settleSends(): Promise<void> {
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 0));
  });
}

describe("Stop in Send's place on a desktop, as in T3 Code", () => {
  it("is disabled and says Stopping… while the stop is on its way", () => {
    const view = renderComposer({
      tab: "working",
      agent_state: "thinking",
      active_turn_id: "turn_1",
      turn_controls: { stopping: true, queue_held: true, steer_ready: false },
    });
    const slot = view.container.querySelector(".q-comp-f .q-send") as HTMLButtonElement;
    expect(slot.getAttribute("data-action")).toBe("stop");
    expect(slot.disabled).toBe(true);
    expect(slot.getAttribute("aria-label")).toBe("Stopping…");
    expect(screen.getByText("Stopping…")).toBeTruthy();
  });

  const runningTurn: Partial<ThreadSummary> = {
    agent_state: "thinking",
    active_turn_id: "turn_running",
    steer: true,
  };

  /** The footer's last button: Send, or Stop while a turn runs and the box is empty. */
  function sendSlot(view: ReturnType<typeof render>): HTMLButtonElement {
    const button = view.container.querySelector<HTMLButtonElement>(".q-comp-f .q-send");
    if (!button) throw new Error("No send slot");
    return button;
  }

  it("stops the running turn from the send slot, with nothing above the box", () => {
    const view = renderComposer(runningTurn);
    const stop = screen.getByRole("button", { name: "Stop" });
    expect(stop).toBe(sendSlot(view));
    expect(stop.dataset.action).toBe("stop");
    expect(stop.hasAttribute("title")).toBe(false);
    // The only Stop is the slot's.
    expect(screen.getAllByRole("button", { name: "Stop" })).toHaveLength(1);
    // Pressing it leaves the caret in the box, as in T3.
    const press = createEvent.pointerDown(stop);
    fireEvent(stop, press);
    expect(press.defaultPrevented).toBe(true);
    // What a browser sends for a mouse or a finger: 0 is a key's or a script's click.
    fireEvent.click(stop, { detail: 1 });
    fireEvent.pointerCancel(stop);
    expect(mock.interruptThread).toHaveBeenCalledWith(THREAD);
    expect(mock.sendMessage).not.toHaveBeenCalled();
  });

  it("does with a held Space only what the button said when it went down", async () => {
    mock.sendMessage.mockResolvedValue("sent");
    const view = renderComposer(runningTurn);
    const again = (turn: Partial<ThreadSummary>) =>
      view.rerender(
        <WorkspaceFilesContext.Provider value={fileLister}>
          <Composer summary={{ ...summary, ...turn }} />
        </WorkspaceFilesContext.Provider>,
      );
    /** Space goes down, `then` happens, and the browser clicks as it is let go. */
    const held = async (then: () => void) => {
      const button = sendSlot(view);
      fireEvent.keyDown(button, { key: " " });
      then();
      expect(sendSlot(view)).toBe(button);
      fireEvent.keyUp(button, { key: " " });
      fireEvent.click(button, { detail: 0 });
      await settleSends();
    };
    // Stop, for a turn that ended while the next one began.
    await held(() => again({ ...runningTurn, active_turn_id: "turn_next" }));
    expect(mock.interruptThread).not.toHaveBeenCalled();

    // A message for the running turn, which ended.
    fireEvent.change(textarea(), { target: { value: "one" } });
    await held(() => again({ agent_state: "idle" }));
    expect(mock.sendMessage).not.toHaveBeenCalled();

    // Another window's draft in place of this one, once this one's words are saved:
    // before that they are the newer ones, and stay.
    await held(() => {
      act(() => {
        flushDrafts();
        const key = draftStorageKey("thread", HOST, THREAD);
        const newValue = JSON.stringify({ text: "two", updatedAt: Date.now() + 1000 });
        window.localStorage.setItem(key, newValue);
        window.dispatchEvent(new StorageEvent("storage", { key, newValue }));
      });
      expect(textarea().value).toBe("two");
    });
    expect(mock.sendMessage).not.toHaveBeenCalled();

    // Typing goes on the same draft: a phone's keyboard corrects a word this late.
    fireEvent.change(textarea(), { target: { value: "two wrods" } });
    await held(() => fireEvent.change(textarea(), { target: { value: "two words" } }));
    expect(mock.sendMessage).toHaveBeenCalledTimes(1);
    expect(mock.sendMessage.mock.calls[0]?.[1]).toBe("two words");
  });

  it("gives the slot back to Send as soon as the turn ends, not after the exit grace", () => {
    // The daemon still says `working` for two seconds after a turn ends;
    // nothing is left to stop then.
    const view = renderComposer({ agent_state: "done", working: true });
    expect(screen.queryByRole("button", { name: "Stop" })).toBeNull();
    expect(sendSlot(view).getAttribute("aria-label")).toBe("Send reply");
  });

  it("is Queue with text, Stop again when the box empties, and Send once the turn ends", () => {
    const view = renderComposer(runningTurn);
    fireEvent.change(textarea(), { target: { value: "also check the docs" } });
    expect(screen.queryByRole("button", { name: "Stop" })).toBeNull();
    expect(sendSlot(view).dataset.action).toBe("queue");
    fireEvent.change(textarea(), { target: { value: "   " } });
    expect(sendSlot(view).dataset.action).toBe("stop");
    view.rerender(
      <WorkspaceFilesContext.Provider value={fileLister}>
        <Composer summary={{ ...summary, tab: "done" }} />
      </WorkspaceFilesContext.Provider>,
    );
    expect(screen.queryByRole("button", { name: "Stop" })).toBeNull();
    expect(sendSlot(view).getAttribute("aria-label")).toBe("Send reply");
  });

  it("never stops or sends on Enter in an empty or blank box while a turn runs", async () => {
    renderComposer(runningTurn);
    const input = textarea();
    fireEvent.keyDown(input, { key: "Enter", code: "Enter" });
    fireEvent.change(input, { target: { value: "  \n " } });
    fireEvent.keyDown(input, { key: "Enter", code: "Enter" });
    await settleSends();
    expect(mock.interruptThread).not.toHaveBeenCalled();
    expect(mock.sendMessage).not.toHaveBeenCalled();
  });
});

describe("Enter and Shift+Enter like T3 Code", () => {
  const idle: Partial<ThreadSummary> = { agent_state: "idle", tab: "done" };

  /** A phone or tablet: the main pointer is a finger. */
  function stubTouchPointer(): void {
    vi.stubGlobal("matchMedia", (query: string) => ({
      matches: query === "(pointer: coarse)",
      media: query,
      onchange: null,
      addEventListener: () => undefined,
      removeEventListener: () => undefined,
      addListener: () => undefined,
      removeListener: () => undefined,
      dispatchEvent: () => false,
    }));
  }

  it("sends on Enter and keeps Shift+Enter a newline on a desktop", async () => {
    renderComposer(idle);
    const input = textarea();
    fireEvent.change(input, { target: { value: "first line" } });
    const shiftEnter = createEvent.keyDown(input, { key: "Enter", code: "Enter", shiftKey: true });
    fireEvent(input, shiftEnter);
    expect(shiftEnter.defaultPrevented).toBe(false);
    expect(mock.sendMessage).not.toHaveBeenCalled();
    fireEvent.keyDown(input, { key: "Enter", code: "Enter" });
    await waitFor(() =>
      expect(mock.sendMessage).toHaveBeenCalledWith(THREAD, "first line", [], expect.anything()),
    );
  });

  it("sends nothing on Alt+Enter, whatever Enter does", async () => {
    for (const multiline of [false, true]) {
      setMultilineEnter(multiline);
      renderComposer(idle);
      const input = textarea();
      fireEvent.change(input, { target: { value: "first line" } });
      const press = createEvent.keyDown(input, { key: "Enter", code: "Enter", altKey: true });
      fireEvent(input, press);
      expect(press.defaultPrevented).toBe(false);
      cleanup();
    }
    await settleSends();
    expect(mock.sendMessage).not.toHaveBeenCalled();
  });

  it("sends nothing on AltGr+Enter, however AltGr is reported", async () => {
    renderComposer(idle);
    const input = textarea();
    fireEvent.change(input, { target: { value: "first line" } });
    for (const held of [{ ctrlKey: true, altKey: true }, {}]) {
      const press = createEvent.keyDown(input, { key: "Enter", code: "Enter", ...held });
      Object.defineProperty(press, "getModifierState", {
        value: (key: string) => key === "AltGraph",
      });
      fireEvent(input, press);
      expect(press.defaultPrevented).toBe(false);
    }
    await settleSends();
    expect(mock.sendMessage).not.toHaveBeenCalled();
  });

  it("never sends a blank box", async () => {
    renderComposer(idle);
    const input = textarea();
    fireEvent.change(input, { target: { value: " \n\t " } });
    fireEvent.keyDown(input, { key: "Enter", code: "Enter" });
    await settleSends();
    expect(mock.sendMessage).not.toHaveBeenCalled();
  });

  it("lets an IME's Enter confirm the composition instead of sending", async () => {
    renderComposer(idle);
    const input = textarea();
    fireEvent.change(input, { target: { value: "にほんご" } });
    fireEvent.keyDown(input, { key: "Enter", code: "Enter", isComposing: true });
    // Safari: the confirming key arrives after compositionend, as keyCode 229.
    fireEvent.keyDown(input, { key: "Enter", code: "Enter", keyCode: 229 });
    await settleSends();
    expect(mock.sendMessage).not.toHaveBeenCalled();
    expect(input.value).toBe("にほんご");
  });

  it("makes an on-screen keyboard's Enter a newline on a touch device; Send sends", async () => {
    stubTouchPointer();
    renderComposer(idle);
    const input = textarea();
    fireEvent.change(input, { target: { value: "one" } });
    // An on-screen key has no physical code.
    const enter = createEvent.keyDown(input, { key: "Enter", code: "" });
    fireEvent(input, enter);
    expect(enter.defaultPrevented).toBe(false);
    expect(mock.sendMessage).not.toHaveBeenCalled();
    // A keyboard that does report a code is still caught while it covers the window.
    vi.stubGlobal("visualViewport", { height: 300, scale: 1 });
    const covered = createEvent.keyDown(input, { key: "Enter", code: "Enter" });
    fireEvent(input, covered);
    expect(covered.defaultPrevented).toBe(false);
    await settleSends();
    expect(mock.sendMessage).not.toHaveBeenCalled();

    fireEvent.click(screen.getByRole("button", { name: "Send reply" }));
    await waitFor(() =>
      expect(mock.sendMessage).toHaveBeenCalledWith(THREAD, "one", [], expect.anything()),
    );
  });

  it("lets an on-screen keyboard's Enter pick a menu row, and Cmd/Ctrl+Enter still send", async () => {
    stubTouchPointer();
    renderComposer(idle);
    const input = textarea();
    typeInto(input, "@read");
    await waitFor(() => expect(option(/README\.md/)).not.toBeNull(), { timeout: 1_000 });
    fireEvent.keyDown(input, { key: "Enter", code: "" });
    runAnimationFrames();
    expect(input.value).toBe("@README.md ");

    fireEvent.change(input, { target: { value: "go" } });
    fireEvent.keyDown(input, { key: "Enter", code: "", ctrlKey: true });
    await waitFor(() =>
      expect(mock.sendMessage).toHaveBeenCalledWith(THREAD, "go", [], expect.anything()),
    );
  });

  it("still sends on a tablet's hardware Enter", async () => {
    stubTouchPointer();
    renderComposer(idle);
    const input = textarea();
    fireEvent.change(input, { target: { value: "from the keyboard case" } });
    fireEvent.keyDown(input, { key: "Enter", code: "Enter" });
    await waitFor(() =>
      expect(mock.sendMessage).toHaveBeenCalledWith(
        THREAD,
        "from the keyboard case",
        [],
        expect.anything(),
      ),
    );
  });
});

/** Looks once a render that changed `of` is over, before effects that wait for the paint. */
function Seen({ of: shown, look }: { of: string; look: () => void }) {
  // biome-ignore lint/correctness/useExhaustiveDependencies: `of` is the trigger
  useLayoutEffect(() => {
    queueMicrotask(look);
  }, [shown]);
  return null;
}

it("writes in the direction of the words in the box", () => {
  renderComposer();
  expect(textarea().getAttribute("dir")).toBe("auto");
});

it("offers no prompt while a message is on its way, and again if it was not sent", () => {
  resetDismissedSuggestions();
  const suggested: Partial<ThreadSummary> = {
    agent_state: "done",
    suggested_prompt: { text: "Run the tests", turn_id: "turn_9" },
  };
  const pending = { id: "p1", text: "go", attachments: [], at: "", sending: true };
  mock.state.logs[THREAD] = { ...log([]), pending: [pending] };
  const view = renderComposer(suggested);
  expect(textarea().hasAttribute("data-suggestion")).toBe(false);
  view.unmount();
  mock.state.logs[THREAD] = {
    ...log([]),
    pending: [{ ...pending, sending: false, unsent: true }],
  };
  renderComposer(suggested);
  expect(textarea().hasAttribute("data-suggestion")).toBe(true);
});

describe("a key held down in the composer", () => {
  const stashChord = { key: "s", code: "KeyS", ctrlKey: true };

  it("stashes once, and does not bring the draft back while it is held", () => {
    renderComposer();
    typeInto(textarea(), "a draft");
    fireEvent.keyDown(textarea(), stashChord);
    expect(textarea().value).toBe("");
    for (let held = 0; held < 3; held += 1) {
      // Still taken: the browser's own Save must not open.
      expect(fireEvent.keyDown(textarea(), { ...stashChord, repeat: true })).toBe(false);
      expect(textarea().value).toBe("");
    }
    fireEvent.keyDown(textarea(), stashChord);
    expect(textarea().value).toBe("a draft");
  });

  it.each([
    ["Enter", { key: "Enter", code: "Enter" }],
    ["Cmd/Ctrl+Enter", { key: "Enter", code: "Enter", ctrlKey: true }],
  ])("sends only on the press of %s", async (_name, chord) => {
    mock.sendMessage.mockResolvedValue("sent");
    renderComposer();
    typeInto(textarea(), "once");
    expect(fireEvent.keyDown(textarea(), { ...chord, repeat: true })).toBe(false);
    await act(async () => undefined);
    expect(mock.sendMessage).not.toHaveBeenCalled();
    fireEvent.keyDown(textarea(), chord);
    await waitFor(() => expect(mock.sendMessage).toHaveBeenCalledTimes(1));
  });

  it("goes on typing, deleting and adding lines", () => {
    renderComposer();
    typeInto(textarea(), "words");
    for (const key of ["w", "Backspace", "ArrowLeft"]) {
      expect(fireEvent.keyDown(textarea(), { key, repeat: true }), key).toBe(true);
    }
    expect(
      fireEvent.keyDown(textarea(), { key: "Enter", code: "Enter", shiftKey: true, repeat: true }),
    ).toBe(true);
  });
});

describe("the box when its thread or its text changes", () => {
  it("never shows one thread's draft in another, not even for a frame", async () => {
    writeThreadDraft(HOST, THREAD, "words of the first");
    writeThreadDraft(HOST, "thread_other", "words of the other");
    flushDrafts();
    const container = document.body.appendChild(document.createElement("div"));
    const box = () => container.querySelector("textarea")?.value;
    /** What the person would see in each thread's first frame. */
    const seen: Array<string | undefined> = [];
    const pane = (threadId: string) => (
      <>
        <WorkspaceFilesContext.Provider value={fileLister}>
          <Composer summary={{ ...summary, thread_id: threadId }} />
        </WorkspaceFilesContext.Provider>
        <Seen of={threadId} look={() => seen.push(box())} />
      </>
    );
    const root = createRoot(container);
    // Awaited, so its own look is over before the switch.
    await act(async () => root.render(pane(THREAD)));
    expect(box()).toBe("words of the first");
    // Outside `act`, which would run every effect before anything looks.
    const env = globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean };
    const inAct = env.IS_REACT_ACT_ENVIRONMENT;
    env.IS_REACT_ACT_ENVIRONMENT = false;
    try {
      seen.length = 0;
      root.render(pane("thread_other"));
      await vi.waitFor(() => expect(seen).toHaveLength(1));
      expect(seen).toEqual(["words of the other"]);
    } finally {
      env.IS_REACT_ACT_ENVIRONMENT = inAct ?? true;
      act(() => root.unmount());
      container.remove();
    }
  });

  it("measures nothing on a key press where the browser sizes the box", () => {
    vi.stubGlobal("CSS", { supports: (property: string) => property === "field-sizing" });
    const measured = vi
      .spyOn(HTMLTextAreaElement.prototype, "scrollHeight", "get")
      .mockReturnValue(63);
    try {
      renderComposer();
      measured.mockClear();
      typeInto(textarea(), "one\ntwo\nthree");
      fireEvent.input(textarea());
      expect(measured).not.toHaveBeenCalled();
      expect(textarea().style.height).toBe("");
    } finally {
      vi.unstubAllGlobals();
      measured.mockRestore();
    }
  });

  it("keeps the box's room while it is measured elsewhere, so the thread stays at its end", () => {
    const rooms: string[] = [];
    // jsdom knows `field-sizing`; this is for a browser that does not.
    vi.stubGlobal("CSS", { escape: CSS.escape, supports: () => false });
    vi.spyOn(HTMLTextAreaElement.prototype, "offsetHeight", "get").mockReturnValue(63);
    const measured = vi
      .spyOn(HTMLTextAreaElement.prototype, "scrollHeight", "get")
      .mockImplementation(function (this: HTMLTextAreaElement) {
        rooms.push(this.style.marginBottom);
        return 84;
      });
    try {
      renderComposer();
      rooms.length = 0;
      fireEvent.input(textarea(), { target: { value: "one\ntwo\nthree\nfour" } });
      expect(rooms.length).toBeGreaterThan(0);
      expect(new Set(rooms)).toEqual(new Set(["63px"]));
      expect(textarea().style.height).toBe("84px");
      expect(textarea().style.marginBottom).toBe("");
    } finally {
      measured.mockRestore();
    }
  });
});

describe("undo after the box was gone", () => {
  /** Presses undo or redo; the browser itself has nothing to undo in a new box. */
  const press = async (input: HTMLTextAreaElement, init: { shiftKey?: boolean } = {}) => {
    fireEvent.keyDown(input, { key: "z", code: "KeyZ", ctrlKey: true, ...init });
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
    runAnimationFrames();
  };

  it("brings back a deleted paragraph after another page, and redoes it", async () => {
    renderComposer();
    typeInto(textarea(), "one\n\ntwo");
    typeInto(textarea(), "one");
    cleanup();
    renderComposer();
    const input = textarea();
    input.focus();
    expect(input.value).toBe("one");
    await press(input);
    expect(input.value).toBe("one\n\ntwo");
    expect(readThreadDraft(HOST, THREAD)).toBe("one\n\ntwo");
    await press(input, { shiftKey: true });
    expect(input.value).toBe("one");
  });

  it("leaves the browser's own undo alone", async () => {
    renderComposer();
    const input = textarea();
    input.focus();
    typeInto(input, "one two");
    typeInto(input, "one");
    fireEvent.keyDown(input, { key: "z", code: "KeyZ", ctrlKey: true });
    // The browser undoes as the key's default action.
    fireEvent.input(input, { target: { value: "one tw" }, inputType: "historyUndo" });
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
    expect(input.value).toBe("one tw");
  });

  it("never brings back what was sent, nor another thread's words", async () => {
    mock.sendMessage.mockResolvedValue("sent");
    const view = renderComposer();
    const input = textarea();
    input.focus();
    typeInto(input, "to send");
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(input.value).toBe(""));
    await press(input);
    expect(input.value).toBe("");

    typeInto(input, "words of the first");
    view.rerender(
      <WorkspaceFilesContext.Provider value={fileLister}>
        <Composer summary={{ ...summary, thread_id: "thread_other" }} />
      </WorkspaceFilesContext.Provider>,
    );
    await press(input);
    expect(input.value).toBe("");
  });
});

describe("prompts older than the messages loaded", () => {
  /** The thread's newest page holds one prompt, with older messages to load. */
  const newestPage = () => {
    mock.state.logs = { [THREAD]: { ...log(["newest"]), earlier: 40 } };
  };
  const up = (input: HTMLTextAreaElement) => fireEvent.keyDown(input, { key: "ArrowUp" });

  async function recallPastTheEnd() {
    newestPage();
    let land: () => void = () => undefined;
    mock.loadEarlierUntil.mockImplementation(async () => {
      await new Promise<void>((resolve) => {
        land = resolve;
      });
      mock.state.logs = { [THREAD]: log(["oldest", "older", "newest"]) };
      return undefined;
    });
    renderComposer();
    const input = textarea();
    input.focus();
    up(input);
    runAnimationFrames();
    expect(input.value).toBe("newest");
    up(input);
    up(input);
    expect(mock.loadEarlierUntil).toHaveBeenCalledTimes(1);
    return {
      input,
      land: () =>
        act(async () => {
          land();
          await new Promise((resolve) => setTimeout(resolve, 0));
        }),
    };
  }

  it("load on ArrowUp, and the walk goes on from the same prompt", async () => {
    const { input, land } = await recallPastTheEnd();
    await land();
    runAnimationFrames();
    expect(input.value).toBe("older");
    fireEvent.keyDown(input, { key: "ArrowDown" });
    expect(input.value).toBe("newest");
  });

  it("never land over words typed meanwhile", async () => {
    const { input, land } = await recallPastTheEnd();
    typeInto(input, "something new");
    await land();
    expect(input.value).toBe("something new");
  });

  it("ask for nothing in a thread that is loaded whole", () => {
    mock.state.logs = { [THREAD]: log(["only"]) };
    renderComposer();
    const input = textarea();
    up(input);
    runAnimationFrames();
    up(input);
    expect(input.value).toBe("only");
    expect(mock.loadEarlierUntil).not.toHaveBeenCalled();
  });
});
